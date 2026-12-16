// From cochain at 303ee32 (crates/devp2p/src/handshake.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! The RLPx handshake (EIP-8 form): `auth` from the side that connected, `ack` back, and the session's secrets.
//!
//! ```text
//! auth = size || ecies(recipient, [sig, initiator-pubk, initiator-nonce, 4] || padding, size)
//! ack  = size || ecies(initiator, [recipient-ephemeral-pubk, recipient-nonce, 4] || padding, size)
//! sig  = sign(ephemeral-privkey, static-shared-secret ^ initiator-nonce)
//! ```
//!
//! Both roles are here: a listener only ever connects out (the initiator), but the other role is what the
//! specification's test vectors exercise and what lets two ends of this code be tested against each other.

use crate::ecies::{self, agree, from_pub64, pub64, secp};
use shard_base::keccak::{keccak256, Keccak};
use shard_base::rlp;
use secp256k1::ecdsa::{RecoverableSignature, RecoveryId};
use secp256k1::{Message, PublicKey, SecretKey};

/// What a session is keyed with once both messages have passed.
pub struct Secrets {
    pub aes: [u8; 32],
    pub mac: [u8; 32],
    /// The running MAC of what this side sends, and of what it receives.
    pub egress: Keccak,
    pub ingress: Keccak,
}

fn xor(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut o = [0u8; 32];
    for i in 0..32 {
        o[i] = a[i] ^ b[i];
    }
    o
}

/// A handshake message on the wire: its size, then the body encrypted for `to` with random padding after it.
fn seal(to: &PublicKey, body: &[u8]) -> Vec<u8> {
    // the padding makes the message's length say nothing, and tells it from the form before EIP-8 (100 bytes at least)
    let mut pad_len = [0u8; 1];
    ecies::random(&mut pad_len);
    let mut plain = body.to_vec();
    plain.resize(body.len() + 100 + pad_len[0] as usize % 100, 0);
    ecies::random(&mut plain[body.len()..]);
    let size = ((plain.len() + ecies::OVERHEAD) as u16).to_be_bytes();
    let mut iv = [0u8; 16];
    ecies::random(&mut iv);
    let mut out = size.to_vec();
    out.extend_from_slice(&ecies::encrypt(to, &plain, &size, &ecies::new_key(), &iv));
    out
}

/// The body of a handshake message (its RLP list's items), decrypted with `sk`. `wire`: size prefix and all.
fn open(sk: &SecretKey, wire: &[u8]) -> Option<Vec<u8>> {
    let size = u16::from_be_bytes(wire.get(..2)?.try_into().unwrap()) as usize;
    if wire.len() != 2 + size {
        return None;
    }
    let plain = ecies::decrypt(sk, &wire[2..], &wire[..2])?;
    // a list, then padding that is not read
    let (list, _) = rlp::item(&plain)?;
    list.list.then(|| list.body.to_vec())
}

/// How many bytes follow a handshake message's two-byte size.
pub fn size_of(prefix: &[u8; 2]) -> usize {
    u16::from_be_bytes(*prefix) as usize
}

/// The initiator's first message.
pub fn make_auth(static_sk: &SecretKey, remote: &PublicKey, eph: &SecretKey, nonce: &[u8; 32]) -> Vec<u8> {
    let token = agree(static_sk, remote);
    let (rid, sig) = secp().sign_ecdsa_recoverable(&Message::from_digest(xor(&token, nonce)), eph).serialize_compact();
    let mut sig65 = sig.to_vec();
    sig65.push(rid.to_i32() as u8);
    let mut items = Vec::new();
    rlp::put_bytes(&sig65, &mut items);
    rlp::put_bytes(&pub64(&PublicKey::from_secret_key(secp(), static_sk)), &mut items);
    rlp::put_bytes(nonce, &mut items);
    rlp::put_num(4, &mut items);
    let mut body = Vec::new();
    rlp::put_list(&items, &mut body);
    seal(remote, &body)
}

/// The recipient reads `auth`: who connects (its static key), its ephemeral key (recovered from the signature) and
/// its nonce.
pub fn read_auth(static_sk: &SecretKey, auth: &[u8]) -> Option<(PublicKey, PublicKey, [u8; 32])> {
    let body = open(static_sk, auth)?;
    let mut f = &body[..];
    let sig = rlp::take(&mut f)?.bytes()?;
    let initiator = from_pub64(rlp::take(&mut f)?.bytes()?)?;
    let nonce: [u8; 32] = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
    if sig.len() != 65 {
        return None;
    }
    let token = agree(static_sk, &initiator);
    let rs = RecoverableSignature::from_compact(&sig[..64], RecoveryId::from_i32(sig[64] as i32).ok()?).ok()?;
    let eph = secp().recover_ecdsa(&Message::from_digest(xor(&token, &nonce)), &rs).ok()?;
    Some((initiator, eph, nonce))
}

/// The recipient's answer.
pub fn make_ack(initiator: &PublicKey, eph: &SecretKey, nonce: &[u8; 32]) -> Vec<u8> {
    let mut items = Vec::new();
    rlp::put_bytes(&pub64(&PublicKey::from_secret_key(secp(), eph)), &mut items);
    rlp::put_bytes(nonce, &mut items);
    rlp::put_num(4, &mut items);
    let mut body = Vec::new();
    rlp::put_list(&items, &mut body);
    seal(initiator, &body)
}

/// The initiator reads `ack`: the recipient's ephemeral key and nonce.
pub fn read_ack(static_sk: &SecretKey, ack: &[u8]) -> Option<(PublicKey, [u8; 32])> {
    let body = open(static_sk, ack)?;
    let mut f = &body[..];
    let eph = from_pub64(rlp::take(&mut f)?.bytes()?)?;
    let nonce: [u8; 32] = rlp::take(&mut f)?.bytes()?.try_into().ok()?;
    Some((eph, nonce))
}

/// The session's secrets. `auth` and `ack` are the two messages exactly as they went over the wire.
pub fn secrets(initiator: bool, eph: &SecretKey, remote_eph: &PublicKey, initiator_nonce: &[u8; 32], recipient_nonce: &[u8; 32], auth: &[u8], ack: &[u8]) -> Secrets {
    let ephemeral = agree(eph, remote_eph);
    let cat = |a: &[u8], b: &[u8]| -> [u8; 32] {
        let mut k = Keccak::new();
        k.update(a).update(b);
        k.finish()
    };
    let shared = cat(&ephemeral, &keccak256(&[&recipient_nonce[..], &initiator_nonce[..]].concat()));
    let aes = cat(&ephemeral, &shared);
    let mac = cat(&ephemeral, &aes);
    // one running MAC a direction: the initiator's egress is the recipient's ingress
    let mut of_auth = Keccak::new();
    of_auth.update(&xor(&mac, recipient_nonce)).update(auth);
    let mut of_ack = Keccak::new();
    of_ack.update(&xor(&mac, initiator_nonce)).update(ack);
    let (egress, ingress) = if initiator { (of_auth, of_ack) } else { (of_ack, of_auth) };
    Secrets { aes, mac, egress, ingress }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shard_base::put::unhex;

    fn hex(s: &str) -> Vec<u8> {
        let clean: String = s.split_whitespace().collect();
        let mut b = Vec::new();
        assert!(unhex(clean.as_bytes(), &mut b), "the vector's hex");
        b
    }

    fn key(s: &str) -> SecretKey {
        SecretKey::from_slice(&hex(s)).unwrap()
    }

    fn pubkey(sk: &SecretKey) -> PublicKey {
        PublicKey::from_secret_key(secp(), sk)
    }

    // EIP-8's own test vectors: node A connects to node B
    const STATIC_A: &str = "49a7b37aa6f6645917e7b807e9d1c00d4fa71f18343b0d4122a4d2df64dd6fee";
    const STATIC_B: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";
    const EPH_A: &str = "869d6ecf5211f1cc60418a13b9d870b22959d0c16f02bec714c960dd2298a32d";
    const EPH_B: &str = "e238eb8e04fee6511ab04c6dd3c89ce097b11f25d584863ac2b6d5b35b1847e4";
    const NONCE_A: &str = "7e968bba13b6c50e2c4cd7f241cc0d64d1ac25c7f5952df231ac6a2bda8ee5d6";
    const NONCE_B: &str = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
    const AUTH_2: &str = "
        01b304ab7578555167be8154d5cc456f567d5ba302662433674222360f08d5f1534499d3678b513b
        0fca474f3a514b18e75683032eb63fccb16c156dc6eb2c0b1593f0d84ac74f6e475f1b8d56116b84
        9634a8c458705bf83a626ea0384d4d7341aae591fae42ce6bd5c850bfe0b999a694a49bbbaf3ef6c
        da61110601d3b4c02ab6c30437257a6e0117792631a4b47c1d52fc0f8f89caadeb7d02770bf999cc
        147d2df3b62e1ffb2c9d8c125a3984865356266bca11ce7d3a688663a51d82defaa8aad69da39ab6
        d5470e81ec5f2a7a47fb865ff7cca21516f9299a07b1bc63ba56c7a1a892112841ca44b6e0034dee
        70c9adabc15d76a54f443593fafdc3b27af8059703f88928e199cb122362a4b35f62386da7caad09
        c001edaeb5f8a06d2b26fb6cb93c52a9fca51853b68193916982358fe1e5369e249875bb8d0d0ec3
        6f917bc5e1eafd5896d46bd61ff23f1a863a8a8dcd54c7b109b771c8e61ec9c8908c733c0263440e
        2aa067241aaa433f0bb053c7b31a838504b148f570c0ad62837129e547678c5190341e4f1693956c
        3bf7678318e2d5b5340c9e488eefea198576344afbdf66db5f51204a6961a63ce072c8926c";
    const AUTH_3: &str = "
        01b8044c6c312173685d1edd268aa95e1d495474c6959bcdd10067ba4c9013df9e40ff45f5bfd6f7
        2471f93a91b493f8e00abc4b80f682973de715d77ba3a005a242eb859f9a211d93a347fa64b597bf
        280a6b88e26299cf263b01b8dfdb712278464fd1c25840b995e84d367d743f66c0e54a586725b7bb
        f12acca27170ae3283c1073adda4b6d79f27656993aefccf16e0d0409fe07db2dc398a1b7e8ee93b
        cd181485fd332f381d6a050fba4c7641a5112ac1b0b61168d20f01b479e19adf7fdbfa0905f63352
        bfc7e23cf3357657455119d879c78d3cf8c8c06375f3f7d4861aa02a122467e069acaf513025ff19
        6641f6d2810ce493f51bee9c966b15c5043505350392b57645385a18c78f14669cc4d960446c1757
        1b7c5d725021babbcd786957f3d17089c084907bda22c2b2675b4378b114c601d858802a55345a15
        116bc61da4193996187ed70d16730e9ae6b3bb8787ebcaea1871d850997ddc08b4f4ea668fbf3740
        7ac044b55be0908ecb94d4ed172ece66fd31bfdadf2b97a8bc690163ee11f5b575a4b44e36e2bfb2
        f0fce91676fd64c7773bac6a003f481fddd0bae0a1f31aa27504e2a533af4cef3b623f4791b2cca6
        d490";
    const ACK_2: &str = "
        01ea0451958701280a56482929d3b0757da8f7fbe5286784beead59d95089c217c9b917788989470
        b0e330cc6e4fb383c0340ed85fab836ec9fb8a49672712aeabbdfd1e837c1ff4cace34311cd7f4de
        05d59279e3524ab26ef753a0095637ac88f2b499b9914b5f64e143eae548a1066e14cd2f4bd7f814
        c4652f11b254f8a2d0191e2f5546fae6055694aed14d906df79ad3b407d94692694e259191cde171
        ad542fc588fa2b7333313d82a9f887332f1dfc36cea03f831cb9a23fea05b33deb999e85489e645f
        6aab1872475d488d7bd6c7c120caf28dbfc5d6833888155ed69d34dbdc39c1f299be1057810f34fb
        e754d021bfca14dc989753d61c413d261934e1a9c67ee060a25eefb54e81a4d14baff922180c395d
        3f998d70f46f6b58306f969627ae364497e73fc27f6d17ae45a413d322cb8814276be6ddd13b885b
        201b943213656cde498fa0e9ddc8e0b8f8a53824fbd82254f3e2c17e8eaea009c38b4aa0a3f306e8
        797db43c25d68e86f262e564086f59a2fc60511c42abfb3057c247a8a8fe4fb3ccbadde17514b7ac
        8000cdb6a912778426260c47f38919a91f25f4b5ffb455d6aaaf150f7e5529c100ce62d6d92826a7
        1778d809bdf60232ae21ce8a437eca8223f45ac37f6487452ce626f549b3b5fdee26afd2072e4bc7
        5833c2464c805246155289f4";
    const ACK_3: &str = "
        01f004076e58aae772bb101ab1a8e64e01ee96e64857ce82b1113817c6cdd52c09d26f7b90981cd7
        ae835aeac72e1573b8a0225dd56d157a010846d888dac7464baf53f2ad4e3d584531fa203658fab0
        3a06c9fd5e35737e417bc28c1cbf5e5dfc666de7090f69c3b29754725f84f75382891c561040ea1d
        dc0d8f381ed1b9d0d4ad2a0ec021421d847820d6fa0ba66eaf58175f1b235e851c7e2124069fbc20
        2888ddb3ac4d56bcbd1b9b7eab59e78f2e2d400905050f4a92dec1c4bdf797b3fc9b2f8e84a482f3
        d800386186712dae00d5c386ec9387a5e9c9a1aca5a573ca91082c7d68421f388e79127a5177d4f8
        590237364fd348c9611fa39f78dcdceee3f390f07991b7b47e1daa3ebcb6ccc9607811cb17ce51f1
        c8c2c5098dbdd28fca547b3f58c01a424ac05f869f49c6a34672ea2cbbc558428aa1fe48bbfd6115
        8b1b735a65d99f21e70dbc020bfdface9f724a0d1fb5895db971cc81aa7608baa0920abb0a565c9c
        436e2fd13323428296c86385f2384e408a31e104670df0791d93e743a3a5194ee6b076fb6323ca59
        3011b7348c16cf58f66b9633906ba54a2ee803187344b394f75dd2e663a57b956cb830dd7a908d4f
        39a2336a61ef9fda549180d4ccde21514d117b6c6fd07a9102b5efe710a32af4eeacae2cb3b1dec0
        35b9593b48b9d3ca4c13d245d5f04169b0b1";

    #[test]
    fn the_test_vectors_of_eip_8() {
        let (a, b, eph_a, eph_b) = (key(STATIC_A), key(STATIC_B), key(EPH_A), key(EPH_B));
        let nonce_a: [u8; 32] = hex(NONCE_A).try_into().unwrap();
        let nonce_b: [u8; 32] = hex(NONCE_B).try_into().unwrap();
        // B reads both of A's auth messages (the second has a later version and extra list elements: ignored)
        for auth in [AUTH_2, AUTH_3] {
            let (who, eph, nonce) = read_auth(&b, &hex(auth)).expect("auth is read");
            assert_eq!(who, pubkey(&a), "the initiator's static key");
            assert_eq!(eph, pubkey(&eph_a), "its ephemeral key, recovered from the signature");
            assert_eq!(nonce, nonce_a);
        }
        // A reads both of B's acks
        for ack in [ACK_2, ACK_3] {
            let (eph, nonce) = read_ack(&a, &hex(ack)).expect("ack is read");
            assert_eq!(eph, pubkey(&eph_b));
            assert_eq!(nonce, nonce_b);
        }
        // "Node B derives the connection secrets for (Auth2, Ack2) as follows"
        let (auth, ack) = (hex(AUTH_2), hex(ACK_2));
        let mut s = secrets(false, &eph_b, &pubkey(&eph_a), &nonce_a, &nonce_b, &auth, &ack);
        assert_eq!(s.aes[..], hex("80e8632c05fed6fc2a13b0f8d31a3cf645366239170ea067065aba8e28bac487")[..]);
        assert_eq!(s.mac[..], hex("2ea74ec5dae199227dff1af715362700e989d889d7a493cb0639691efb8e5f98")[..]);
        // "Running B's ingress-mac keccak state on the string "foo" yields the hash"
        s.ingress.update(b"foo");
        assert_eq!(s.ingress.digest()[..], hex("0c7ec6340062cc46f5e9f1e3cf86f8c8c403c5a0964f5df0ebd34a75ddc86db5")[..]);
        // and A, from its side, comes to the same keys with the two MACs the other way round
        let sa = secrets(true, &eph_a, &pubkey(&eph_b), &nonce_a, &nonce_b, &auth, &ack);
        assert_eq!((sa.aes, sa.mac), (s.aes, s.mac));
        let mut eg = sa.egress.clone();
        eg.update(b"foo");
        assert_eq!(eg.digest(), s.ingress.digest());
        // the wrong key reads neither
        assert!(read_auth(&a, &hex(AUTH_2)).is_none());
        assert!(read_ack(&b, &hex(ACK_2)).is_none());
    }

    #[test]
    fn two_ends_of_this_code_shake_hands() {
        for _ in 0..8 {
            let (a, b, eph_a, eph_b) = (ecies::new_key(), ecies::new_key(), ecies::new_key(), ecies::new_key());
            let (mut na, mut nb) = ([0u8; 32], [0u8; 32]);
            ecies::random(&mut na);
            ecies::random(&mut nb);
            let auth = make_auth(&a, &pubkey(&b), &eph_a, &na);
            assert_eq!(auth.len(), 2 + size_of(&auth[..2].try_into().unwrap()));
            let (who, eph, nonce) = read_auth(&b, &auth).unwrap();
            assert_eq!((who, eph, nonce), (pubkey(&a), pubkey(&eph_a), na));
            let ack = make_ack(&who, &eph_b, &nb);
            let (eph2, nonce2) = read_ack(&a, &ack).unwrap();
            assert_eq!((eph2, nonce2), (pubkey(&eph_b), nb));
            let sa = secrets(true, &eph_a, &eph2, &na, &nb, &auth, &ack);
            let sb = secrets(false, &eph_b, &eph, &na, &nb, &auth, &ack);
            assert_eq!((sa.aes, sa.mac), (sb.aes, sb.mac));
            assert_eq!(sa.egress.digest(), sb.ingress.digest());
            assert_eq!(sa.ingress.digest(), sb.egress.digest());
            assert_ne!(sa.egress.digest(), sa.ingress.digest());
            // a message cut short, or with a byte changed, is not read
            assert!(read_auth(&b, &auth[..auth.len() - 1]).is_none());
            let mut bad = auth.clone();
            bad[40] ^= 1;
            assert!(read_auth(&b, &bad).is_none());
            assert!(read_ack(&a, &[]).is_none());
        }
    }
}
