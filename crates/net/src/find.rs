//! Where candidates come from: a public DNS node list (EIP-1459), or a file of `enode://` URLs and node records.
//!
//! A list is somebody else's words: what it names is dialled only at public addresses (cochain's `dialable`), and
//! every node proves its own key in the handshake.

use shard_p2p::nodes::{self, Node};

/// Up to `want` nodes of the list at `tree` (`enrtree://<key>@<name>`, or the name alone), in a random order. The walk
/// ends early (with what it found) once `stop` says so.
pub fn from_tree(tree: &str, want: usize, stop: &dyn Fn() -> bool) -> std::io::Result<Vec<Node>> {
    let (name, resolvers, mut out) = (nodes::tree_name(tree).unwrap_or(tree), nodes::resolvers(), Vec::new());
    let walked = nodes::walk(name, want, 3 * want + 50, &mut |x| if stop() { Err(std::io::ErrorKind::Interrupted.into()) } else { nodes::txt(x, &resolvers) }, &mut |n| out.push(n));
    match walked {
        Err(e) if e.kind() != std::io::ErrorKind::Interrupted || out.is_empty() && !stop() => Err(e),
        _ => Ok(out),
    }
}

/// The nodes a text names, one a line: `enode://` URLs and `enr:` records. A line that reads as neither is passed.
pub fn from_text(text: &str) -> Vec<Node> {
    text.lines().filter_map(|l| nodes::from_enode(l).or_else(|| nodes::from_enr(l))).filter(|n| nodes::dialable(&n.addr)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_are_read_from_a_text_and_only_public_ones_are_kept() {
        use shard_p2p::ecies::{new_key, secp};
        let key = secp256k1::PublicKey::from_secret_key(secp(), &new_key());
        let at = |ip: &str| Node { key, addr: format!("{ip}:30303").parse().unwrap(), udp: 30303 }.enode();
        let (good, id) = (at("18.138.108.67"), "0".repeat(128));
        let text = format!("# a comment\n{good}\n{}\nenode://{id}@18.138.108.67:30303\n{}\nnot a node\n", at("10.0.0.1"), at("127.0.0.1"));
        let found = from_text(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].addr.to_string(), "18.138.108.67:30303");
    }
}
