//! So many of something at once and no more, because of the memory each takes while it goes on. Whoever comes then waits until one of
//! them is done.

use std::sync::{Condvar, Mutex};
use std::time::Instant;

pub(crate) struct Few {
    most: usize,
    now: Mutex<usize>,
    done: Condvar,
}

/// One of them, until this is let go.
pub(crate) struct Place<'a>(&'a Few);

impl Few {
    pub fn new(most: usize) -> Few {
        Few { most, now: Mutex::new(0), done: Condvar::new() }
    }

    /// A place among them, waited for until then. None: there was none for as long as that.
    pub fn place(&self, until: Instant) -> Option<Place<'_>> {
        let left = until.saturating_duration_since(Instant::now());
        let (mut now, late) = self.done.wait_timeout_while(self.now.lock().unwrap(), left, |n| *n >= self.most).unwrap();
        if late.timed_out() {
            return None;
        }
        *now += 1;
        Some(Place(self))
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        *self.0.now.lock().unwrap() -= 1;
        self.0.done.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::time::Duration;

    #[test]
    fn so_many_have_a_place_at_once_and_the_others_wait_for_it() {
        let (few, now, most, went) = (Few::new(2), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let until = Instant::now() + Duration::from_secs(20);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    let _place = few.place(until).unwrap();
                    most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                    std::thread::sleep(Duration::from_millis(20));
                    now.fetch_sub(1, SeqCst);
                    went.fetch_add(1, SeqCst);
                });
            }
        });
        assert_eq!((most.into_inner(), went.into_inner()), (2, 8));
        // who has waited for as long as he may goes without; and a place that is free is had without waiting
        let (a, _b) = (few.place(Instant::now()).unwrap(), few.place(Instant::now()).unwrap());
        let t = Instant::now();
        assert!(few.place(t + Duration::from_millis(50)).is_none() && t.elapsed() >= Duration::from_millis(50));
        drop(a);
        assert!(few.place(t).is_some());
    }
}
