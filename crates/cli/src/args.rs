//! The command line: a command, then `--name value` pairs (a name alone is a switch; a name may come again).

pub struct Args {
    pub cmd: String,
    flags: Vec<(String, String)>,
}

impl Args {
    pub fn read() -> Args {
        Self::of(std::env::args().skip(1))
    }

    pub fn of(words: impl Iterator<Item = String>) -> Args {
        let mut words = words.peekable();
        let (cmd, mut flags) = (words.next().unwrap_or_default(), Vec::new());
        while let Some(w) = words.next() {
            if !w.starts_with("--") {
                crate::die(&format!("'{w}': a flag begins with --"));
            }
            let value = match words.peek() {
                Some(v) if !v.starts_with("--") => words.next().unwrap(),
                _ => String::new(),
            };
            flags.push((w, value));
        }
        Args { cmd, flags }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.flags.iter().filter(|(n, _)| n == name).map(|(_, v)| v.as_str()).collect()
    }

    pub fn has(&self, name: &str) -> bool {
        self.flags.iter().any(|(n, _)| n == name)
    }

    pub fn num(&self, name: &str, default: u64) -> u64 {
        match self.get(name) {
            None => default,
            Some(v) => v.replace('_', "").parse().unwrap_or_else(|_| crate::die(&format!("{name} {v}: not a number"))),
        }
    }
}
