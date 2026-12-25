//! Calls run on a part of the state.
//!
//! A call reads accounts and slots one after another, and which it reads next depends on what it read. Where the
//! state is held here that costs nothing; what is not held has to be fetched and proved, a round trip each time --
//! dozens for a quote through a router. So a run does not stop at the first thing missing: it goes on as if that were
//! empty, and says at its end everything it asked for and did not find ([`Ran::missing`]). The caller fetches all of
//! it at once and runs again. A run with nothing missing is exact -- it read nothing but what is held -- and only
//! such a run is an answer.
//!
//! revm runs it; nothing of revm's types is in this crate's interface.

use revm::bytecode::opcode::BLOBBASEFEE;
use revm::context::result::{ExecutionResult, Output};
use revm::context::{BlockEnv, CfgEnv, Context, ContextTr, JournalTr, TxEnv};
use revm::context_interface::cfg::gas_params::{Eip2780TxInfo, GasParams};
use revm::database_interface::Database;
use revm::interpreter::{Host, Instruction, InstructionContext, InstructionResult, InterpreterTypes};
use revm::primitives::hardfork::SpecId;
use revm::primitives::{eip3860, eip7825, eip7954, Address, Bytes, TxKind, B256, U256};
use revm::state::{AccountInfo, Bytecode};
use revm::{ExecuteEvm, MainBuilder, MainContext};
use shard_base::keccak::keccak256;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::sync::{Arc, Mutex, OnceLock};

/// An account as it is held. `code`: none if it is not held (its hash then says whether there is any).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acct {
    pub nonce: u64,
    pub balance: [u8; 32],
    pub code_hash: [u8; 32],
    pub code: Option<Arc<Vec<u8>>>,
}

impl Acct {
    pub fn has_code(&self) -> bool {
        self.code_hash != keccak256(&[]) && self.code_hash != [0; 32]
    }
}

/// What a run reads. `None`: not held -- never "nothing there", which is a value of its own.
pub trait State {
    fn account(&self, address: &[u8; 20]) -> Option<Acct>;
    fn slot(&self, address: &[u8; 20], slot: &[u8; 32]) -> Option<[u8; 32]>;
    fn block_hash(&self, number: u64) -> Option<[u8; 32]>;
    /// Contracts that the chain's nodes answer themselves, beside those that Ethereum's do: the first look at one costs no more
    /// than the next.
    fn own(&self) -> &[[u8; 20]] {
        &[]
    }
}

/// The block a run is in.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub chain: u64,
    pub number: u64,
    pub time: u64,
    pub base_fee: u64,
    pub coinbase: [u8; 20],
    pub gas_limit: u64,
    pub prevrandao: [u8; 32],
    /// The beacon chain's slot (EIP-7843: from Amsterdam on).
    pub slot: u64,
    /// Whether Amsterdam's rules hold (Ethereum's from Glamsterdam on: other prices for new state above all), or Osaka's.
    pub amsterdam: bool,
    /// Whether a transaction costs at least so much for each byte of its data (EIP-7623). A Nitro chain has its own switch
    /// for that.
    pub floor: bool,
    /// Whether what a sender offers above the base fee is taken. If not (a Nitro chain has its own switch for that too),
    /// GASPRICE is the base fee, whatever was offered.
    pub tips: bool,
    pub blob_fee: BlobFee,
    /// Whether code, and what makes it, may be as long as Ethereum's rules say and no longer (EIPs 170 and 3860; 7954 from
    /// Amsterdam on). Other chains have bounds of their own, which are not known here: there it may be of any length.
    pub sizes: bool,
    /// The most gas that a run may have for anything but new state: from Amsterdam on what its limit has beyond that is for new
    /// state alone (EIP-8037), before it a run with a higher limit does not begin (EIP-7825). None: whatever its limit is.
    pub most: Option<u64>,
}

/// The most gas a transaction of Ethereum's may have for anything but new state ([`Env::most`]).
pub const TX_GAS: u64 = eip7825::TX_GAS_LIMIT_CAP;

/// What BLOBBASEFEE answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlobFee {
    /// 1 wei: what it is while there is no excess of blobs, and always on the OP Stack.
    #[default]
    Least,
    /// The chain has no such instruction (Nitro's have not).
    Not,
    /// It is not known here: a run that asks is no answer ([`Ran::unpriced`]).
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct Call {
    pub from: [u8; 20],
    /// None: a contract's creation.
    pub to: Option<[u8; 20]>,
    pub data: Vec<u8>,
    pub value: [u8; 32],
    pub gas: u64,
    /// Wei a unit of gas at the most (0: a question, which pays nothing: the block's base fee is 0 to it, as nodes have it).
    pub gas_price: u128,
    /// What of it goes above the block's base fee, at the most. None: all, as with a price of the old kind.
    pub tip: Option<u128>,
    /// A transaction run without its payment: what it reads of prices is what it is, but nobody's balance is charged
    /// (or asked for, unless it sends some).
    pub unpaid: bool,
    /// Gas that the chain takes off the limit before it runs anything (a Nitro chain: for keeping its bytes). It is used as well,
    /// nothing of it is given back, and what the data costs at the least is held against the run and this together.
    pub aside: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    Returned(Vec<u8>),
    Reverted(Vec<u8>),
    /// It ended without either (out of gas, a bad instruction): the reason in words.
    Halted(String),
}

impl Out {
    /// Whether it ended for want of gas: with more of it, it might have gone on. (What asks for more than there can be ends the
    /// same way with any limit.)
    pub fn out_of_gas(&self) -> bool {
        matches!(self, Out::Halted(why) if why.starts_with("OutOfGas(") && why != "OutOfGas(InvalidOperand)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
    pub address: [u8; 20],
    pub topics: Vec<[u8; 32]>,
    pub data: Vec<u8>,
}

/// Accounts and slots, by their contract.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub accounts: BTreeSet<[u8; 20]>,
    pub slots: BTreeMap<[u8; 20], BTreeSet<[u8; 32]>>,
    /// Accounts held whose code is not.
    pub codes: BTreeSet<[u8; 20]>,
    pub hashes: BTreeSet<u64>,
}

impl Keys {
    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty() && self.slots.is_empty() && self.codes.is_empty() && self.hashes.is_empty()
    }

    pub fn join(&mut self, other: Keys) {
        self.accounts.extend(other.accounts);
        other.slots.into_iter().for_each(|(a, s)| self.slots.entry(a).or_default().extend(s));
        self.codes.extend(other.codes);
        self.hashes.extend(other.hashes);
    }

    /// Takes out what there is of so many contracts, so many slots of them at the most.
    pub fn some(&mut self, contracts: usize, slots: usize) -> Keys {
        let (mut out, mut left) = (Keys::default(), slots);
        for _ in 0..contracts {
            let Some(a) = self.accounts.first().or(self.codes.first()).or(self.slots.keys().next()).copied().filter(|_| left > 0) else { break };
            out.accounts.extend(self.accounts.take(&a));
            out.codes.extend(self.codes.take(&a));
            if let Some(mut s) = self.slots.remove(&a) {
                if let Some(at) = s.iter().nth(left).copied() {
                    self.slots.insert(a, s.split_off(&at));
                }
                left -= s.len();
                out.slots.insert(a, s);
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.accounts.len() + self.codes.len() + self.hashes.len() + self.slots.values().map(|s| s.len()).sum::<usize>()
    }
}

/// What a run left behind it: slots written with their values after, and accounts' balances and nonces after.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Writes {
    pub slots: BTreeMap<[u8; 20], BTreeMap<[u8; 32], [u8; 32]>>,
    pub accounts: BTreeMap<[u8; 20], (u64, [u8; 32])>,
}

impl Writes {
    /// What was written after it, over it.
    pub fn join(&mut self, later: Writes) {
        later.slots.into_iter().for_each(|(a, s)| self.slots.entry(a).or_default().extend(s));
        self.accounts.extend(later.accounts);
    }
}

#[derive(Clone, Debug)]
pub struct Ran {
    pub out: Out,
    pub gas: u64,
    pub logs: Vec<Log>,
    pub writes: Writes,
    /// Everything it read, held or not.
    pub read: Keys,
    /// What it read and was not held. Not empty: `out` is no answer.
    pub missing: Keys,
    /// It asked what a blob costs, and that is not known here: `out` is no answer.
    pub unpriced: bool,
}

struct Db<'a, S: State + ?Sized> {
    state: &'a S,
    read: RefCell<Keys>,
    missing: RefCell<Keys>,
    unpriced: bool,
}

/// BLOBBASEFEE where what it answers is not known.
fn unpriced<'a, S: State + ?Sized + 'a, W: InterpreterTypes, H: Host + ContextTr<Db = Db<'a, S>>>(c: InstructionContext<'_, H, W>) -> Result<(), InstructionResult> {
    c.host.db_mut().unpriced = true;
    Err(InstructionResult::NotActivated)
}

/// Bytes of code kept ready to run: past that all is made anew.
const READY: usize = 8 << 20;

/// Code made ready to run (its jump targets found), kept by its hash: the same few contracts are called over and over.
fn ready(hash: &[u8; 32], code: &Arc<Vec<u8>>) -> Bytecode {
    static KEPT: OnceLock<Mutex<(HashMap<[u8; 32], Bytecode>, usize)>> = OnceLock::new();
    let kept = KEPT.get_or_init(Default::default);
    if let Some(b) = kept.lock().unwrap().0.get(hash) {
        return b.clone();
    }
    // (code that is no EVM code -- a program of another machine -- is run as an instruction that does not exist)
    let made = Bytecode::new_raw_checked(Bytes::copy_from_slice(code)).unwrap_or_else(|_| Bytecode::new_raw(Bytes::from_static(&[0xfe])));
    // (kept for every account of that hash: only if it is what the hash is of)
    if keccak256(code) != *hash {
        return made;
    }
    let mut g = kept.lock().unwrap();
    if g.1 > READY {
        *g = Default::default();
    }
    g.1 += code.len();
    g.0.insert(*hash, made.clone());
    made
}

impl<S: State + ?Sized> Database for Db<'_, S> {
    type Error = Infallible;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Infallible> {
        let a = address.into_array();
        self.read.borrow_mut().accounts.insert(a);
        let Some(acct) = self.state.account(&a) else {
            self.missing.borrow_mut().accounts.insert(a);
            return Ok(None);
        };
        let code = match &acct.code {
            Some(c) => Some(ready(&acct.code_hash, c)),
            None if !acct.has_code() => Some(Bytecode::default()),
            None => {
                self.missing.borrow_mut().codes.insert(a);
                Some(Bytecode::default())
            }
        };
        let empty = acct.nonce == 0 && acct.balance == [0; 32] && !acct.has_code();
        Ok((!empty).then(|| AccountInfo { balance: U256::from_be_bytes(acct.balance), nonce: acct.nonce, code_hash: B256::from(acct.code_hash), account_id: None, code }))
    }

    fn code_by_hash(&mut self, _: B256) -> Result<Bytecode, Infallible> {
        Ok(Bytecode::default()) // (every account comes with its code)
    }

    fn storage(&mut self, address: Address, index: U256) -> Result<U256, Infallible> {
        let (a, k) = (address.into_array(), index.to_be_bytes::<32>());
        self.read.borrow_mut().slots.entry(a).or_default().insert(k);
        Ok(match self.state.slot(&a, &k) {
            Some(v) => U256::from_be_bytes(v),
            None => {
                self.missing.borrow_mut().slots.entry(a).or_default().insert(k);
                U256::ZERO
            }
        })
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Infallible> {
        self.read.borrow_mut().hashes.insert(number);
        Ok(match self.state.block_hash(number) {
            Some(h) => B256::from(h),
            None => {
                self.missing.borrow_mut().hashes.insert(number);
                B256::ZERO
            }
        })
    }
}

/// Runs `call` in the block `env` on `state`, changing nothing. Err: it cannot be run at all (less gas than it takes to
/// begin, a price under the base fee, ...).
pub fn run<S: State + ?Sized>(state: &S, env: &Env, call: &Call) -> Result<Ran, String> {
    let question = call.gas_price == 0;
    let free = question || call.unpaid;
    // (what the data costs at the least, where that is held against more than the run)
    let floor = if env.floor && call.aside > 0 { least(env.amsterdam, &call.from, call.to.as_ref(), &call.value, &call.data, (0, 0), 0).floor } else { 0 };
    if call.gas < floor {
        return Err(format!("gas floor ({floor}) exceeds the gas limit ({})", call.gas));
    }
    let mut cfg = CfgEnv::new_with_spec(if env.amsterdam { SpecId::AMSTERDAM } else { SpecId::OSAKA }).with_chain_id(env.chain);
    cfg.disable_eip7623 = !env.floor || call.aside > 0;
    cfg.disable_nonce_check = true;
    cfg.disable_eip3607 = true;
    cfg.disable_block_gas_limit = true;
    cfg.disable_priority_fee_check = true;
    cfg.disable_base_fee = question;
    cfg.disable_fee_charge = free; // (so the block's coinbase is not read either, unless the call reads it)
    cfg.disable_balance_check = free && call.value == [0; 32];
    cfg.tx_gas_limit_cap = Some(env.most.unwrap_or(u64::MAX));
    // (None: as the rules have it)
    cfg.limit_contract_code_size = (!env.sizes).then_some(usize::MAX >> 2);
    let block = BlockEnv {
        number: U256::from(env.number),
        beneficiary: Address::from(env.coinbase),
        timestamp: U256::from(env.time),
        gas_limit: env.gas_limit,
        basefee: if question { 0 } else { env.base_fee },
        difficulty: U256::from_be_bytes(env.prevrandao),
        prevrandao: Some(B256::from(env.prevrandao)),
        slot_num: env.slot,
        ..BlockEnv::default()
    };
    let tx = TxEnv::builder()
        .caller(Address::from(call.from))
        .kind(call.to.map_or(TxKind::Create, |t| TxKind::Call(Address::from(t))))
        .data(Bytes::copy_from_slice(&call.data))
        .value(U256::from_be_bytes(call.value))
        .gas_limit(call.gas.saturating_sub(call.aside))
        .gas_price(call.gas_price)
        .gas_priority_fee(if env.tips { call.tip } else { Some(0) })
        .chain_id(Some(env.chain))
        .build()
        .map_err(|e| format!("{e:?}"))?;
    let db = Db { state, read: Default::default(), missing: Default::default(), unpriced: false };
    let mut evm = Context::mainnet().with_db(db).with_cfg(cfg).with_block(block).build_mainnet();
    match env.blob_fee {
        BlobFee::Least => {}
        BlobFee::Not => evm.instruction.insert_instruction(BLOBBASEFEE, Instruction::unknown(), 0),
        BlobFee::Unknown => evm.instruction.insert_instruction(BLOBBASEFEE, Instruction::new(unpriced), 0),
    }
    if !state.own().is_empty() {
        let mut own = evm.precompiles.warm_addresses().clone();
        own.extend(state.own().iter().map(|a| Address::from(*a)));
        evm.ctx.journaled_state.warm_precompiles(&own);
    }
    let done = evm.transact(tx);
    let db = &evm.ctx.journaled_state.database;
    let (read, missing, unpriced) = (db.read.take(), db.missing.take(), db.unpriced);
    let done = match done {
        Ok(d) => d,
        // it did not begin -- perhaps for want of what is missing (a balance)
        Err(e) if !missing.is_empty() => return Ok(Ran { out: Out::Halted(e.to_string()), gas: 0, logs: Vec::new(), writes: Writes::default(), read, missing, unpriced }),
        Err(e) => return Err(e.to_string()),
    };
    let mut writes = Writes::default();
    for (a, acct) in &done.state {
        let a = a.into_array();
        for (k, s) in acct.storage.iter().filter(|(_, s)| s.is_changed()) {
            writes.slots.entry(a).or_default().insert(k.to_be_bytes(), s.present_value.to_be_bytes());
        }
        if acct.is_touched() {
            writes.accounts.insert(a, (acct.info.nonce, acct.info.balance.to_be_bytes()));
        }
    }
    let told = |logs: Vec<revm::primitives::Log>| logs.into_iter().map(|l| Log { address: l.address.into_array(), topics: l.data.topics().iter().map(|t| t.0).collect(), data: l.data.data.to_vec() }).collect();
    let gas = done.result.tx_gas_used().saturating_add(call.aside).max(floor);
    let (out, logs) = match done.result {
        ExecutionResult::Success { output, logs, .. } => (Out::Returned(match output { Output::Call(b) | Output::Create(b, _) => b.to_vec() }), told(logs)),
        ExecutionResult::Revert { output, logs, .. } => (Out::Reverted(output.to_vec()), told(logs)),
        ExecutionResult::Halt { reason, logs, .. } => (Out::Halted(format!("{reason:?}")), told(logs)),
    };
    Ok(Ran { out, gas, logs, writes, read, missing, unpriced })
}

/// What the rules ask of a signed transaction before any of it is run ([`least`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Least {
    /// What it costs before its first step, and what its data costs at the least (EIP-7623): it has to offer both.
    pub intrinsic: u64,
    pub floor: u64,
    /// The most gas that one may offer (EIP-7825); from Amsterdam on it may offer more, for new state (EIP-8037), and it is
    /// those two that may not pass this.
    pub cap: u64,
    /// The longest code that makes a contract (EIP-3860, EIP-7954).
    pub initcode: usize,
}

/// `to`: none, a contract's creation. `listed`: how many accounts and slots its access list names; `sets`: how many accounts it
/// lets take on code (EIP-7702). By Amsterdam's rules, or Osaka's.
pub fn least(amsterdam: bool, from: &[u8; 20], to: Option<&[u8; 20]>, value: &[u8; 32], data: &[u8], listed: (u64, u64), sets: u64) -> Least {
    let spec = if amsterdam { SpecId::AMSTERDAM } else { SpecId::OSAKA };
    let sends = amsterdam.then(|| Eip2780TxInfo { value: U256::from_be_bytes(*value), is_self_transfer: to == Some(from) });
    let gas = GasParams::new_spec(spec).initial_tx_gas(data, to.is_none(), listed.0, listed.1, sets, sends);
    let initcode = if amsterdam { eip7954::MAX_INITCODE_SIZE } else { eip3860::MAX_INITCODE_SIZE };
    Least { intrinsic: gas.initial_total_gas(), floor: gas.floor_gas(), cap: eip7825::TX_GAS_LIMIT_CAP, initcode }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Mem {
        accounts: HashMap<[u8; 20], Acct>,
        slots: HashMap<([u8; 20], [u8; 32]), [u8; 32]>,
        own: Vec<[u8; 20]>,
    }

    impl State for Mem {
        fn account(&self, a: &[u8; 20]) -> Option<Acct> {
            self.accounts.get(a).cloned()
        }
        fn slot(&self, a: &[u8; 20], k: &[u8; 32]) -> Option<[u8; 32]> {
            self.slots.get(&(*a, *k)).copied()
        }
        fn block_hash(&self, n: u64) -> Option<[u8; 32]> {
            (n == 7).then_some([7; 32])
        }
        fn own(&self) -> &[[u8; 20]] {
            &self.own
        }
    }

    fn w(n: u64) -> [u8; 32] {
        let mut o = [0; 32];
        o[24..].copy_from_slice(&n.to_be_bytes());
        o
    }

    fn code(c: &[u8]) -> Acct {
        Acct { nonce: 1, balance: [0; 32], code_hash: keccak256(c), code: Some(Arc::new(c.to_vec())) }
    }

    const NOBODY: Acct = Acct { nonce: 0, balance: [0; 32], code_hash: [0; 32], code: None };

    /// slot 1 holds the number of the slot to read; its value plus one is stored in slot 2 and returned, with the
    /// block's number and the chain's id
    const TWO_READS: &[u8] = &[
        0x60, 1, 0x54, 0x54, // sload(sload(1))
        0x60, 1, 0x01, 0x80, 0x60, 2, 0x55, // + 1, kept, sstore(2)
        0x5f, 0x52, 0x43, 0x60, 0x20, 0x52, 0x46, 0x60, 0x40, 0x52, // value, number, chain id
        0x60, 0x60, 0x5f, 0xf3,
    ];

    #[test]
    fn a_run_says_what_it_lacked_and_is_an_answer_once_it_lacks_nothing() {
        let (me, c) = ([9; 20], [0xaa; 20]);
        let mut m = Mem::default();
        let env = Env { chain: 4663, number: 26_688_700, gas_limit: 1 << 50, base_fee: 20_000_000, ..Default::default() };
        let ask = Call { from: me, to: Some(c), gas: 50_000_000, ..Default::default() };
        // nothing held: the accounts are asked for
        let r = run(&m, &env, &ask).unwrap();
        assert!(r.missing.accounts.contains(&c) && r.missing.slots.is_empty());
        m.accounts.insert(me, NOBODY);
        m.accounts.insert([0; 20], NOBODY);
        m.accounts.insert(c, Acct { code: None, ..code(TWO_READS) });
        assert_eq!(run(&m, &env, &ask).unwrap().missing.codes, [c].into());
        m.accounts.insert(c, code(TWO_READS));
        // both reads in one run: the second slot asked for is the wrong one (as if slot 1 held nothing), and told
        let r = run(&m, &env, &ask).unwrap();
        assert_eq!(r.missing.slots[&c], [w(0), w(1), w(2)].into());
        m.slots.insert((c, w(1)), w(5));
        m.slots.insert((c, w(2)), w(0));
        assert_eq!(run(&m, &env, &ask).unwrap().missing.slots[&c], [w(5)].into());
        m.slots.insert((c, w(5)), w(41));
        let r = run(&m, &env, &ask).unwrap();
        assert!(r.missing.is_empty(), "{:?}", r.missing);
        assert_eq!(r.out, Out::Returned([w(42), w(26_688_700), w(4663)].concat()));
        assert_eq!((r.writes.slots[&c].clone(), r.read.slots[&c].len()), ([(w(2), w(42))].into(), 3));
        assert!(r.gas > 21_000 && r.gas < 80_000, "{}", r.gas);
    }

    /// The rules are the chain's: whether data has a least price, and what new state costs from Amsterdam on.
    #[test]
    fn what_a_run_costs_is_by_the_rules_of_its_chain() {
        let (me, c) = ([9; 20], [0xaa; 20]);
        let mut m = Mem::default();
        m.accounts.extend([me, [0; 20]].map(|a| (a, NOBODY)));
        m.accounts.insert(c, code(&[0x00]));
        let env = Env { chain: 1, number: 8, gas_limit: 1 << 50, ..Default::default() };
        let gas = |m: &Mem, env: &Env, data: Vec<u8>| run(m, env, &Call { from: me, to: Some(c), data, gas: 5_000_000, ..Default::default() }).unwrap().gas;
        // 10,000 bytes: 16 gas each, or 40 where data has its least price (EIP-7623)
        assert_eq!((gas(&m, &env, vec![1; 10_000]), gas(&m, &Env { floor: true, ..env.clone() }, vec![1; 10_000])), (21_000 + 160_000, 21_000 + 400_000));
        // a limit under that floor is no transaction there, and one here
        let small = Call { from: me, to: Some(c), data: vec![1; 10_000], gas: 200_000, ..Default::default() };
        assert!(run(&m, &env, &small).is_ok() && run(&m, &Env { floor: true, ..env.clone() }, &small).is_err());
        // what the chain takes off the limit first is used as well, and that floor is held against both together
        let aside = |floor: bool, gas: u64, aside: u64| run(&m, &Env { floor, ..env.clone() }, &Call { gas, aside, ..small.clone() }).ok().map(|r| r.gas);
        assert_eq!((aside(false, 200_000, 19_000), aside(false, 200_000, 19_001)), (Some(200_000), None));
        assert_eq!([(421_000, 1), (421_000, 240_000), (421_000, 240_001), (420_999, 1), (500_000, 300_000)].map(|(g, a)| aside(true, g, a)), [Some(421_000), Some(421_000), None, None, Some(481_000)]);
        // a slot written that held nothing: 20,000 gas and 2,100 for coming to it; from Amsterdam on 64 bytes of state
        // at 1,530 gas each, and more to write it (EIPs 8037, 8038), while a call to a contract begins cheaper (EIP-2780)
        m.accounts.insert(c, code(&[0x60, 1, 0x5f, 0x55, 0x00]));
        m.slots.insert((c, w(0)), w(0));
        assert_eq!(gas(&m, &env, vec![]), 21_000 + 5 + 22_100);
        let gloas = Env { amsterdam: true, floor: true, slot: 5, ..env.clone() };
        let after = gas(&m, &gloas, vec![]);
        assert!((97_920 + 15_000..97_920 + 40_000).contains(&after), "{after}");
        // as geth and Nethermind estimated on Hoodi on 2026-12-23, to 1.5%: nothing sent to a new account, a wei sent to one,
        // 10,000 bytes sent to one, a contract made that writes three slots
        let new = [0x99; 20];
        m.accounts.insert(new, NOBODY);
        m.accounts.insert(me, Acct { balance: w(1 << 60), ..NOBODY });
        let of = |to: Option<[u8; 20]>, value: u64, data: Vec<u8>| run(&m, &gloas, &Call { from: me, to, value: w(value), data, gas: 5_000_000, ..Default::default() }).unwrap();
        assert_eq!((of(Some(new), 0, vec![]).gas, of(Some(new), 1, vec![]).gas), (15_000, 204_600), "207,391 there");
        assert_eq!(of(Some(new), 0, vec![1; 10_000]).gas, 655_000, "661,366 there");
        // and the slot's number can be asked for (EIP-7843: SLOTNUM), which before is no instruction
        m.accounts.insert(c, code(&[0x4b, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]));
        let ask = Call { from: me, to: Some(c), gas: 100_000, ..Default::default() };
        assert_eq!(run(&m, &Env { amsterdam: true, slot: 5, ..env.clone() }, &ask).unwrap().out, Out::Returned(w(5).to_vec()));
        assert!(matches!(run(&m, &env, &ask).unwrap().out, Out::Halted(_)));
    }

    /// A first look at another contract costs 2,600; at one that the nodes answer themselves 100, whichever chain's own it is.
    #[test]
    fn a_first_look_at_what_the_nodes_answer_themselves_costs_no_more_than_the_next() {
        let (me, c) = ([9; 20], [0xaa; 20]);
        let at = |n: u8| core::array::from_fn(|i| if i == 19 { n } else { 0 });
        let env = Env { chain: 1, number: 8, gas_limit: 1 << 50, ..Default::default() };
        let gas = |own: Vec<[u8; 20]>, n: u8| {
            let mut m = Mem { own, ..Mem::default() };
            m.accounts.extend([me, [0; 20], at(1), at(0x64), at(0x65)].map(|a| (a, NOBODY)));
            m.accounts.insert(c, code(&[0x60, n, 0x3b, 0x60, n, 0x3b, 0x00])); // how long is its code? and again
            run(&m, &env, &Call { from: me, to: Some(c), gas: 100_000, ..Default::default() }).unwrap().gas - 21_000 - 2 * 3
        };
        assert_eq!([1, 0x64, 0x65].map(|n| gas(vec![], n)), [200, 2700, 2700]);
        assert_eq!([1, 0x64, 0x65].map(|n| gas(vec![at(0x64)], n)), [200, 200, 2700]);
    }

    /// The least a transaction may offer is what it cannot be run without: a unit less, and it does not begin.
    #[test]
    fn a_transaction_offers_at_the_least_what_the_rules_ask_before_its_first_step() {
        let (me, you) = ([9; 20], [0xaa; 20]);
        let of = |amsterdam: bool, to: Option<&[u8; 20]>, value: u64, data: &[u8], listed: (u64, u64), sets: u64| least(amsterdam, &me, to, &w(value), data, listed, sets);
        let both = |l: Least| (l.intrinsic, l.floor);
        // Osaka's: 21,000; 4 a zero byte and 16 another, or 10 and 40 (EIP-7623); 2,400 an account and 1,900 a slot named
        // beforehand; 25,000 for each account that takes on code; 32,000 for a contract, and 2 for each word of its code
        assert_eq!(both(of(false, Some(&you), 1, &[], (0, 0), 0)), (21_000, 21_000));
        assert_eq!(both(of(false, Some(&you), 0, &[0, 0, 0, 7], (0, 0), 0)), (21_000 + 28, 21_000 + 70));
        assert_eq!(both(of(false, Some(&you), 0, &[], (2, 3), 1)), (21_000 + 4_800 + 5_700 + 25_000, 21_000));
        assert_eq!(both(of(false, None, 0, &[1; 33], (0, 0), 0)), (21_000 + 32_000 + 33 * 16 + 4, 21_000 + 33 * 40));
        // Amsterdam's: 12,000, and 3,000 for coming to another account, and 6,000 for sending it something (EIP-2780)
        assert_eq!([(me, 5), (you, 0), (you, 5)].map(|(to, value)| of(true, Some(&to), value, &[], (0, 0), 0).intrinsic), [12_000, 15_000, 21_000]);
        assert_eq!((of(false, None, 0, &[], (0, 0), 0).cap, of(false, None, 0, &[], (0, 0), 0).initcode, of(true, None, 0, &[], (0, 0), 0).initcode), (1 << 24, 49_152, 131_072));
        let mut m = Mem::default();
        m.accounts.insert(me, Acct { balance: w(1 << 60), ..NOBODY });
        m.accounts.extend([you, [0; 20]].map(|a| (a, NOBODY)));
        for amsterdam in [false, true] {
            let env = Env { chain: 1, number: 8, gas_limit: 1 << 50, floor: true, slot: 5, amsterdam, ..Default::default() };
            for (to, value, data) in [(Some(you), 1, vec![]), (Some(you), 0, vec![1; 3_000]), (Some(me), 1, vec![0; 10]), (None, 0, vec![0; 100])] {
                let l = of(amsterdam, to.as_ref(), value, &data, (0, 0), 0);
                let begins = |gas: u64| run(&m, &env, &Call { from: me, to, value: w(value), data: data.clone(), gas, ..Default::default() }).is_ok();
                assert_eq!([l.intrinsic.max(l.floor), l.intrinsic.max(l.floor) - 1].map(begins), [true, false], "{amsterdam} {to:?} {value} {}", data.len());
            }
        }
    }

    /// A state with nothing in it.
    struct Nothing;

    impl State for Nothing {
        fn account(&self, _: &[u8; 20]) -> Option<Acct> {
            Some(NOBODY)
        }
        fn slot(&self, _: &[u8; 20], _: &[u8; 32]) -> Option<[u8; 32]> {
            Some([0; 32])
        }
        fn block_hash(&self, _: u64) -> Option<[u8; 32]> {
            None
        }
    }

    /// (Found by a review: on every chain code of any length was allowed. A contract that no block takes was estimated, and what
    /// a factory called here made was there of nothing.)
    #[test]
    fn code_is_no_longer_than_the_rules_have_it_where_these_are_ethereums() {
        for (amsterdam, code, initcode) in [(false, 24_576, 49_152), (true, 65_536, 131_072)] {
            let env = Env { chain: 1, number: 8, gas_limit: 1 << 50, floor: true, sizes: true, amsterdam, ..Default::default() };
            let makes = |env: &Env, data: Vec<u8>| run(&Nothing, env, &Call { from: [9; 20], data, gas: 1 << 30, ..Default::default() }).map(|r| r.out);
            // return(0, n)
            let zeros = |n: usize| vec![0x62, (n >> 16) as u8, (n >> 8) as u8, n as u8, 0x5f, 0xf3];
            assert_eq!(makes(&env, zeros(code)), Ok(Out::Returned(vec![0; code])));
            assert_eq!(makes(&env, zeros(code + 1)), Ok(Out::Halted("CreateContractSizeLimit".into())));
            assert_eq!(makes(&env, vec![0; initcode]), Ok(Out::Returned(vec![])));
            assert!(makes(&env, vec![0; initcode + 1]).unwrap_err().contains("create initcode size limit"));
            // a contract that makes another: create(0, 0, n) of what returns code + 1 zeros, and what it is told of that
            let within = |n: usize| [&[0x65][..], &zeros(n), &[0x5f, 0x52, 0x60, 6, 0x60, 26, 0x5f, 0xf0, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3]].concat();
            let at = |env: &Env, n: usize| makes(env, within(n)).map(|o| matches!(o, Out::Returned(b) if b != [0; 32]));
            assert_eq!((at(&env, code), at(&env, code + 1)), (Ok(true), Ok(false)));
            // another chain's bounds are not known here
            let other = Env { sizes: false, ..env };
            assert_eq!((makes(&other, zeros(code + 1)), makes(&other, vec![0; initcode + 1]), at(&other, code + 1)), (Ok(Out::Returned(vec![0; code + 1])), Ok(Out::Returned(vec![])), Ok(true)));
        }
    }

    #[test]
    fn the_gas_for_anything_but_new_state_has_a_bound_of_its_own() {
        let (me, c) = ([9; 20], [0xaa; 20]);
        let go = |c_code: &[u8], amsterdam: bool, most: u64, gas: u64| {
            let mut m = Mem::default();
            m.accounts.extend([(me, NOBODY), ([0; 20], NOBODY), (c, code(c_code))]);
            m.slots.insert((c, w(0)), w(0));
            let env = Env { chain: 1, number: 8, gas_limit: 1 << 50, floor: true, slot: 5, amsterdam, most: Some(most), ..Default::default() };
            run(&m, &env, &Call { from: me, to: Some(c), gas, ..Default::default() })
        };
        // a thousand turns of 26 gas each, after the 21,000 or 15,000 it costs to begin
        let turns = [0x61, 0x03, 0xe8, 0x5b, 0x60, 1, 0x90, 0x03, 0x80, 0x60, 3, 0x57, 0x00];
        let used = |r: Result<Ran, String>| r.map(|r| (r.out.out_of_gas(), r.gas));
        assert_eq!(used(go(&turns, false, 48_000, 48_000)), Ok((false, 47_003)));
        assert_eq!(used(go(&turns, false, 47_002, 47_002)), Ok((true, 47_002)));
        assert!(go(&turns, false, 48_000, 48_001).is_err(), "before Amsterdam it is the most that one may have");
        let least = go(&turns, true, 1_000_000, 1_000_000).unwrap().gas;
        assert_eq!(used(go(&turns, true, least, 1_000_000)), Ok((false, least)));
        assert!(used(go(&turns, true, least - 1, 1_000_000)).unwrap().0, "what is for new state is for nothing else");
        // a slot written that held nothing costs 97,920 for the state it takes, and that is no part of the bound
        let writes = [0x60, 1, 0x5f, 0x55, 0x00];
        let r = go(&writes, true, 60_000, 200_000).unwrap();
        assert!(r.out == Out::Returned(vec![]) && r.gas > 97_920 + 15_000, "{r:?}");
        assert!(go(&writes, true, 60_000, 100_000).unwrap().out.out_of_gas());
        // memory at a place that no gas pays for
        assert_eq!(go(&[0x5f, 0x5f, 0x19, 0x52], false, 100_000, 100_000).unwrap().out, Out::Halted("OutOfGas(InvalidOperand)".into()));
        assert!(!Out::Halted("OutOfGas(InvalidOperand)".into()).out_of_gas() && !Out::Halted("StackUnderflow".into()).out_of_gas() && !Out::Reverted(vec![]).out_of_gas());
    }

    #[test]
    fn as_much_as_one_question_holds_is_taken_of_what_is_to_be_asked() {
        let mut k = Keys { accounts: [[1; 20], [2; 20]].into(), codes: [[2; 20], [3; 20]].into(), slots: [([1; 20], (0..5).map(w).collect()), ([4; 20], (0..4).map(w).collect())].into(), ..Keys::default() };
        let first = k.some(3, 3);
        // (the first contract has more slots than there is room for: nothing else goes with it)
        assert_eq!((first.accounts, first.slots), ([[1; 20]].into(), [([1; 20], (0..3).map(w).collect())].into()));
        let second = k.some(3, 100);
        assert_eq!((second.accounts, second.codes, second.slots), ([[2; 20]].into(), [[2; 20], [3; 20]].into(), [([1; 20], (3..5).map(w).collect())].into()));
        assert_eq!((k.some(3, 100).slots.len(), k.is_empty(), k.some(3, 100).is_empty()), (1, true, true));
    }

    #[test]
    fn reverts_halts_logs_and_block_hashes_are_told() {
        let (me, c) = ([9; 20], [0xaa; 20]);
        let mut m = Mem::default();
        m.accounts.insert(me, Acct { balance: w(1 << 60), ..NOBODY });
        m.accounts.insert([0; 20], NOBODY);
        let env = Env { chain: 1, number: 8, gas_limit: 30_000_000, base_fee: 7, tips: true, ..Default::default() };
        let mut go_in = |env: &Env, c_code: &[u8], call: Call| {
            m.accounts.insert(c, code(c_code));
            run(&m, env, &Call { from: me, to: Some(c), gas: 100_000, ..call })
        };
        let mut go = |c_code: &[u8], call: Call| go_in(&env, c_code, call);
        // revert(0, 4) with the calldata's first bytes
        let r = go(&[0x5f, 0x35, 0x5f, 0x52, 0x60, 4, 0x5f, 0xfd], Call { data: vec![1, 2, 3, 4], ..Default::default() }).unwrap();
        assert_eq!(r.out, Out::Reverted(vec![1, 2, 3, 4]));
        assert!(matches!(go(&[0xfe], Call::default()).unwrap().out, Out::Halted(_)));
        // blockhash(7) logged with one topic
        let r = go(&[0x60, 7, 0x40, 0x5f, 0x52, 0x60, 0x55, 0x60, 0x20, 0x5f, 0xa1], Call { gas_price: 9, value: w(3), ..Default::default() }).unwrap();
        assert_eq!(r.logs, [Log { address: c, topics: vec![w(0x55)], data: vec![7; 32] }]);
        assert_eq!((r.missing.is_empty(), r.writes.accounts[&c].1), (true, w(3)));
        assert_eq!(r.writes.accounts[&me], (1, w((1 << 60) - 3 - 9 * r.gas)));
        assert_eq!(go(&[0x60, 6, 0x40], Call::default()).unwrap().missing.hashes, [6].into());
        // unpaid: the price is there to be read, and nobody pays it
        let r = go(&[0x3a, 0x48, 0x01, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3], Call { gas_price: 9, unpaid: true, ..Default::default() }).unwrap();
        assert_eq!((r.out, r.writes.accounts[&me].1), (Out::Returned(w(16).to_vec()), w(1 << 60)));
        // a price under the block's base fee is no transaction of it
        assert!(go(&[0x00], Call { gas_price: 6, ..Default::default() }).is_err());
        // of the most that is offered the base fee and the tip are paid; and only the base fee where tips are not taken
        let gas_price = [0x3a, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        for (tips, tip, paid) in [(true, None, 20), (true, Some(2), 9), (true, Some(0), 7), (true, Some(30), 20), (false, None, 7), (false, Some(2), 7)] {
            let r = go_in(&Env { tips, ..env.clone() }, &gas_price, Call { gas_price: 20, tip, ..Default::default() }).unwrap();
            assert_eq!((r.out, r.writes.accounts[&me].1), (Out::Returned(w(paid).to_vec()), w((1 << 60) - paid * r.gas)), "{tips} {tip:?}");
        }
        assert_eq!(go_in(&Env { tips: false, ..env.clone() }, &gas_price, Call::default()).unwrap().out, Out::Returned(w(0).to_vec()), "a question");
        // what a blob costs: the least; no instruction of the chain; not known, and then the run is no answer, even if the
        // contract goes on without it
        let blob_fee = [0x4a, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        let mut of = |blob_fee_is: BlobFee| go_in(&Env { blob_fee: blob_fee_is, ..env.clone() }, &blob_fee, Call::default()).unwrap();
        let (least, not, unknown) = (of(BlobFee::Least), of(BlobFee::Not), of(BlobFee::Unknown));
        assert_eq!((least.out, least.unpriced), (Out::Returned(w(1).to_vec()), false));
        assert!(matches!(not.out, Out::Halted(_)) && !not.unpriced && not.gas == 100_000, "all its gas is gone");
        assert!(matches!(unknown.out, Out::Halted(_)) && unknown.unpriced);
        let around = [0x5f, 0x5f, 0x5f, 0x5f, 0x5f, 0x60, 0xc2, 0x61, 0x40, 0x00, 0xf1, 0x5f, 0x52, 0x60, 0x20, 0x5f, 0xf3];
        m.accounts.insert(core::array::from_fn(|i| if i == 19 { 0xc2 } else { 0 }), code(&blob_fee));
        m.accounts.insert(c, code(&around));
        for (fee, went) in [(BlobFee::Least, 1), (BlobFee::Not, 0), (BlobFee::Unknown, 0)] {
            let r = run(&m, &Env { blob_fee: fee, ..env.clone() }, &Call { from: me, to: Some(c), gas: 100_000, ..Default::default() }).unwrap();
            assert_eq!((r.out, r.unpriced, r.missing.is_empty()), (Out::Returned(w(went).to_vec()), fee == BlobFee::Unknown, true), "{fee:?}");
        }
    }
}
