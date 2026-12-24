//! Connections to a sequencer that stand ready, their handshakes done, for the transaction that will go over one of them: the
//! name's lookup and two or three ways there and back are behind it then. (Where the way is long that is most of the time it
//! takes. Robinhood Chain's sequencer, asked from afar on 2026-12-24: 375 ms over a new connection, 123 over one that stood
//! ready.)
//!
//! [`crate::web::Kept`] keeps a connection for questions, and asks again where it turns out to be over. With a transaction that
//! needs more thought: whoever is told that it was refused may sign another in its place.
//! * Before a line is used it is looked at, without waiting, whether it is over. Then nothing went over it, and another is taken.
//! * One may end just then, the transaction written and no word back: whether anybody read it cannot be known. The same signed
//!   bytes are the same transaction however often they come, so they go once more, over a new connection -- and it is told that
//!   they went twice ([`Posted::twice`]): what is said against the second is not said of the first.
//! * A line whose way there is dead says nothing at all. What was written has to be acknowledged by the other machine within
//!   [`DEAD`], or the line is over (as above): the transaction does not wait on it for as long as it would for an answer.
//! * An answer that does not come in time is no reason to send again: the sequencer may be at it.
//!
//! How long a server lets a connection stand idle it does not say. (Measured on 2026-12-24: Arbitrum One's and Base's, both
//! behind Cloudflare, end one that never asked anything after 15 s and one that did after 400; World Chain's after 300; OP
//! Mainnet's, Unichain's, Ink's and Robinhood's not within nine minutes.) So each is greeted when it is made -- a `GET`, the least
//! that a web server can be asked; all of these refuse it and keep the line -- and replaced before it is four minutes old, or
//! sooner where one was found to end sooner.
//!
//! That is some 720 handshakes a day with each server, and nobody is to bear them for a node that sends nothing. So lines are made
//! and kept only while somebody sends: from the first question of the kind that a sender asks ([`Warm::sends`]; most come some time
//! before the transaction does), and for ten minutes after the last.

use crate::web::{self, exchange, reach, shown, Answer, Conn, Raw, Url};
use std::collections::VecDeque;
use std::io::{Error, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long lines are kept after somebody sent or asked what a sender asks.
const SENDS: Duration = Duration::from_secs(600);
/// How long a line may stand idle at the most and at the least, whatever was found.
const LONGEST: Duration = Duration::from_secs(240);
const SHORTEST: Duration = Duration::from_secs(5);
/// What is written to a line is acknowledged within so long, or the way there is dead. (Sent anew by TCP three or four times by
/// then.)
const DEAD: Duration = Duration::from_secs(2);
/// How long the making of one may take, and between two looks at them.
const MAKING: Duration = Duration::from_secs(10);
const LOOK: Duration = Duration::from_secs(1);
/// What a server may answer to a greeting. One that ends the line after its answer, or gives none to so many in a row, is not
/// greeted for a while: then lines stand only as long as it lets one that never asked anything.
const GREETED: usize = 64 << 10;
const UNANSWERED: u32 = 3;
const UNGREETED: Duration = Duration::from_secs(3600);

/// What became of a body that was posted.
#[derive(Debug)]
pub(crate) struct Posted {
    pub answer: Result<Answer, String>,
    /// It went over a line that ended without a word, and then once more over a new one, whose answer this is.
    pub twice: bool,
}

struct Line {
    conn: Box<dyn Conn>,
    /// When the last word went over it.
    since: Instant,
}

struct Lines {
    /// How many are to stand ready (0: none is made, and none kept); until when (None: nobody has sent anything yet); and whether
    /// that has just begun.
    most: usize,
    until: Option<Instant>,
    begun: bool,
    /// The one that was made or used last is the last.
    idle: VecDeque<Line>,
    /// How long one may stand.
    lasts: Duration,
    /// How many greetings in a row were not answered; and until when nobody is greeted, if so.
    unanswered: u32,
    mute: Option<Instant>,
    /// The address that took no connection the last time.
    not: Option<SocketAddr>,
    /// How often in a row none could be made; and when that is tried again.
    failed: u32,
    next: Option<Instant>,
    /// Lines made, those that were found to be over, and bodies that went over one.
    made: u64,
    over: u64,
    used: u64,
}

impl Lines {
    /// For how long lines are kept yet, if none is asked for before that.
    fn wanted(&self) -> Duration {
        self.until.filter(|_| self.most > 0).map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()))
    }

    /// One was found to be over after so long: the next do not stand that long.
    fn is_over(&mut self, after: Duration) {
        self.over += 1;
        self.lasts = (after * 3 / 4).clamp(SHORTEST, self.lasts);
    }

    fn back(&mut self, conn: Box<dyn Conn>) {
        self.idle.push_back(Line { conn, since: Instant::now() });
        while self.idle.len() > self.most {
            self.idle.pop_front();
        }
    }
}

/// The lines to one address.
pub(crate) struct Warm {
    pub addr: String,
    url: Result<Url, String>,
    lines: Mutex<Lines>,
    /// Somebody begins to send.
    begins: Condvar,
}

impl Warm {
    pub fn new(addr: &str) -> Warm {
        let lines = Lines { most: 0, until: None, begun: false, idle: VecDeque::new(), lasts: LONGEST, unanswered: 0, mute: None, not: None, failed: 0, next: None, made: 0, over: 0, used: 0 };
        Warm { addr: addr.to_string(), url: web::parse(addr), lines: Mutex::new(lines), begins: Condvar::new() }
    }

    fn lines(&self) -> MutexGuard<'_, Lines> {
        self.lines.lock().unwrap()
    }

    /// Has so many lines stand ready while somebody sends, for as long as the process runs.
    pub fn keep(self: &Arc<Self>, most: usize, stop: &'static AtomicBool) {
        self.lines().most = most;
        if most == 0 {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            while !stop.load(Relaxed) {
                me.turn();
                // (whoever begins to send has a line made for him at once)
                me.begins.wait_timeout_while(me.lines(), LOOK, |g| !g.begun).unwrap().0.begun = false;
            }
        });
    }

    /// Somebody sends, or asks what one asks who is about to: lines are kept from now on, and for [`SENDS`] after the last time that
    /// this was said.
    pub fn sends(&self) {
        let mut g = self.lines();
        let begun = g.wanted().is_zero();
        g.until = Some(Instant::now() + SENDS);
        if begun {
            g.begun = true;
            self.begins.notify_all();
        }
    }

    /// The lines that are over go, and all of them where nobody sends any more; a new one is made where one is wanting, or where the
    /// youngest has stood for its share of the time, and the oldest goes for it: so they are of different ages, and never all over
    /// at once.
    fn turn(&self) {
        let now = Instant::now();
        let wanting = {
            let mut g = self.lines();
            if g.wanted().is_zero() {
                return g.idle.clear();
            }
            for mut l in std::mem::take(&mut g.idle) {
                if quiet(&mut *l.conn) {
                    g.idle.push_back(l);
                } else {
                    g.is_over(l.since.elapsed());
                }
            }
            let share = g.lasts / g.most.max(1) as u32;
            (g.idle.len() < g.most || g.idle.back().is_some_and(|l| l.since.elapsed() >= share)) && g.next.is_none_or(|t| t <= now)
        };
        let made = wanting.then(|| self.make(now + MAKING));
        let mut g = self.lines();
        match made {
            Some(Ok(conn)) => {
                (g.made, g.failed, g.next) = (g.made + 1, 0, None);
                g.idle.push_back(Line { conn, since: Instant::now() });
            }
            Some(Err(_)) => (g.failed, g.next) = (g.failed + 1, Some(now + LOOK * (2 << g.failed.min(5)))),
            None => {}
        }
        // (the last one stays, however old: it may be all there is)
        while g.idle.len() > g.most || g.idle.len() > 1 && g.idle[0].since.elapsed() > g.lasts {
            // one that stood that long and is not over: the next may stand a little longer
            if g.idle[0].since.elapsed() >= g.lasts * 9 / 10 {
                g.lasts = (g.lasts * 11 / 10).min(LONGEST);
            }
            g.idle.pop_front();
        }
    }

    /// A connection of which its server has heard a word.
    fn make(&self, until: Instant) -> Result<Box<dyn Conn>, String> {
        let url = self.url.as_ref().map_err(String::clone)?;
        let (mut not, greets) = {
            let mut g = self.lines();
            // (how long one lasts that was not greeted says nothing of those that are)
            if g.mute.is_some_and(|t| t <= Instant::now()) {
                (g.mute, g.lasts) = (None, LONGEST);
            }
            (g.not, g.mute.is_none())
        };
        // (one that could not be made says nothing of how a greeting is taken)
        let conn = reach(url, until, &mut not);
        self.lines().not = not;
        let mut conn = conn?.0;
        if greets {
            let hello = format!("GET {} HTTP/1.1\r\nhost: {}\r\nuser-agent: evm-shard\r\naccept: */*\r\n\r\n", url.path, url.authority);
            let said = exchange(&mut *conn, hello.as_bytes(), until, GREETED);
            let mut g = self.lines();
            if !said.as_ref().is_ok_and(|r| r.keep) {
                g.unanswered += 1;
                if said.is_ok() || g.unanswered >= UNANSWERED {
                    (g.unanswered, g.mute) = (0, Some(Instant::now() + UNGREETED));
                }
                return Err(said.err().unwrap_or("it ends the connection after its answer".into()));
            }
            g.unanswered = 0;
        }
        patient(conn.tcp(), DEAD);
        Ok(conn)
    }

    /// The line used or made last, if it is not over.
    fn take(&self) -> Option<Line> {
        let mut g = self.lines();
        while let Some(mut l) = g.idle.pop_back() {
            if quiet(&mut *l.conn) {
                g.used += 1;
                return Some(l);
            }
            g.is_over(l.since.elapsed());
        }
        None
    }

    /// `body` POSTed over a line that stands ready, or over a new one where none does; all of it within `wait`, and `max` bytes
    /// of an answer at the most.
    pub fn post(&self, body: &str, wait: Duration, max: usize) -> Posted {
        self.sends();
        let (until, most) = (Instant::now() + wait, self.lines().most);
        let url = match &self.url {
            Ok(u) => u,
            Err(e) => return Posted { answer: Err(e.clone()), twice: false },
        };
        let request = web::request(url, body, if most == 0 { "connection: close\r\n" } else { "" });
        let mut twice = false;
        let told = |got: Result<Raw, String>| got.and_then(Raw::text).map_err(|e| format!("{}: {e}", shown(&self.addr)));
        if let Some(mut line) = self.take() {
            let mut s = Overheard { s: &mut *line.conn, word: false, over: false };
            let got = exchange(&mut s, request.as_bytes(), until, max);
            twice = got.is_err() && s.over && !s.word;
            if twice {
                self.lines().is_over(line.since.elapsed());
            } else {
                if got.as_ref().is_ok_and(|r| r.keep) {
                    self.lines().back(line.conn);
                }
                return Posted { answer: told(got), twice };
            }
        }
        let got = reach(url, until, &mut None).and_then(|(mut conn, _)| {
            let r = exchange(&mut *conn, request.as_bytes(), until, max)?;
            // (it stands ready from now on, if one is wanting)
            let mut g = self.lines();
            if r.keep && g.idle.len() < g.most {
                patient(conn.tcp(), DEAD);
                g.back(conn);
            }
            Ok(r)
        });
        Posted { answer: told(got), twice }
    }

    /// How they stand, for the status.
    pub fn json(&self) -> String {
        let g = self.lines();
        format!("{{\"url\":{},\"ready\":{},\"made\":{},\"over\":{},\"used\":{},\"lasts_s\":{},\"wanted_s\":{}}}", crate::rpc::text(&shown(&self.addr)), g.idle.len(), g.made, g.over, g.used, g.lasts.as_secs(), g.wanted().as_secs())
    }
}

/// Whether an error says only that the time to wait was over. (That the other machine did not acknowledge what was written is
/// told by the system, and is an end.)
fn waited(e: &Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) && e.raw_os_error().is_none()
}

/// Whether a connection is still one, nothing having been asked: no word came, and no end. Looked at without waiting; what TLS
/// has to say for itself is taken in.
fn quiet(s: &mut dyn Conn) -> bool {
    s.until(Instant::now() + LOOK);
    if s.tcp().set_nonblocking(true).is_err() {
        return false;
    }
    let got = s.read(&mut [0]);
    s.tcp().set_nonblocking(false).is_ok() && got.is_err_and(|e| waited(&e))
}

/// What is written to `tcp` is to be acknowledged within `most`: after that the connection is over. (Else the system goes on
/// for a quarter of an hour. Where it is not told so, the line is waited for like any other.)
fn patient(tcp: &TcpStream, most: Duration) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let ms = most.as_millis() as libc::c_uint;
        // SAFETY: the socket is open while `tcp` is borrowed, and the value is read before the call returns
        unsafe { libc::setsockopt(tcp.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, (&raw const ms).cast(), size_of::<libc::c_uint>() as libc::socklen_t) };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (tcp, most);
}

/// A connection of which is remembered whether a word came over it, and whether it ended.
struct Overheard<'a> {
    s: &'a mut dyn Conn,
    word: bool,
    over: bool,
}

impl Read for Overheard<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let got = self.s.read(b);
        self.word |= got.as_ref().is_ok_and(|n| *n > 0);
        self.over |= !got.as_ref().map_or_else(waited, |n| *n > 0);
        got
    }
}
impl Write for Overheard<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let put = self.s.write(b);
        self.over |= put.as_ref().is_err_and(|e| !waited(e));
        put
    }
    fn flush(&mut self) -> std::io::Result<()> {
        // (TLS keeps a short request until then: that the line has ended shows only here)
        let put = self.s.flush();
        self.over |= put.as_ref().is_err_and(|e| !waited(e));
        put
    }
}
impl Conn for Overheard<'_> {
    fn until(&mut self, t: Instant) {
        self.s.until(t)
    }
    fn bare_close_is_an_end(&self) -> bool {
        self.s.bare_close_is_an_end()
    }
    fn tcp(&self) -> &TcpStream {
        self.s.tcp()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// What a server of the tests does with a request: it answers and keeps the line, or answers and ends it, ends it without a
    /// word, or says nothing for a while.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Does {
        Keeps,
        Ends,
        Drops,
        Holds,
    }
    use Does::*;

    /// A server that does so with one request after the other, of whatever connection; and what it was asked, each with the
    /// number of its connection.
    fn serve(does: &[Does]) -> (String, Arc<Mutex<Vec<(usize, String)>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (addr, asked) = (l.local_addr().unwrap().to_string(), Arc::new(Mutex::new(Vec::new())));
        let (does, all) = (Arc::new(Mutex::new(does.iter().copied().collect::<VecDeque<_>>())), asked.clone());
        std::thread::spawn(move || {
            for (i, s) in l.incoming().flatten().enumerate() {
                let (mut s, does, all) = (s, does.clone(), all.clone());
                std::thread::spawn(move || {
                    let mut b = [0u8; 4096];
                    while let Ok(n) = s.read(&mut b) {
                        if n == 0 {
                            break;
                        }
                        all.lock().unwrap().push((i, String::from_utf8_lossy(&b[..n]).into_owned()));
                        let what = does.lock().unwrap().pop_front().unwrap_or(Keeps);
                        if what == Holds {
                            std::thread::sleep(Duration::from_millis(600));
                        }
                        if what == Drops || s.write_all(format!("HTTP/1.1 200 OK\r\n{}content-length: 2\r\n\r\nok", if what == Ends { "connection: close\r\n" } else { "" }).as_bytes()).is_err() || what == Ends {
                            break;
                        }
                    }
                });
            }
        });
        (addr, asked)
    }

    /// So many to stand ready, somebody sending; and one made.
    fn warm(addr: &str, most: usize) -> Warm {
        let w = Warm::new(addr);
        w.lines().most = most;
        w.sends();
        w.turn();
        w
    }

    /// What was asked: which connection, and whether it was a greeting or the body.
    fn seen(asked: &Mutex<Vec<(usize, String)>>) -> Vec<(usize, &'static str)> {
        asked.lock().unwrap().iter().map(|(i, t)| (*i, if t.starts_with("GET / HTTP/1.1\r\n") { "hello" } else if t.ends_with("\r\n\r\n{}") { "body" } else { "?" })).collect()
    }

    fn count(w: &Warm) -> (usize, u64, u64, u64) {
        let g = w.lines();
        (g.idle.len(), g.made, g.over, g.used)
    }

    const SOON: Duration = Duration::from_millis(300);

    #[test]
    fn a_body_goes_over_a_line_that_stands_ready_and_the_line_is_kept() {
        let (addr, asked) = serve(&[]);
        let w = warm(&addr, 1);
        assert_eq!(count(&w), (1, 1, 0, 0));
        for _ in 0..2 {
            let p = w.post("{}", SOON, 100);
            assert_eq!((p.answer.unwrap().body.as_str(), p.twice), ("ok", false));
        }
        assert_eq!((seen(&asked), count(&w)), (vec![(0, "hello"), (0, "body"), (0, "body")], (1, 1, 0, 2)));
        // two at once: the second over a new one, of which no more is kept than are wanted
        let (a, b) = (w.take().unwrap(), w.post("{}", SOON, 100));
        assert!(b.answer.is_ok() && seen(&asked)[3] == (1, "body"));
        w.lines().back(a.conn);
        assert_eq!(count(&w).0, 1);
        // none is wanted: one connection a body, as anybody's
        let (addr, asked) = serve(&[Ends]);
        let w = Warm::new(&addr);
        assert!(w.post("{}", SOON, 100).answer.is_ok() && asked.lock().unwrap()[0].1.contains("\r\nconnection: close\r\n") && count(&w) == (0, 0, 0, 0));
        assert!(Warm::new("https://").post("{}", SOON, 100).answer.is_err());
    }

    /// Nothing goes over a line that is over already; what went over one that ended without a word goes again, and that is told.
    #[test]
    fn what_a_line_took_and_did_not_answer_goes_once_more_and_is_told_to_have_gone_twice() {
        // it is over before it is used
        let (addr, asked) = serve(&[Keeps]);
        let w = warm(&addr, 1);
        w.lines().idle[0].conn.tcp().shutdown(std::net::Shutdown::Read).unwrap();
        w.lines().idle[0].since -= Duration::from_secs(100);
        let p = w.post("{}", SOON, 100);
        assert_eq!((p.answer.is_ok(), p.twice, seen(&asked), count(&w)), (true, false, vec![(0, "hello"), (1, "body")], (1, 1, 1, 0)));
        assert_eq!(w.lines().lasts.as_secs(), 75, "the next stand for three quarters of that");
        // it takes the body and ends
        let (addr, asked) = serve(&[Keeps, Drops]);
        let w = warm(&addr, 1);
        let p = w.post("{}", SOON, 100);
        assert_eq!((p.answer.is_ok(), p.twice, seen(&asked), count(&w)), (true, true, vec![(0, "hello"), (0, "body"), (1, "body")], (1, 1, 1, 1)));
        let same = { let g = asked.lock().unwrap(); g[1].1 == g[2].1 };
        assert!(same, "the same bytes");
        // the new one ends as well: that is told, and no third is tried
        let (addr, asked) = serve(&[Keeps, Drops, Drops]);
        let p = warm(&addr, 1).post("{}", SOON, 100);
        assert_eq!((p.answer.is_err(), p.twice, seen(&asked).len()), (true, true, 3));
        // no answer in time, or one that is cut: the server may be at it, or was
        let (addr, asked) = serve(&[Keeps, Holds]);
        let p = warm(&addr, 1).post("{}", SOON, 100);
        assert!(p.answer.unwrap_err().ends_with(web::SILENT) && !p.twice && seen(&asked).len() == 2);
    }

    /// A line of which it shows only when all is to go out that it is over: over TLS a short request is taken, and kept until then.
    struct Late(Box<dyn Conn>);
    impl Read for Late {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(b)
        }
    }
    impl Write for Late {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(ErrorKind::ConnectionReset.into())
        }
    }
    impl Conn for Late {
        fn until(&mut self, t: Instant) {
            self.0.until(t)
        }
        fn bare_close_is_an_end(&self) -> bool {
            self.0.bare_close_is_an_end()
        }
        fn tcp(&self) -> &TcpStream {
            self.0.tcp()
        }
    }

    #[test]
    fn a_line_that_is_found_to_be_over_only_as_the_last_byte_goes_out_is_no_answer_either() {
        let (addr, asked) = serve(&[]);
        let w = warm(&addr, 1);
        let line = w.lines().idle.pop_back().unwrap();
        w.lines().back(Box::new(Late(line.conn)));
        let p = w.post("{}", SOON, 100);
        assert_eq!((p.answer.is_ok(), p.twice, seen(&asked), count(&w)), (true, true, vec![(0, "hello"), (1, "body")], (1, 1, 1, 1)));
    }

    #[test]
    fn lines_are_made_anew_before_they_are_over_and_each_at_its_time() {
        let (addr, asked) = serve(&[]);
        let w = warm(&addr, 2);
        assert_eq!(count(&w), (1, 1, 0, 0), "one at a time");
        w.turn();
        w.turn();
        assert_eq!(count(&w), (2, 2, 0, 0));
        // the younger has stood for half the time: a third comes, and the oldest goes, which had stood for all of it
        w.lines().lasts = Duration::from_secs(100);
        w.lines().idle[0].since -= Duration::from_secs(100);
        w.lines().idle[1].since -= Duration::from_secs(50);
        w.turn();
        assert_eq!((count(&w), w.lines().lasts.as_secs()), ((2, 3, 0, 0), 110));
        assert_eq!(seen(&asked), [(0, "hello"), (1, "hello"), (2, "hello")]);
        // a server that ends them: they are counted, and made again
        w.lines().idle.iter().for_each(|l| l.conn.tcp().shutdown(std::net::Shutdown::Both).unwrap());
        w.turn();
        assert_eq!((count(&w), w.lines().lasts), ((1, 4, 2, 0), SHORTEST));
        // nobody there: the tries become rare, and what is left stands however old it is
        drop(w);
        let w = warm("127.0.0.1:1", 1);
        for _ in 0..2 {
            w.turn();
        }
        let (failed, next) = { let g = w.lines(); (g.failed, g.next) };
        assert!(failed == 1 && next.is_some_and(|t| t > Instant::now() + LOOK));
        let (addr, _) = serve(&[]);
        let w = warm(&addr, 1);
        (w.lines().idle[0].since, w.lines().next) = (Instant::now() - 2 * LONGEST, Some(Instant::now() + LONGEST));
        w.turn();
        assert_eq!(count(&w), (1, 1, 0, 0));
    }

    /// Nobody is to bear the handshakes of a node that sends nothing: lines come with the first question of somebody who sends, and
    /// go some time after the last.
    #[test]
    fn lines_stand_ready_only_while_somebody_sends() {
        static STOP: AtomicBool = AtomicBool::new(false);
        let (addr, asked) = serve(&[]);
        let w = Arc::new(Warm::new(&addr));
        w.lines().most = 2;
        w.turn();
        assert!(count(&w) == (0, 0, 0, 0) && w.json().ends_with("\"wanted_s\":0}"));
        // the first is made at once, whenever that was last looked at
        w.keep(2, &STOP);
        std::thread::sleep(Duration::from_millis(100));
        let t = Instant::now();
        w.sends();
        while count(&w).0 == 0 {
            assert!(t.elapsed() < LOOK / 2);
            std::thread::sleep(Duration::from_millis(5));
        }
        STOP.store(true, Relaxed);
        std::thread::sleep(LOOK + Duration::from_millis(200));
        let (_, made, ..) = count(&w);
        // asked again within the ten minutes, they are kept for ten from then on; after that all of them go, and none is made
        w.lines().until = Some(Instant::now() + Duration::from_secs(5));
        w.sends();
        assert!(w.json().contains("\"wanted_s\":599") && count(&w).0 > 0);
        w.lines().until = Some(Instant::now());
        w.turn();
        w.turn();
        assert_eq!((count(&w).0, count(&w).1, seen(&asked).len() as u64), (0, made, made));
        // (who posts sends; and where none is ever to stand ready, none does)
        assert!(w.post("{}", SOON, 100).answer.is_ok() && !w.lines().wanted().is_zero());
        let none = Arc::new(warm(&addr, 0));
        none.keep(0, &STOP);
        assert!(none.post("{}", SOON, 100).answer.is_ok() && count(&none) == (0, 0, 0, 0) && none.lines().wanted().is_zero());
    }

    /// Who ends the line for a greeting is not greeted for an hour; and a word that nobody asked for makes a line useless.
    #[test]
    fn who_does_not_like_to_be_greeted_is_not() {
        let (addr, asked) = serve(&[Ends]);
        let w = warm(&addr, 1);
        assert!(count(&w).0 == 0 && w.lines().mute.is_some_and(|t| t > Instant::now() + UNGREETED - LOOK));
        w.lines().next = None;
        w.turn();
        assert!(w.post("{}", SOON, 100).answer.is_ok());
        assert_eq!(seen(&asked), [(0, "hello"), (1, "body")]);
        // the hour is over: greeted again, and what was found of those that were not is not held against it
        w.lines().idle.clear();
        (w.lines().mute, w.lines().lasts) = (Some(Instant::now()), SHORTEST);
        w.turn();
        let (mute, lasts) = { let g = w.lines(); (g.mute, g.lasts) };
        assert_eq!((seen(&asked)[2], mute, lasts), ((2, "hello"), None, LONGEST));
        // one that says nothing to it, three times in a row; a connection that could not be made is no such time
        let (addr, asked) = serve(&[Drops, Drops, Keeps, Drops, Drops, Drops]);
        let w = warm(&addr, 1);
        let again = |w: &Warm| {
            w.lines().next = None;
            w.turn();
            (count(w).0, w.lines().mute.is_some())
        };
        assert_eq!([again(&w), again(&w)], [(0, false), (1, false)]);
        w.lines().idle.clear();
        assert_eq!([again(&w), again(&w), again(&w), again(&w)], [(0, false), (0, false), (0, true), (1, true)]);
        assert_eq!(seen(&asked).len(), 6);
        let w = warm("127.0.0.1:1", 1);
        assert_eq!([again(&w), again(&w), again(&w)], [(0, false); 3]);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let w = Warm::new(&l.local_addr().unwrap().to_string());
        (w.lines().most, w.lines().mute) = (1, Some(Instant::now() + UNGREETED));
        w.sends();
        w.turn();
        let mut s = l.accept().unwrap().0;
        assert!(quiet(&mut *w.lines().idle[0].conn));
        s.write_all(b"HTTP/1.1 408 Request Timeout\r\n\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(w.take().is_none() && count(&w).2 == 1);
    }

    /// The system is told how long what was written may stand unacknowledged; and what it says then is an end, not a wait.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_dead_way_is_an_end_and_not_a_wait() {
        use std::os::fd::AsRawFd;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        patient(&s, DEAD);
        let (mut ms, mut len): (libc::c_uint, _) = (0, size_of::<libc::c_uint>() as libc::socklen_t);
        // SAFETY: the socket is open, and both pointers are to values that outlive the call
        unsafe { libc::getsockopt(s.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, (&raw mut ms).cast(), &mut len) };
        assert_eq!(ms, 2000);
        assert!(waited(&ErrorKind::TimedOut.into()) && !waited(&Error::from_raw_os_error(libc::ETIMEDOUT)) && !waited(&ErrorKind::ConnectionReset.into()));
    }

    /// What it saves, at real sequencers: a transaction of no bytes, which they refuse ("typed transaction too short"), so that
    /// nothing is sent. By hand:
    /// `EVM_SHARD_SEQUENCERS="https://.. https://.." cargo test --release -p evm-shard -- --ignored --nocapture what_a_line`
    #[test]
    #[ignore = "asks other people's machines"]
    fn what_a_line_that_stands_ready_saves() {
        let body = crate::rpc::call_body("eth_sendRawTransaction", &["\"0x\"".to_string()]);
        for addr in std::env::var("EVM_SHARD_SEQUENCERS").unwrap_or_default().split_whitespace() {
            let took = |w: &Warm| {
                std::thread::sleep(LOOK);
                let (t, p) = (Instant::now(), w.post(&body, MAKING, 1 << 16));
                let ms = t.elapsed().as_secs_f64() * 1e3;
                assert!(!p.twice && matches!(crate::rpc::read_answer(addr, &p.answer.unwrap(), true), Err(crate::rpc::Failure::Rpc(_))));
                ms
            };
            let mid = |mut v: Vec<f64>| {
                v.sort_by(f64::total_cmp);
                (v[0], v[v.len() / 2], v[v.len() - 1])
            };
            let new = mid((0..7).map(|_| took(&Warm::new(addr))).collect());
            let w = warm(addr, 2);
            w.turn();
            let ready = mid((0..7).map(|_| took(&w)).collect());
            println!("{}: over a new connection {:.0} ms ({:.0} to {:.0}), over one that stood ready {:.0} ({:.0} to {:.0}); {}", shown(addr), new.1, new.0, new.2, ready.1, ready.0, ready.2, w.json());
        }
    }
}
