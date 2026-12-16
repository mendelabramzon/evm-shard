//! Bytes as hex, and back.

pub fn hex(b: &[u8]) -> String {
    let mut o = Vec::with_capacity(2 * b.len());
    cochain_core::put::put_hex_bare(&mut o, b);
    String::from_utf8(o).unwrap()
}

/// The first bytes of a hash, enough to tell it from another in a line.
pub fn short(b: &[u8]) -> String {
    hex(&b[..b.len().min(4)])
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let mut out = Vec::new();
    cochain_core::put::unhex(s.trim().as_bytes(), &mut out).then_some(())?;
    out.try_into().ok()
}

/// A count of bytes as a reader takes it in.
pub fn size(n: u64) -> String {
    match n {
        0..=9_999 => format!("{n} B"),
        10_000..=9_999_999 => format!("{:.1} KB", n as f64 / 1e3),
        _ => format!("{:.2} MB", n as f64 / 1e6),
    }
}

pub fn ms(d: std::time::Duration) -> String {
    format!("{:.0} ms", d.as_secs_f64() * 1e3)
}
