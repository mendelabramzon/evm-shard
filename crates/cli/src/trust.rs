//! A header that is trusted, by its number and its hash, and the file in which the last one proved from it is kept: what another
//! chain's signers say is worth something only from a beginning that somebody vouches for (Polygon's Heimdall:
//! [`crate::polygon`]).
//!
//! A header can be a beginning for a while only -- as long as those who signed after it have a stake to lose --, so a node that is
//! to come back after weeks needs the last one it proved, not the first. The file has that one, and on its next line which one it
//! all began with and by whose word.

use crate::hex::{hex, unhex};
use std::io::Write;

/// A header: its number and its hash.
pub type Point = (u64, [u8; 32]);

/// As it is written down: `NUMBER:0xHASH`.
pub fn point(s: &str) -> Option<Point> {
    let (number, hash) = s.trim().split_once(':')?;
    Some((number.parse().ok()?, unhex(hash)?))
}

pub fn written((number, hash): Point) -> String {
    format!("{number}:0x{}", hex(&hash))
}

/// What the file has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// The last header that was proved.
    pub last: Point,
    /// The one it all began with, as it was written down, and by whose word.
    pub from: String,
    pub by: String,
}

impl Kept {
    pub fn read(text: &str) -> Option<Kept> {
        let (last, rest) = text.trim().split_once('\n').unwrap_or((text.trim(), ""));
        let (from, by) = rest.trim().strip_prefix("from ").and_then(|r| r.split_once(" by ")).unwrap_or((last, "--trust-file"));
        Some(Kept { last: point(last)?, from: from.into(), by: by.into() })
    }

    fn write(&self) -> String {
        format!("{}\nfrom {} by {}\n", written(self.last), self.from, self.by)
    }

    /// Kept in `file`.
    pub fn keep(&self, file: &str) {
        keep(file, &self.write());
    }

    /// What `file` has. One that does not read is no reason to stand still: it is said, set aside, and all begins as if there were
    /// none.
    pub fn of(file: &str) -> Option<Kept> {
        let why = match std::fs::read_to_string(file) {
            Ok(text) => match Kept::read(&text) {
                Some(k) => return Some(k),
                None => "it does not say NUMBER:0xHASH".to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => e.to_string(),
        };
        let aside = format!("{file}.set-aside");
        let moved = std::fs::rename(file, &aside).map_or_else(|e| format!("it could not be set aside: {e}"), |_| format!("set aside as {aside}"));
        println!("{file}: {why}: {moved}; what is trusted is looked for as if there were none");
        None
    }
}

/// `text` as all that a file says: written beside it, down to the disk, and moved into its place, so that it is whole or as it
/// was, whatever ends the machine in between.
pub fn keep(file: &str, text: &str) {
    let new = format!("{file}.new");
    let write = || {
        let mut f = std::fs::File::create(&new)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&new, file)
    };
    if let Err(e) = write() {
        println!("{file}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trusted_header_is_its_number_and_its_hash() {
        let hash = "0x".to_string() + &"ab".repeat(32);
        assert_eq!(point(&format!(" 60919986:{hash}\n")), Some((60_919_986, [0xab; 32])));
        for bad in ["", "60919986", &hash, "x:0x00", &format!("60919986:{}", &hash[..64])] {
            assert!(point(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_file_says_where_it_all_began_and_one_that_does_not_read_is_set_aside() {
        let file = std::env::temp_dir().join(format!("evm-shard-trust-{}", std::process::id())).to_string_lossy().into_owned();
        assert_eq!(Kept::of(&file), None, "none there yet");
        let k = Kept { last: (7, [0xab; 32]), from: written((5, [1; 32])), by: "2 public nodes that agree".into() };
        k.keep(&file);
        assert_eq!(Kept::of(&file), Some(k));
        // a file of one line: by a hand
        let one = written((9, [3; 32]));
        assert_eq!(Kept::read(&(one.clone() + "\n")), Some(Kept { last: (9, [3; 32]), from: one, by: "--trust-file".into() }));
        // an empty one, as a power cut can leave it: the next beginning is as if there were none
        std::fs::write(&file, "").unwrap();
        assert_eq!(Kept::of(&file), None);
        assert!(!std::path::Path::new(&file).exists());
        std::fs::remove_file(format!("{file}.set-aside")).unwrap();
    }
}
