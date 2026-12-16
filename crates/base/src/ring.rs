// From cochain at 303ee32 (crates/core/src/ring.rs): evm-shard's own copy, so that it builds alone. Kept in step by hand.
//! The bus: a broadcast ring in shared memory. ONE writer, any number of readers, in any number of processes.
//!
//! A listener must never wait for whoever reads it -- a slow disk, a client that fell behind, a decoder being
//! restarted. So the writer writes on and never looks back: a reader that falls a whole lap behind is LAPPED, is told
//! how many records it missed, and goes on from the newest one. The ring is a file (put it on `/dev/shm`): it outlives
//! its writer, so a listener can be replaced by a new binary and its readers notice nothing but the `epoch`.
//!
//! ```text
//! file = [ header page, 4096 bytes ][ data, a power of two bytes ]
//! record = [ len u32 | kind u16 | src u16 ][ seq u64 ][ ts_ns u64 ][ payload, padded to 8 bytes ]
//! ```
//!
//! Positions are byte counts since the ring was made (u64: they never wrap); a record never straddles the end of the
//! data -- the rest of a lap it does not fit in is a `PAD` record. The header page holds three positions:
//!
//! * `tail`: every record below it is whole. The one commit point.
//! * `intent`: where the writer's NEXT record will end, written BEFORE its first byte. A reader that copied a record
//!   at `p` holds a whole one if and only if, after the copy, `intent - p <= capacity`: nothing had been announced
//!   over those bytes.
//! * `latest`: where the newest whole record starts (where a lapped reader goes on).
//!
//! Every word of the file is read and written as an atomic (the data too: word by word, relaxed), so the claim above
//! rests on the language's own rules and not on what a processor happens to do: the writer's announcement is followed
//! by a release fence, the reader's check is preceded by an acquire fence, and a reader that saw any byte of a new
//! record therefore sees the announcement. On x86 the fences cost nothing; on ARM they are what makes it true.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{
    fence, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

pub use crate::rec::PAD;

pub const MAGIC: u64 = u64::from_le_bytes(*b"COCHAIN1");
/// Bytes of a record before its payload.
pub const REC_HDR: usize = 24;

const HDR_BYTES: usize = 4096;
const HDR_WORDS: usize = HDR_BYTES / 8;
const N_MARKS: usize = 64;
// the header page, in words (each position on a cache line of its own)
const W_MAGIC: usize = 0;
const W_CAP: usize = 1;
const W_CREATED: usize = 2;
const W_EPOCH: usize = 3;
const W_PID: usize = 4;
// Optional relay diagnostics in otherwise unused header words. No change to the record format.
const W_BEAT: usize = 5;
const W_DELAY: usize = 6;
const W_MISSED: usize = 7;
const W_INTENT: usize = 8;
const W_TAIL: usize = 16;
const W_LATEST: usize = 24;
const W_MARKS: usize = 64;
const NONE: u64 = u64::MAX;

struct Map {
    ptr: *mut libc::c_void,
    len: usize,
    _file: File,
}

// the mapping is plain shared memory, reached only through atomics
unsafe impl Send for Map {}

impl Map {
    fn new(file: File, len: usize, write: bool) -> io::Result<Map> {
        let prot = if write { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
        // SAFETY: a fresh shared mapping of a file we hold open; checked for failure
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Map { ptr, len, _file: file })
    }

    #[inline]
    fn words(&self) -> &[AtomicU64] {
        // SAFETY: the mapping is page-aligned, `len` is a multiple of 8 and it lives as long as `self`; every access
        // to it, in this process and in every other, is an atomic load or store (a reader's mapping is read-only and
        // a reader only loads)
        unsafe { std::slice::from_raw_parts(self.ptr as *const AtomicU64, self.len / 8) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`, unmapped once
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// The first word of a record: (payload bytes, kind, src).
#[inline]
fn head(w0: u64) -> (usize, u16, u16) {
    ((w0 & 0xffff_ffff) as usize, (w0 >> 32) as u16, (w0 >> 48) as u16)
}

#[inline]
fn rec_bytes(len: usize) -> usize {
    (REC_HDR + len + 7) & !7
}

/// Whether the bytes from `p` on are as they were written: nothing has been announced over them.
#[inline]
fn whole(w: &[AtomicU64], cap: u64, p: u64) -> bool {
    fence(Acquire);
    w[W_INTENT].load(Relaxed).wrapping_sub(p) <= cap
}

/// The sequence number of the last record below `tail` (0: the ring is empty). `None`: could not be told (the walk
/// from `latest` was lapped while it ran).
fn last_seq(w: &[AtomicU64], cap: u64, tail: u64) -> Option<u64> {
    if tail == 0 {
        return Some(0);
    }
    let latest = w[W_LATEST].load(Acquire);
    let start = if latest == NONE { 0 } else { latest };
    let (mut p, mut seq) = (start, None);
    for _ in 0..64 {
        if p >= tail {
            break;
        }
        let idx = (p & (cap - 1)) as usize;
        let room = cap as usize - idx;
        let (len, kind, _) = head(w[HDR_WORDS + idx / 8].load(Relaxed));
        if kind == PAD {
            p += room as u64;
            continue;
        }
        let rec = rec_bytes(len);
        if rec > room {
            return None;
        }
        seq = Some(w[HDR_WORDS + idx / 8 + 1].load(Relaxed));
        p += rec as u64;
    }
    if p != tail || !whole(w, cap, start) {
        return None;
    }
    seq
}

/// The one writer of a ring.
pub struct Writer {
    map: Map,
    cap: u64,
    mask: u64,
    tail: u64,
    seq: u64,
    slice_shift: u32,
    last_slice: usize,
    max_rec: usize,
}

impl Writer {
    /// The ring's size in bytes (evm-shard's addition).
    pub fn capacity(&self) -> u64 {
        self.cap
    }

    /// Makes the ring at `path` (`capacity` bytes of data: a power of two, 4096 at least), or takes over one of the
    /// same capacity that a writer left: its records stay, the sequence goes on. Fails if the ring has a writer.
    pub fn create(path: &Path, capacity: usize) -> io::Result<Writer> {
        if !capacity.is_power_of_two() || !(4096..=1usize << 40).contains(&capacity) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a ring's capacity is a power of two, 4096 bytes at least"));
        }
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        // SAFETY: flock on a descriptor we own
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "the ring has a writer already"));
        }
        let want = (HDR_BYTES + capacity) as u64;
        match file.metadata()?.len() {
            0 => file.set_len(want)?,
            n if n == want => {}
            _ => return Err(bad("a ring of another size is at this path")),
        }
        let map = Map::new(file, want as usize, true)?;
        let w = map.words();
        let cap = capacity as u64;
        match w[W_MAGIC].load(Acquire) {
            0 => {
                w[W_CAP].store(cap, Relaxed);
                w[W_CREATED].store(crate::now_ns(), Relaxed);
                w[W_LATEST].store(NONE, Relaxed);
                for m in 0..N_MARKS {
                    w[W_MARKS + m].store(NONE, Relaxed);
                }
                w[W_MAGIC].store(MAGIC, Release);
            }
            MAGIC if w[W_CAP].load(Relaxed) == cap => {}
            _ => return Err(bad("not a ring of this capacity")),
        }
        let tail = w[W_TAIL].load(Acquire);
        // a record a dead writer had begun is abandoned: no reader ever went past the tail
        w[W_INTENT].store(tail, Release);
        let seq = last_seq(w, cap, tail).ok_or_else(|| bad("the ring's last record cannot be read"))?;
        w[W_BEAT].store(0, Release);
        w[W_EPOCH].fetch_add(1, Release);
        w[W_PID].store(std::process::id() as u64, Relaxed);
        // (evm-shard's change to cochain's file: a writer that takes a ring over keeps the mark of the slice it goes on
        // in, if the mark is of this lap -- else its first record moved the mark past the slice's earlier records, and
        // a reader that seeks the oldest began after them)
        let slice_shift = capacity.trailing_zeros() - 6;
        let next_slice = ((tail & (cap - 1)) >> slice_shift) as usize;
        let slice_start = tail - (tail & ((1u64 << slice_shift) - 1));
        let mark = w[W_MARKS + next_slice].load(Acquire);
        let last_slice = if mark != NONE && mark >= slice_start && mark < tail { next_slice } else { usize::MAX };
        Ok(Writer { cap, mask: cap - 1, tail, seq, slice_shift, last_slice, max_rec: capacity / 4, map })
    }

    /// One heartbeat that traversed the same queue as records. Delay includes clock skew.
    pub fn relay_beat(&mut self, received_ns: u64, sent_ns: u64, missed: u64) {
        let w = self.map.words();
        w[W_DELAY].store(received_ns.saturating_sub(sent_ns), Relaxed);
        w[W_MISSED].store(missed, Relaxed);
        w[W_BEAT].store(received_ns, Release);
    }

    /// The largest payload a record of this ring can carry (a quarter of the ring, less the header).
    pub fn max_payload(&self) -> usize {
        self.max_rec - REC_HDR
    }

    /// Bytes published since the ring was made.
    pub fn tail(&self) -> u64 {
        self.tail
    }

    /// The sequence number of the last record published (0: none yet).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Publishes one record whose payload is `parts` one after another; returns its sequence number. Never waits.
    /// `None`: the payload is larger than [`Writer::max_payload`], or `kind` is [`PAD`].
    pub fn publish(&mut self, kind: u16, src: u16, ts_ns: u64, parts: &[&[u8]]) -> Option<u64> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let rec = rec_bytes(len);
        if rec > self.max_rec || kind == PAD {
            return None;
        }
        let w = self.map.words();
        let mut start = self.tail;
        let mut idx = (start & self.mask) as usize;
        let room = self.cap as usize - idx;
        let pad = if rec > room { room } else { 0 };
        // the announcement, before a byte is written: see `whole`
        let new_tail = start + (pad + rec) as u64;
        w[W_INTENT].store(new_tail, Relaxed);
        fence(Release);
        if pad > 0 {
            w[HDR_WORDS + idx / 8].store(0, Relaxed); // a PAD: the rest of this lap
            start += pad as u64;
            idx = 0;
        }
        let base = HDR_WORDS + idx / 8;
        let seq = self.seq + 1;
        w[base].store(len as u64 | (kind as u64) << 32 | (src as u64) << 48, Relaxed);
        w[base + 1].store(seq, Relaxed);
        w[base + 2].store(ts_ns, Relaxed);
        // the payload, eight bytes a word, as the bytes lie in memory on a little-endian machine
        let (mut at, mut acc, mut n) = (base + 3, 0u64, 0u32);
        for part in parts {
            let mut p = *part;
            while n > 0 && !p.is_empty() {
                acc |= (p[0] as u64) << (8 * n);
                n += 1;
                p = &p[1..];
                if n == 8 {
                    w[at].store(acc, Relaxed);
                    at += 1;
                    acc = 0;
                    n = 0;
                }
            }
            let mut chunks = p.chunks_exact(8);
            for c in &mut chunks {
                w[at].store(u64::from_le_bytes(c.try_into().unwrap()), Relaxed);
                at += 1;
            }
            for &b in chunks.remainder() {
                acc |= (b as u64) << (8 * n);
                n += 1;
            }
        }
        if n > 0 {
            w[at].store(acc, Relaxed);
        }
        // the first record that starts in each 64th of the ring: where a reader that wants the oldest may begin
        let slice = idx >> self.slice_shift;
        if slice != self.last_slice {
            w[W_MARKS + slice].store(start, Relaxed);
            self.last_slice = slice;
        }
        w[W_TAIL].store(new_tail, Release);
        w[W_LATEST].store(start, Release);
        self.tail = new_tail;
        self.seq = seq;
        Some(seq)
    }
}

/// Where [`Reader::seek_seq`] left a reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    /// The next record read is the one asked for.
    At,
    /// The ring holds it no more; the oldest it holds is `oldest` (0: none). The reader did not move.
    Gone { oldest: u64 },
    /// It is not written yet; the newest is `newest` (0: none). The reader did not move.
    Ahead { newest: u64 },
}

/// From the record at `p`, the first for which `stop(seq, stamp)` holds: (its position, its sequence number). Reads
/// records' heads only. `None`: the tail came first, or the ring was written over the walk while it ran.
fn walk(w: &[AtomicU64], cap: u64, mut p: u64, stop: impl Fn(u64, u64) -> bool) -> Option<(u64, u64)> {
    let tail = w[W_TAIL].load(Acquire);
    while p < tail {
        let idx = (p & (cap - 1)) as usize;
        let room = cap as usize - idx;
        let base = HDR_WORDS + idx / 8;
        let (len, kind, _) = head(w[base].load(Relaxed));
        if kind == PAD {
            if !whole(w, cap, p) {
                return None;
            }
            p += room as u64;
            continue;
        }
        let rec = rec_bytes(len);
        let (seq, ts) = (w[base + 1].load(Relaxed), w[base + 2].load(Relaxed));
        if rec > room || !whole(w, cap, p) {
            return None;
        }
        if stop(seq, ts) {
            return Some((p, seq));
        }
        p += rec as u64;
    }
    None
}

/// One record, as a reader holds it until its next call.
#[derive(Debug)]
pub struct Rec<'a> {
    pub kind: u16,
    pub src: u16,
    pub seq: u64,
    pub ts_ns: u64,
    pub data: &'a [u8],
}

#[derive(Debug)]
pub enum Poll<'a> {
    /// Nothing new.
    Empty,
    /// This many records were written over before the reader came to them; the next call goes on with the newest.
    Lost(u64),
    Rec(Rec<'a>),
}

/// A reader of a ring: its own place, its own pace. It never touches the ring's memory but to load from it.
pub struct Reader {
    map: Map,
    cap: u64,
    mask: u64,
    cursor: u64,
    expect: u64, // the sequence number the next record should carry (0: not known yet)
    buf: Vec<u64>,
    lost: u64,
}

impl Reader {
    /// Opens the ring at `path`, at its tail: the first record read is the next one published.
    pub fn open(path: &Path) -> io::Result<Reader> {
        let file = File::open(path)?;
        let len = file.metadata()?.len() as usize;
        if len < HDR_BYTES + 4096 || !(len - HDR_BYTES).is_power_of_two() {
            return Err(bad("not a ring"));
        }
        let map = Map::new(file, len, false)?;
        let cap = (len - HDR_BYTES) as u64;
        let w = map.words();
        if w[W_MAGIC].load(Acquire) != MAGIC || w[W_CAP].load(Relaxed) != cap {
            return Err(bad("not a ring"));
        }
        let mut r = Reader { map, cap, mask: cap - 1, cursor: 0, expect: 0, buf: Vec::new(), lost: 0 };
        r.seek_tail();
        Ok(r)
    }

    /// To the tail: only what is published from now on.
    pub fn seek_tail(&mut self) {
        let w = self.map.words();
        let tail = w[W_TAIL].load(Acquire);
        self.cursor = tail;
        self.expect = last_seq(w, self.cap, tail).map_or(0, |s| s + 1);
    }

    /// To the newest record published (it is read again).
    pub fn seek_latest(&mut self) {
        let w = self.map.words();
        let latest = w[W_LATEST].load(Acquire);
        self.cursor = if latest == NONE { w[W_TAIL].load(Acquire) } else { latest };
        self.expect = 0;
    }

    /// To the oldest record still whole (less a 64th of the ring, so the writer is not about to run it over).
    pub fn seek_oldest(&mut self) {
        let w = self.map.words();
        let tail = w[W_TAIL].load(Acquire);
        let intent = w[W_INTENT].load(Acquire);
        let margin = self.cap / N_MARKS as u64;
        let mut best = NONE;
        for m in 0..N_MARKS {
            let p = w[W_MARKS + m].load(Acquire);
            if p != NONE && p < tail && intent.wrapping_sub(p) + margin <= self.cap && p < best {
                best = p;
            }
        }
        if best == NONE {
            self.seek_latest();
        } else {
            // the record's number is known from its head (the mark keeps a 64th of the ring clear of the writer)
            let seq = w[HDR_WORDS + (best & self.mask) as usize / 8 + 1].load(Relaxed);
            self.cursor = best;
            self.expect = seq;
        }
    }

    /// The marks a reader may still start from: (position, sequence number, stamp) of the record each points at,
    /// oldest first. A mark the writer is about to run over (within a 64th of the ring) is left out, as in
    /// [`Reader::seek_oldest`].
    fn marked(&self) -> Vec<(u64, u64, u64)> {
        let w = self.map.words();
        let tail = w[W_TAIL].load(Acquire);
        let intent = w[W_INTENT].load(Acquire);
        let margin = self.cap / N_MARKS as u64;
        let mut v = Vec::with_capacity(N_MARKS);
        for m in 0..N_MARKS {
            let p = w[W_MARKS + m].load(Acquire);
            if p == NONE || p >= tail || intent.wrapping_sub(p) + margin > self.cap {
                continue;
            }
            let base = HDR_WORDS + (p & self.mask) as usize / 8;
            let (_, kind, _) = head(w[base].load(Relaxed));
            let (seq, ts) = (w[base + 1].load(Relaxed), w[base + 2].load(Relaxed));
            if kind != PAD && whole(w, self.cap, p) {
                v.push((p, seq, ts));
            }
        }
        v.sort_unstable_by_key(|x| x.1);
        v
    }

    /// The oldest record a reader can still start from: (sequence number, stamp).
    pub fn oldest(&self) -> Option<(u64, u64)> {
        self.marked().first().map(|m| (m.1, m.2))
    }

    /// The newest record published: (sequence number, stamp).
    pub fn newest(&self) -> Option<(u64, u64)> {
        let w = self.map.words();
        let p = w[W_LATEST].load(Acquire);
        if p == NONE {
            return None;
        }
        let base = HDR_WORDS + (p & self.mask) as usize / 8;
        let (seq, ts) = (w[base + 1].load(Relaxed), w[base + 2].load(Relaxed));
        whole(w, self.cap, p).then_some((seq, ts))
    }

    /// To the record numbered `seq`: the next one read. Where it cannot be (written over, or not written yet) the
    /// reader stays where it was and says why. The walk starts from the nearest mark below it (marks are a 64th of
    /// the ring apart) and reads only records' heads.
    pub fn seek_seq(&mut self, seq: u64) -> Seek {
        for _ in 0..4 {
            let newest = self.newest().map_or(0, |x| x.0);
            if seq > newest + 1 {
                return Seek::Ahead { newest };
            }
            if seq == newest + 1 {
                let (cursor, expect) = (self.cursor, self.expect);
                self.seek_tail();
                if self.expect == seq {
                    return Seek::At;
                }
                (self.cursor, self.expect) = (cursor, expect);
                continue;
            }
            let marks = self.marked();
            let Some(&(p, _, _)) = marks.iter().rev().find(|m| m.1 <= seq) else {
                return Seek::Gone { oldest: marks.first().map_or(newest, |m| m.1) };
            };
            match walk(self.map.words(), self.cap, p, |s, _| s >= seq) {
                Some((at, s)) if s == seq => {
                    (self.cursor, self.expect) = (at, s);
                    return Seek::At;
                }
                Some((_, s)) => return Seek::Gone { oldest: s },
                None => continue, // written over while it walked: again
            }
        }
        Seek::Gone { oldest: self.oldest().map_or(0, |x| x.0) }
    }

    /// To the first record stamped at or after `ts_ns` (stamps rise with the sequence), or to the oldest record if
    /// the ring holds none that old. Returns the (sequence number, stamp) of the record read next; `None`: nothing
    /// is held from then on (the reader is at the tail).
    pub fn seek_time(&mut self, ts_ns: u64) -> Option<(u64, u64)> {
        for _ in 0..4 {
            let marks = self.marked();
            let Some(&(start, _, _)) = marks.iter().rev().find(|m| m.2 <= ts_ns).or(marks.first()) else {
                self.seek_tail();
                return None;
            };
            match walk(self.map.words(), self.cap, start, |_, t| t >= ts_ns) {
                Some((at, s)) => {
                    let ts = self.map.words()[HDR_WORDS + (at & self.mask) as usize / 8 + 2].load(Relaxed);
                    (self.cursor, self.expect) = (at, s);
                    return Some((s, ts));
                }
                None if self.newest().is_none_or(|n| n.1 < ts_ns) => {
                    self.seek_tail();
                    return None;
                }
                None => continue,
            }
        }
        self.seek_tail();
        None
    }

    /// Records this reader was told it lost, in all.
    pub fn lost(&self) -> u64 {
        self.lost
    }

    /// Bytes published that this reader has not read yet.
    /// The sequence number the next record should carry, when it is known (after `seek_tail`, or once a record has
    /// been read).
    pub fn next_seq(&self) -> Option<u64> {
        (self.expect != 0).then_some(self.expect)
    }

    pub fn backlog(&self) -> u64 {
        self.map.words()[W_TAIL].load(Acquire).saturating_sub(self.cursor)
    }

    /// How many writers the ring has had: it changes when a listener is replaced.
    pub fn epoch(&self) -> u64 {
        self.map.words()[W_EPOCH].load(Acquire)
    }

    /// When the ring was made (ns): what tells a ring from another one made later at the same path. A writer that
    /// takes a ring over keeps it, and the ring's sequence.
    pub fn created(&self) -> u64 {
        self.map.words()[W_CREATED].load(Relaxed)
    }

    /// Last relay heartbeat (local receive time, transit time in ns, missing records since startup).
    pub fn relay_beat(&self) -> Option<(u64, u64, u64)> {
        let w = self.map.words();
        let received = w[W_BEAT].load(Acquire);
        (received != 0).then(|| (received, w[W_DELAY].load(Relaxed), w[W_MISSED].load(Relaxed)))
    }

    /// The writer's process id, as it wrote it.
    pub fn writer_pid(&self) -> u64 {
        self.map.words()[W_PID].load(Relaxed)
    }

    /// The ring's capacity in bytes.
    pub fn capacity(&self) -> u64 {
        self.cap
    }

    fn resync(&mut self) {
        let w = self.map.words();
        let latest = w[W_LATEST].load(Acquire);
        self.cursor = if latest == NONE { w[W_TAIL].load(Acquire) } else { latest };
    }

    /// The next record, if there is one. Never waits.
    pub fn poll(&mut self) -> Poll<'_> {
        let mut resyncs = 0u32;
        loop {
            let w = self.map.words();
            // (evm-shard's change to cochain's file, as cochain took it: a record that cannot be read where the reader
            // resyncs to -- its length past the tail -- is not tried for ever. The reader goes to the tail; what it
            // expected next is kept, so the next record read says the true gap. Lost(1) only where nothing was
            // expected yet)
            if resyncs > 64 {
                self.cursor = w[W_TAIL].load(Acquire);
                if self.expect != 0 {
                    return Poll::Empty;
                }
                self.lost += 1;
                return Poll::Lost(1);
            }
            resyncs += 1;
            let tail = w[W_TAIL].load(Acquire);
            if self.cursor >= tail {
                self.cursor = tail;
                return Poll::Empty;
            }
            if !whole(w, self.cap, self.cursor) {
                self.resync();
                continue;
            }
            let idx = (self.cursor & self.mask) as usize;
            let room = self.cap as usize - idx;
            let base = HDR_WORDS + idx / 8;
            let (len, kind, src) = head(w[base].load(Relaxed));
            if kind == PAD {
                if !whole(w, self.cap, self.cursor) {
                    self.resync();
                    continue;
                }
                self.cursor += room as u64;
                continue;
            }
            let rec = rec_bytes(len);
            if rec > room || self.cursor + rec as u64 > tail {
                // not a record: these bytes were written over while we looked
                self.resync();
                continue;
            }
            let seq = w[base + 1].load(Relaxed);
            let ts_ns = w[base + 2].load(Relaxed);
            let nw = (len + 7) / 8;
            self.buf.clear();
            self.buf.extend(w[base + 3..base + 3 + nw].iter().map(|x| x.load(Relaxed).to_le()));
            if !whole(w, self.cap, self.cursor) {
                self.resync();
                continue;
            }
            if self.expect != 0 && seq != self.expect {
                // the record is whole, but not the one that should come next: the ones between were written over.
                // Said first; this record is read again by the next call
                let n = seq.wrapping_sub(self.expect);
                self.expect = seq;
                self.lost += n;
                return Poll::Lost(n);
            }
            self.expect = seq + 1;
            self.cursor += rec as u64;
            // SAFETY: `buf` holds `nw` words = at least `len` bytes, laid out as the payload's bytes (`to_le`), and
            // the slice lives no longer than the borrow of `self`
            let data = unsafe { std::slice::from_raw_parts(self.buf.as_ptr() as *const u8, len) };
            return Poll::Rec(Rec { kind, src, seq, ts_ns, data });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[test]
    fn a_writer_that_takes_a_ring_over_leaves_its_oldest_records_findable() {
        // a ring whose 64th is larger than what is written: every record is in the first slice
        let p = path("reopen");
        let mut w = Writer::create(&p, 1 << 20).unwrap();
        for seq in 1..=10u64 {
            w.publish(1, 0, seq * 1000, &[&payload(seq)]).unwrap();
        }
        drop(w);
        // taken over, and written on in the same slice
        let mut w = Writer::create(&p, 1 << 20).unwrap();
        for seq in 11..=15u64 {
            w.publish(1, 0, seq * 1000, &[&payload(seq)]).unwrap();
        }
        let mut r = Reader::open(&p).unwrap();
        r.seek_oldest();
        let (seqs, lost) = drain(&mut r);
        assert_eq!((seqs.first().copied(), seqs.len(), lost), (Some(1), 15, 0), "the oldest record is still the first");
        let _ = std::fs::remove_file(&p);
    }

    fn path(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("cochain-ring-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// A payload that its sequence number alone determines: any torn or misplaced record shows.
    fn payload(seq: u64) -> Vec<u8> {
        let len = (seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize % 200;
        (0..len).map(|i| (seq as usize * 31 + i * 7) as u8).collect()
    }

    fn drain(r: &mut Reader) -> (Vec<u64>, u64) {
        let (mut seqs, mut lost) = (Vec::new(), 0);
        loop {
            match r.poll() {
                Poll::Empty => return (seqs, lost),
                Poll::Lost(n) => lost += n,
                Poll::Rec(rec) => {
                    assert_eq!(rec.data, &payload(rec.seq)[..], "record {}", rec.seq);
                    assert_eq!(rec.ts_ns, rec.seq * 1000);
                    seqs.push(rec.seq);
                }
            }
        }
    }

    fn publish(w: &mut Writer, n: u64) {
        for _ in 0..n {
            let seq = w.seq() + 1;
            let p = payload(seq);
            // in two parts cut at an odd place: the parts' bytes must join inside a word
            let cut = p.len() / 3;
            assert_eq!(w.publish(7, 3, seq * 1000, &[&p[..cut], &p[cut..]]), Some(seq));
        }
    }

    #[test]
    fn what_is_published_is_read_in_order() {
        let p = path("order");
        let mut w = Writer::create(&p, 1 << 16).unwrap();
        let mut r = Reader::open(&p).unwrap();
        assert!(matches!(r.poll(), Poll::Empty));
        publish(&mut w, 100);
        let (seqs, lost) = drain(&mut r);
        assert_eq!(seqs, (1..=100).collect::<Vec<_>>());
        assert_eq!(lost, 0);
        // header fields
        w.publish(9, 0xbeef, 42, &[b"abc"]).unwrap();
        match r.poll() {
            Poll::Rec(rec) => assert_eq!((rec.kind, rec.src, rec.seq, rec.ts_ns, rec.data), (9, 0xbeef, 101, 42, &b"abc"[..])),
            x => panic!("{x:?}"),
        }
        // an empty payload is a record too
        w.publish(9, 0, 43, &[]).unwrap();
        match r.poll() {
            Poll::Rec(rec) => assert_eq!((rec.seq, rec.data.len()), (102, 0)),
            x => panic!("{x:?}"),
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_reader_that_keeps_up_loses_nothing_over_many_laps() {
        let p = path("laps");
        let mut w = Writer::create(&p, 4096).unwrap();
        let mut r = Reader::open(&p).unwrap();
        let mut all = Vec::new();
        for _ in 0..500 {
            publish(&mut w, 5); // (five records are well under a lap)
            let (seqs, lost) = drain(&mut r);
            assert_eq!(lost, 0);
            all.extend(seqs);
        }
        assert_eq!(all, (1..=2500).collect::<Vec<_>>());
        assert!(w.tail() > 50 * 4096, "the ring went round many times");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_lapped_reader_is_told_how_much_it_lost_and_reads_on() {
        let p = path("lapped");
        let mut w = Writer::create(&p, 4096).unwrap();
        let mut r = Reader::open(&p).unwrap();
        publish(&mut w, 3);
        let (seqs, _) = drain(&mut r);
        assert_eq!(seqs, [1, 2, 3]);
        publish(&mut w, 1000); // many laps while the reader sleeps
        let (seqs, lost) = drain(&mut r);
        assert_eq!(seqs, [1003], "it goes on from the newest");
        assert_eq!(lost, 999);
        assert_eq!(r.lost(), 999);
        publish(&mut w, 2);
        assert_eq!(drain(&mut r), (vec![1004, 1005], 0));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn the_oldest_record_still_whole_can_be_found() {
        let p = path("oldest");
        let mut w = Writer::create(&p, 1 << 14).unwrap();
        publish(&mut w, 2000);
        let mut r = Reader::open(&p).unwrap();
        assert_eq!(drain(&mut r), (vec![], 0), "a new reader starts at the tail");
        r.seek_oldest();
        let (seqs, lost) = drain(&mut r);
        assert_eq!(lost, 0);
        assert_eq!(*seqs.last().unwrap(), 2000);
        assert!(seqs.windows(2).all(|x| x[1] == x[0] + 1));
        // most of a lap is still there: a record is ~124 bytes on average, the ring 16 KiB
        assert!(seqs.len() > 80, "{} records found", seqs.len());
        r.seek_latest();
        assert_eq!(drain(&mut r), (vec![2000], 0));
        // an empty ring: nothing to find, and nothing breaks
        let q = path("oldest-empty");
        let _w2 = Writer::create(&q, 4096).unwrap();
        let mut r2 = Reader::open(&q).unwrap();
        r2.seek_oldest();
        assert!(matches!(r2.poll(), Poll::Empty));
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&q).unwrap();
    }

    #[test]
    fn a_reader_finds_a_record_by_its_number_or_its_time() {
        let p = path("seek");
        let mut w = Writer::create(&p, 1 << 14).unwrap();
        let mut r = Reader::open(&p).unwrap();
        assert_eq!(r.seek_seq(1), Seek::At, "an empty ring: the first record is the next one");
        assert_eq!(r.seek_seq(2), Seek::Ahead { newest: 0 });
        publish(&mut w, 3000);
        let (oldest, oldest_ts) = r.oldest().unwrap();
        assert_eq!(r.newest(), Some((3000, 3_000_000)));
        assert_eq!(oldest_ts, oldest * 1000);
        assert!(oldest > 2800 && oldest < 2950, "oldest {oldest}");
        for want in [oldest, oldest + 1, 2999, 3000] {
            assert_eq!(r.seek_seq(want), Seek::At, "{want}");
            let (seqs, lost) = drain(&mut r);
            assert_eq!(lost, 0);
            assert_eq!(seqs, (want..=3000).collect::<Vec<_>>(), "from {want}");
        }
        // the next one, not yet written: at the tail
        assert_eq!(r.seek_seq(3001), Seek::At);
        publish(&mut w, 1);
        assert_eq!(drain(&mut r), (vec![3001], 0));
        // written over, or not yet written: the reader does not move
        assert_eq!(r.seek_seq(5), Seek::Gone { oldest: r.oldest().unwrap().0 });
        assert_eq!(r.seek_seq(4000), Seek::Ahead { newest: 3001 });
        publish(&mut w, 1);
        assert_eq!(drain(&mut r), (vec![3002], 0), "still where it was");
        // by time: the first record stamped at or after it
        assert_eq!(r.seek_time(2_950_500), Some((2951, 2_951_000)));
        assert_eq!(drain(&mut r).0.first(), Some(&2951));
        assert_eq!(r.seek_time(1), r.oldest(), "older than the ring: from its oldest");
        assert_eq!(r.seek_time(9_000_000), None, "newer than anything: the tail");
        publish(&mut w, 1);
        assert_eq!(drain(&mut r), (vec![3003], 0));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_reader_seeking_while_the_writer_runs_reads_whole_records_from_where_it_asked() {
        let p = path("seek-race");
        let mut w = Writer::create(&p, 1 << 13).unwrap();
        publish(&mut w, 500);
        let done = Arc::new(AtomicBool::new(false));
        let d2 = done.clone();
        let p2 = p.clone();
        let h = std::thread::spawn(move || {
            let mut r = Reader::open(&p2).unwrap();
            let (mut at, mut seen) = (0u64, 0u64);
            while !d2.load(Acquire) {
                let Some((old, _)) = r.oldest() else { continue };
                let want = old + 3;
                if r.seek_seq(want) != Seek::At {
                    continue;
                }
                at += 1;
                match r.poll() {
                    Poll::Rec(rec) => {
                        assert_eq!(rec.seq, want);
                        assert_eq!(rec.data, &payload(rec.seq)[..]);
                        seen += 1;
                    }
                    Poll::Lost(_) | Poll::Empty => {} // written over between the seek and the read: told, not torn
                }
            }
            (at, seen)
        });
        publish(&mut w, 200_000);
        done.store(true, Release);
        let (at, seen) = h.join().unwrap();
        assert!(at > 0 && seen > 0, "{at} seeks, {seen} read");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_second_writer_is_refused_and_a_new_writer_goes_on_where_the_last_stopped() {
        let p = path("takeover");
        let mut w = Writer::create(&p, 1 << 16).unwrap();
        let mut r = Reader::open(&p).unwrap();
        assert_eq!(r.epoch(), 1);
        publish(&mut w, 40);
        assert_eq!(Writer::create(&p, 1 << 16).err().unwrap().kind(), io::ErrorKind::WouldBlock);
        drop(w);
        assert!(Writer::create(&p, 1 << 15).is_err(), "another capacity is another ring");
        let mut w = Writer::create(&p, 1 << 16).unwrap();
        assert_eq!(w.seq(), 40, "the sequence goes on");
        assert_eq!(r.epoch(), 2, "and the reader can tell the writer changed");
        publish(&mut w, 2);
        // the reader that was there all along reads the old writer's records and the new one's, nothing lost
        let (seqs, lost) = drain(&mut r);
        assert_eq!(seqs, (1..=42).collect::<Vec<_>>());
        assert_eq!(lost, 0);
        // a reader that comes now starts at the tail and knows the next number
        let mut late = Reader::open(&p).unwrap();
        publish(&mut w, 1);
        assert_eq!(drain(&mut late), (vec![43], 0));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn too_large_a_record_is_refused_and_what_is_not_a_ring_is_not_opened() {
        let p = path("large");
        let mut w = Writer::create(&p, 4096).unwrap();
        assert_eq!(w.max_payload(), 1024 - REC_HDR);
        assert!(w.publish(1, 0, 0, &[&[0u8; 1001]]).is_none());
        assert!(w.publish(PAD, 0, 0, &[b"x"]).is_none());
        assert_eq!(w.publish(1, 0, 0, &[&[5u8; 1000]]), Some(1));
        assert!(Writer::create(&path("odd"), 5000).is_err());
        let junk = path("junk");
        std::fs::write(&junk, vec![1u8; 8192]).unwrap();
        assert!(Reader::open(&junk).is_err());
        assert!(Writer::create(&junk, 4096).is_err());
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&junk).unwrap();
    }

    #[test]
    fn a_reader_racing_the_writer_never_sees_a_torn_record() {
        const N: u64 = 400_000;
        let p = path("race");
        let mut w = Writer::create(&p, 1 << 13).unwrap(); // 8 KiB: the reader is lapped all the time
        let done = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..2)
            .map(|k| {
                let mut r = Reader::open(&p).unwrap();
                let done = done.clone();
                std::thread::spawn(move || {
                    let (mut got, mut lost, mut last) = (0u64, 0u64, 0u64);
                    loop {
                        let finished = done.load(Acquire);
                        match r.poll() {
                            Poll::Empty => {
                                if finished {
                                    break;
                                }
                                if k == 1 {
                                    std::thread::yield_now(); // (one reader spins, one gives way: two paces)
                                }
                            }
                            Poll::Lost(n) => lost += n,
                            Poll::Rec(rec) => {
                                assert_eq!(rec.data, &payload(rec.seq)[..], "record {} is torn", rec.seq);
                                assert_eq!(rec.ts_ns, rec.seq * 1000);
                                assert!(rec.seq > last, "{} after {last}", rec.seq);
                                last = rec.seq;
                                got += 1;
                            }
                        }
                    }
                    (got, lost, last)
                })
            })
            .collect();
        publish(&mut w, N);
        done.store(true, Release);
        for h in readers {
            let (got, lost, last) = h.join().unwrap();
            assert_eq!(last, N, "the newest record is always reached");
            assert_eq!(got + lost, N, "every record is read or counted lost ({got} read, {lost} lost)");
            assert!(got > 0);
        }
        std::fs::remove_file(&p).unwrap();
    }
}
