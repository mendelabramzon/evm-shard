//! The kinds of record on a ring: those of cochain's that evm-shard reads, and evm-shard's own.
//!
//! Every record has the ring's header (`kind`, `src`, `seq`, `ts_ns`: see [`crate::ring`]); what follows depends on the
//! kind. evm-shard's kinds begin at 32, clear of cochain's (0-5 its listeners', 16-20 its market tape's).

/// Padding at the end of a lap. Never handed to a reader.
pub const PAD: u16 = 0;

/// cochain's: a transaction of an EVM chain as it travels -- [`EVM_TX_HEAD`] bytes of header (`chain` u64 LE, `stage`
/// u8, seven bytes of block number), then the raw transaction.
pub const EVM_TX: u16 = 2;
pub const EVM_TX_HEAD: usize = 16;
/// The `stage` of a transaction heard pending.
pub const STAGE_PENDING: u8 = 1;

/// cochain's: a line of JSON (what its decoders write: a block's receipts, a joined event).
pub const EVENT_LINE: u16 = 3;

/// cochain's: a message of a network's gossip, raw -- [`GOSSIP_HEAD`] bytes of header (`net` u64 LE, `topic` u16 LE,
/// `enc` u8, five bytes zero, `slot` u64 LE), then the message's data.
pub const GOSSIP: u16 = 4;
pub const GOSSIP_HEAD: usize = 24;
/// The data with its compression undone.
pub const ENC_PLAIN: u8 = 0;
/// The data as the network carried it: snappy's block format.
pub const ENC_NATIVE_SNAPPY: u8 = 1;

/// A [`GOSSIP`] record's parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gossip<'a> {
    pub net: u64,
    pub topic: u16,
    pub enc: u8,
    pub slot: u64,
    pub data: &'a [u8],
}

pub fn read_gossip(payload: &[u8]) -> Option<Gossip<'_>> {
    let h = payload.get(..GOSSIP_HEAD)?;
    Some(Gossip {
        net: u64::from_le_bytes(h[..8].try_into().ok()?),
        topic: u16::from_le_bytes(h[8..10].try_into().ok()?),
        enc: h[10],
        slot: u64::from_le_bytes(h[16..24].try_into().ok()?),
        data: &payload[GOSSIP_HEAD..],
    })
}

/// The header of a [`GOSSIP`] record.
pub fn gossip_head(net: u64, topic: u16, enc: u8, slot: u64) -> [u8; GOSSIP_HEAD] {
    let mut h = [0u8; GOSSIP_HEAD];
    h[..8].copy_from_slice(&net.to_le_bytes());
    h[8..10].copy_from_slice(&topic.to_le_bytes());
    h[10] = enc;
    h[16..].copy_from_slice(&slot.to_le_bytes());
    h
}

/// evm-shard's own records: what its ring says of the part of the state it holds. Little endian; a record longer
/// than a reader knows is read (fields are added at the end), a shorter one is not.
///
/// ```text
/// BLOCK   (32) 176  chain u64 | number u64 | time u64 | hash [32] | parent [32] | state_root [32] | flags u32 | changed u32
///                   | base_number u64 | base_hash [32] | base_fee u64
/// ACCOUNT (33) 132  number u64 | address [20] | nonce u64 | balance [32] | storage_root [32] | code_hash [32]
/// SLOT    (34)  92  number u64 | address [20] | key [32] | value [32]
/// HELD    (35)  68  number u64 | address [20] | slots u64 | storage_root [32]
/// CODE    (36) 28+  number u64 | address [20] | code (the rest)
/// START   (37) 48+  number u64 | hash [32] | chain u64 | address [20] x n (the contracts the writer holds)
/// POOL    (38) 176  number u64 | holder [20] | id [32] | flags u32 | sqrt_price [20] | tick i32 | liquidity u128
///                   | fee_growth0 [32] | fee_growth1 [32] | lp_fee u32 | protocol_fee u32
/// GONE    (39)  60  number u64 | address [20] | key [32]
/// ```
///
/// * A block's ACCOUNT and SLOT records are written BEFORE its BLOCK record: whoever reads a BLOCK record has read
///   everything the block changed in what is held. `changed`: how many held contracts it changed.
/// * BLOCK `base`: the block the state was at before this block's records -- the block before it on this ring, or,
///   after a start, the block the node's state came from. The records say every slot that differs from that state:
///   a reader whose state is `base` applies them and is at this block. Bit 1 of `flags` says `base` is not `parent`
///   (blocks between were not followed, or the chain turned). Bit 0: the block was learned from the consensus layer's
///   gossip (else: from the node that serves the state).
/// * SLOT: `key` is the slot as the chain keys it, Keccak-256 of its number; `value` zero: the slot holds nothing.
/// * HELD: a contract is held whole as of that block. Its slots are not on the ring: they are asked for (the RPC
///   door) or read from the snapshot; the ring then says every change.
/// * CODE: a held contract's code changed (the ACCOUNT record of the same block names its hash).
/// * HELD: the ring does not carry the contract at this block: a reader forgets what it holds of it and asks the door
///   (nothing else of the contract is in the block) -- a contract a node took whole from the network, with its first
///   block; and the largest contracts of a block whose records would be too many for the ring.
/// * START: a writer began: records after the last BLOCK and before this are of a block never finished, and are not
///   to be applied. The state is at block `number` (`hash`): the next BLOCK starts from it. Its addresses are the
///   contracts the writer holds: one a reader holds and the writer does not is not carried by the ring from here on
///   (forgotten). A START of 48 bytes names none (an older writer's).
/// * POOL: a Uniswap pool whose own words the block changed, as they are after it -- a v3 pool (`holder` the pool,
///   `id` zero) or a v4 pool (`holder` the PoolManager, `id` the pool's). Its price (`sqrt_price`, Q64.96, big
///   endian), tick, liquidity in range, the fees earned per unit of liquidity since the pool began (`fee_growth`,
///   Q128.128, big endian: the counter a position's fees are read from), the fee its liquidity is paid and the
///   protocol's (hundredths of a basis point; v3: the pool's fee and its `feeProtocol` byte). `flags`: which words
///   changed (bit 0 the price and fees word, 1 the liquidity, 2 and 3 the fee counters), bit 8: every pool is named,
///   changed or not (the first block after a START). Read from the held state, so said even of a contract the block
///   says HELD.
/// * GONE: a slot is held no more from this block on, though its contract is: the ring carries no change of it, a reader
///   forgets it (written by a node that holds chosen slots, `evm-shard part`; the same of a whole contract is its HELD,
///   of no slots).
/// * BLOCK `base_fee`: the block's base fee per gas, in wei (0: not known; a record of 168 bytes has none).
/// * Every record of a block carries the block's number; a SLOT or CODE record has an ACCOUNT record of its contract
///   in the same block.
pub mod shard {
    pub const BLOCK: u16 = 32;
    pub const ACCOUNT: u16 = 33;
    pub const SLOT: u16 = 34;
    pub const HELD: u16 = 35;
    pub const CODE: u16 = 36;
    pub const START: u16 = 37;
    pub const POOL: u16 = 38;
    pub const GONE: u16 = 39;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Start {
        pub number: u64,
        pub hash: [u8; 32],
        pub chain: u64,
        /// The contracts the writer holds (None: the record does not say).
        pub held: Option<Vec<[u8; 20]>>,
    }

    impl Start {
        pub fn write(&self) -> Vec<u8> {
            let n = self.held.as_ref().map_or(0, |h| h.len());
            let mut o = Vec::with_capacity(48 + 20 * n);
            o.extend_from_slice(&self.number.to_le_bytes());
            o.extend_from_slice(&self.hash);
            o.extend_from_slice(&self.chain.to_le_bytes());
            for a in self.held.iter().flatten() {
                o.extend_from_slice(a);
            }
            o
        }
        pub fn read(b: &[u8]) -> Option<Start> {
            let rest = b.get(48..)?;
            let held = (!rest.is_empty()).then(|| rest.chunks(20).filter(|c| c.len() == 20).map(|c| c.try_into().unwrap()).collect());
            if rest.len() % 20 != 0 {
                return None;
            }
            Some(Start { number: u64_at(b, 0)?, hash: arr(b, 8)?, chain: u64_at(b, 40)?, held })
        }
    }

    /// BLOCK's flags. FROM_GOSSIP: the consensus layer named the block (its gossip); NOT_THE_CHILD: the records
    /// begin at another block than its parent (blocks between, or a chain that turned); BY_LIST: the block was
    /// followed by its access list (and any blocks between by theirs); FROM_PAYLOAD: the block came whole from the
    /// consensus layer (a builder's envelope, Glamsterdam on), its list with it.
    pub const FROM_GOSSIP: u32 = 1;
    pub const NOT_THE_CHILD: u32 = 2;
    pub const BY_LIST: u32 = 4;
    pub const FROM_PAYLOAD: u32 = 8;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Block {
        pub chain: u64,
        pub number: u64,
        pub time: u64,
        pub hash: [u8; 32],
        pub parent: [u8; 32],
        pub state_root: [u8; 32],
        pub flags: u32,
        pub changed: u32,
        pub base_number: u64,
        pub base_hash: [u8; 32],
        /// Wei a unit of gas (0: not known).
        pub base_fee: u64,
    }

    /// POOL's flags: the words that changed, and a listing of every pool.
    pub const POOL_PRICE: u32 = 1;
    pub const POOL_LIQUIDITY: u32 = 2;
    pub const POOL_FEES0: u32 = 4;
    pub const POOL_FEES1: u32 = 8;
    pub const POOL_ALL: u32 = 256;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Pool {
        pub number: u64,
        pub holder: [u8; 20],
        pub id: [u8; 32],
        pub flags: u32,
        pub sqrt_price: [u8; 20],
        pub tick: i32,
        pub liquidity: u128,
        pub fee_growth0: [u8; 32],
        pub fee_growth1: [u8; 32],
        pub lp_fee: u32,
        pub protocol_fee: u32,
    }

    impl Pool {
        pub fn write(&self) -> Vec<u8> {
            let mut o = Vec::with_capacity(176);
            o.extend_from_slice(&self.number.to_le_bytes());
            o.extend_from_slice(&self.holder);
            o.extend_from_slice(&self.id);
            o.extend_from_slice(&self.flags.to_le_bytes());
            o.extend_from_slice(&self.sqrt_price);
            o.extend_from_slice(&self.tick.to_le_bytes());
            o.extend_from_slice(&self.liquidity.to_le_bytes());
            o.extend_from_slice(&self.fee_growth0);
            o.extend_from_slice(&self.fee_growth1);
            o.extend_from_slice(&self.lp_fee.to_le_bytes());
            o.extend_from_slice(&self.protocol_fee.to_le_bytes());
            o
        }
        pub fn read(b: &[u8]) -> Option<Pool> {
            Some(Pool {
                number: u64_at(b, 0)?,
                holder: arr(b, 8)?,
                id: arr(b, 28)?,
                flags: u32_at(b, 60)?,
                sqrt_price: arr(b, 64)?,
                tick: i32::from_le_bytes(arr(b, 84)?),
                liquidity: u128::from_le_bytes(arr(b, 88)?),
                fee_growth0: arr(b, 104)?,
                fee_growth1: arr(b, 136)?,
                lp_fee: u32_at(b, 168)?,
                protocol_fee: u32_at(b, 172)?,
            })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Account {
        pub number: u64,
        pub address: [u8; 20],
        pub nonce: u64,
        pub balance: [u8; 32],
        pub storage_root: [u8; 32],
        pub code_hash: [u8; 32],
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Slot {
        pub number: u64,
        pub address: [u8; 20],
        pub key: [u8; 32],
        pub value: [u8; 32],
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Code {
        pub number: u64,
        pub address: [u8; 20],
        pub code: Vec<u8>,
    }

    impl Code {
        pub fn write(&self) -> Vec<u8> {
            let mut o = Vec::with_capacity(28 + self.code.len());
            o.extend_from_slice(&self.number.to_le_bytes());
            o.extend_from_slice(&self.address);
            o.extend_from_slice(&self.code);
            o
        }
        pub fn read(b: &[u8]) -> Option<Code> {
            Some(Code { number: u64_at(b, 0)?, address: arr(b, 8)?, code: b.get(28..)?.to_vec() })
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Held {
        pub number: u64,
        pub address: [u8; 20],
        pub slots: u64,
        pub storage_root: [u8; 32],
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Gone {
        pub number: u64,
        pub address: [u8; 20],
        pub key: [u8; 32],
    }

    impl Gone {
        pub fn write(&self) -> Vec<u8> {
            [&self.number.to_le_bytes()[..], &self.address, &self.key].concat()
        }
        pub fn read(b: &[u8]) -> Option<Gone> {
            Some(Gone { number: u64_at(b, 0)?, address: arr(b, 8)?, key: arr(b, 28)? })
        }
    }

    fn u64_at(b: &[u8], i: usize) -> Option<u64> {
        Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
    }

    fn u32_at(b: &[u8], i: usize) -> Option<u32> {
        Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
    }

    fn arr<const N: usize>(b: &[u8], i: usize) -> Option<[u8; N]> {
        b.get(i..i + N)?.try_into().ok()
    }

    impl Block {
        pub fn write(&self) -> Vec<u8> {
            let mut o = Vec::with_capacity(176);
            for n in [self.chain, self.number, self.time] {
                o.extend_from_slice(&n.to_le_bytes());
            }
            for w in [&self.hash, &self.parent, &self.state_root] {
                o.extend_from_slice(w);
            }
            o.extend_from_slice(&self.flags.to_le_bytes());
            o.extend_from_slice(&self.changed.to_le_bytes());
            o.extend_from_slice(&self.base_number.to_le_bytes());
            o.extend_from_slice(&self.base_hash);
            o.extend_from_slice(&self.base_fee.to_le_bytes());
            o
        }
        pub fn read(b: &[u8]) -> Option<Block> {
            // 168 bytes: an older writer's (no base fee); 169 to 175: cut short
            if (169..176).contains(&b.len()) {
                return None;
            }
            Some(Block {
                chain: u64_at(b, 0)?,
                number: u64_at(b, 8)?,
                time: u64_at(b, 16)?,
                hash: arr(b, 24)?,
                parent: arr(b, 56)?,
                state_root: arr(b, 88)?,
                flags: u32_at(b, 120)?,
                changed: u32_at(b, 124)?,
                base_number: u64_at(b, 128)?,
                base_hash: arr(b, 136)?,
                // (a writer before the field: none)
                base_fee: if b.len() >= 176 { u64_at(b, 168)? } else { 0 },
            })
        }
    }

    impl Account {
        pub fn write(&self) -> Vec<u8> {
            let mut o = Vec::with_capacity(132);
            o.extend_from_slice(&self.number.to_le_bytes());
            o.extend_from_slice(&self.address);
            o.extend_from_slice(&self.nonce.to_le_bytes());
            for w in [&self.balance, &self.storage_root, &self.code_hash] {
                o.extend_from_slice(w);
            }
            o
        }
        pub fn read(b: &[u8]) -> Option<Account> {
            Some(Account { number: u64_at(b, 0)?, address: arr(b, 8)?, nonce: u64_at(b, 28)?, balance: arr(b, 36)?, storage_root: arr(b, 68)?, code_hash: arr(b, 100)? })
        }
    }

    impl Slot {
        pub fn write(&self) -> Vec<u8> {
            let mut o = Vec::with_capacity(92);
            o.extend_from_slice(&self.number.to_le_bytes());
            o.extend_from_slice(&self.address);
            o.extend_from_slice(&self.key);
            o.extend_from_slice(&self.value);
            o
        }
        pub fn read(b: &[u8]) -> Option<Slot> {
            Some(Slot { number: u64_at(b, 0)?, address: arr(b, 8)?, key: arr(b, 28)?, value: arr(b, 60)? })
        }
    }

    impl Held {
        pub fn write(&self) -> Vec<u8> {
            let mut o = Vec::with_capacity(68);
            o.extend_from_slice(&self.number.to_le_bytes());
            o.extend_from_slice(&self.address);
            o.extend_from_slice(&self.slots.to_le_bytes());
            o.extend_from_slice(&self.storage_root);
            o
        }
        pub fn read(b: &[u8]) -> Option<Held> {
            Some(Held { number: u64_at(b, 0)?, address: arr(b, 8)?, slots: u64_at(b, 28)?, storage_root: arr(b, 36)? })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn records_are_written_and_read_back_and_one_cut_short_is_not_read() {
            let b = Block { chain: 1, number: 26_643_443, time: 1_797_500_000, hash: [1; 32], parent: [2; 32], state_root: [3; 32], flags: FROM_GOSSIP | NOT_THE_CHILD, changed: 7, base_number: 26_643_440, base_hash: [5; 32], base_fee: 412_000_000 };
            let a = Account { number: 9, address: [4; 20], nonce: 5, balance: [6; 32], storage_root: [7; 32], code_hash: [8; 32] };
            let s = Slot { number: 9, address: [4; 20], key: [9; 32], value: [0; 32] };
            let h = Held { number: 9, address: [4; 20], slots: 1_832_087, storage_root: [7; 32] };
            assert_eq!((b.write().len(), a.write().len(), s.write().len(), h.write().len()), (176, 132, 92, 68));
            assert_eq!((Block::read(&b.write()), Account::read(&a.write()), Slot::read(&s.write()), Held::read(&h.write())), (Some(b.clone()), Some(a.clone()), Some(s.clone()), Some(h.clone())));
            // longer is read, shorter is not
            let mut more = s.write();
            more.extend_from_slice(&[0xff; 8]);
            assert_eq!(Slot::read(&more), Some(s.clone()));
            assert_eq!((Block::read(&b.write()[..167]), Account::read(&a.write()[..131]), Slot::read(&s.write()[..91]), Held::read(&h.write()[..67])), (None, None, None, None));
            // a BLOCK of an older writer (168 bytes): no base fee
            assert_eq!(Block::read(&b.write()[..168]), Some(Block { base_fee: 0, ..b.clone() }));
            assert_eq!(Block::read(&b.write()[..175]), None);
            let p = Pool { number: 9, holder: [4; 20], id: [5; 32], flags: POOL_PRICE | POOL_FEES1, sqrt_price: [6; 20], tick: -887_272, liquidity: u128::MAX - 7, fee_growth0: [7; 32], fee_growth1: [8; 32], lp_fee: 500, protocol_fee: 0x44 };
            assert_eq!((p.write().len(), Pool::read(&p.write()), Pool::read(&p.write()[..175])), (176, Some(p.clone()), None));
            let st = Start { number: 7, hash: [3; 32], chain: 1, held: None };
            assert_eq!((Start::read(&st.write()), Start::read(&st.write()[..47])), (Some(st), None));
            let st = Start { number: 7, hash: [3; 32], chain: 1, held: Some(vec![[1; 20], [2; 20]]) };
            assert_eq!((Start::read(&st.write()), Start::read(&st.write()[..67])), (Some(st), None));
            let g = Gone { number: 9, address: [4; 20], key: [5; 32] };
            assert_eq!((g.write().len(), Gone::read(&g.write()), Gone::read(&g.write()[..59])), (60, Some(g), None));
            let c = Code { number: 9, address: [4; 20], code: vec![0x60, 0x80] };
            assert_eq!((Code::read(&c.write()), Code::read(&c.write()[..27])), (Some(c), None));
            assert_eq!(Code::read(&Code { number: 1, address: [1; 20], code: Vec::new() }.write()).unwrap().code, Vec::<u8>::new());
        }
    }
}
