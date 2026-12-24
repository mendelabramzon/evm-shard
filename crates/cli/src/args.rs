//! The command line: a command, then `--name value` pairs (a name alone is a switch; a name may come again).
//! `--args FILE` stands for the words of FILE (`#` to the end of a line is a comment): a service's flags live in a
//! file, so that changing them needs no change to its unit. `--args-if FILE`: the same, and nothing if there is no such
//! file -- one that only the service may read, for the addresses that have somebody's key in them.

#[derive(Clone)]
pub struct Args {
    pub cmd: String,
    /// Each flag: its name, its value (empty for a switch), and whether a value was given (an empty one too).
    flags: Vec<(String, String, bool)>,
}

impl Args {
    pub fn read() -> Args {
        let mut words: Vec<String> = Vec::new();
        let mut argv = std::env::args().skip(1);
        while let Some(w) = argv.next() {
            if w == "--args" || w == "--args-if" {
                let file = argv.next().unwrap_or_else(|| crate::die(&format!("{w} FILE")));
                match std::fs::read_to_string(&file) {
                    Ok(text) => words.extend(Self::words(&text)),
                    Err(e) if w == "--args-if" && e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => crate::die(&format!("{file}: {e}")),
                }
            } else {
                words.push(w);
            }
        }
        Self::of(words.into_iter())
    }

    /// The words of a file of flags.
    pub fn words(text: &str) -> Vec<String> {
        text.lines().map(|l| l.split('#').next().unwrap_or("")).flat_map(|l| l.split_whitespace().map(str::to_string)).collect()
    }

    pub fn of(words: impl Iterator<Item = String>) -> Args {
        let mut words = words.peekable();
        let (cmd, mut flags) = (words.next().unwrap_or_default(), Vec::new());
        while let Some(w) = words.next() {
            if !w.starts_with("--") {
                crate::die(&format!("'{}': a flag begins with --", crate::web::shown(&w)));
            }
            let (value, given) = match words.peek() {
                Some(v) if !v.starts_with("--") => (words.next().unwrap(), true),
                _ => (String::new(), false),
            };
            flags.push((w, value, given));
        }
        Args { cmd, flags }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(n, ..)| n == name).map(|(_, v, _)| v.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.flags.iter().filter(|(n, ..)| n == name).map(|(_, v, _)| v.as_str()).collect()
    }

    /// The names of the flags given, in order (a name given twice is here twice).
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.flags.iter().map(|(n, ..)| n.as_str())
    }

    /// Whether a value was given to the flag anywhere (an empty word is a value given: `--send ""` is not a switch).
    pub fn valued(&self, name: &str) -> bool {
        self.flags.iter().any(|(n, _, given)| n == name && *given)
    }

    /// Every flag one that the command knows: those that take a value given with one, the switches without. (One that is passed
    /// over in silence is one somebody counts on.)
    pub fn known(&self, valued: &[&str], switches: &[&str]) -> Result<(), String> {
        for (name, value, given) in &self.flags {
            match (valued.contains(&name.as_str()), switches.contains(&name.as_str())) {
                (_, true) if *given => return Err(format!("{name} takes no value: give it, or leave it out")),
                (true, _) if value.is_empty() => return Err(format!("{name}: a value is asked for")),
                (false, false) => return Err(format!("{}: not a flag of {}'s", crate::web::shown(name), self.cmd)),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(n, ..)| n == name)
    }

    pub fn num(&self, name: &str, default: u64) -> u64 {
        match self.get(name) {
            None => default,
            Some(v) => v.replace('_', "").parse().unwrap_or_else(|_| crate::die(&format!("{name} {}: not a number", crate::web::shown(v)))),
        }
    }
}

/// The flags that a file of this program reads, tests aside.
#[cfg(test)]
pub fn read_in(source: &'static str) -> std::collections::BTreeSet<&'static str> {
    let own = source.split("\nmod tests {").next().unwrap();
    ["a.get(\"", "a.num(\"", "a.has(\"", "a.all(\""].iter().flat_map(|c| own.split(c).skip(1)).map(|x| x.split('"').next().unwrap()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_are_read_from_a_file_and_the_command_line_alike() {
        let words = Args::words("# the service's flags\n--network 1   # mainnet\n--sessions 3 --snap 1\n\n--heads /dev/shm/cochain/beacon.ring\n");
        assert_eq!(words, ["--network", "1", "--sessions", "3", "--snap", "1", "--heads", "/dev/shm/cochain/beacon.ring"]);
        let a = Args::of(["run".to_string()].into_iter().chain(words));
        assert_eq!((a.cmd.as_str(), a.num("--network", 0), a.num("--sessions", 0), a.get("--heads")), ("run", 1, 3, Some("/dev/shm/cochain/beacon.ring")));
    }
}
