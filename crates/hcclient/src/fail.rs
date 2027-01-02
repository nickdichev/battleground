//! Failure points (plan item 5.10): a test arms a [`Fault`] on one of a
//! client's calls, by method and [`Point`], and the call meets it there as it
//! would meet the real thing: the `hc connect` child dies or stops, the pipe
//! to it closes, a request or a reply goes missing, a write carries a stale
//! version. What follows (the error the caller gets, the reconnect, the
//! retry) is the client's own code, unchanged.
//!
//! Compiled only with the `failpoints` feature, which no shipped build turns
//! on (`crates/state`'s dev-dependencies do, for `tests/faults.rs`). Without
//! it this module and every line that consults it are gone, so the shipped
//! call path is the same code it was before. Faults are armed per client
//! ([`crate::Client::arm`]), so tests running side by side can't meet each
//! other's.

use std::time::Duration;

use async_channel::{Receiver, Sender};
use futures_lite::future;

/// Where a call meets its fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// The request is about to be queued for the `hc connect` child: none of
    /// it has reached herdr-core.
    Send,
    /// Its reply has come back from herdr-core: the call was done.
    Reply,
}

/// What goes wrong there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// [`Point::Send`]: the pipe to the child is closed first, so the
    /// request can't be queued. The caller gets
    /// [`crate::Error::NotConnected`] (nothing was sent); the connection is
    /// closed and dialled again.
    PipeClosed,
    /// The child dies (SIGKILL to its process group). [`Point::Send`]: right
    /// after the request is queued, so it may or may not have reached the
    /// core. [`Point::Reply`]: after the core did it, with the reply unread.
    /// Either way the caller gets [`crate::Error::ConnectionLost`] (it may
    /// have happened) and the client dials again.
    ChildDies,
    /// [`Point::Send`]: the request is never written. [`Point::Reply`]: the
    /// reply never reaches the caller (the call was done). The connection
    /// stays up: the caller waits until its own timeout.
    Lost,
    /// [`Point::Send`]: the child stops reading (SIGSTOP to its group)
    /// before the request is queued. What is written waits in its pipe, then
    /// fills it; nothing comes back. The client's ping timeout closes the
    /// connection (the stopped child is killed) and dials again.
    Frozen,
    /// [`Point::Send`], `doc.set` only: the write carries a version that
    /// isn't the document's, so herdr-core answers `conflict` and writes
    /// nothing, as when another writer got there first.
    StaleVersion,
}

impl Fault {
    pub(crate) fn fits(self, at: Point) -> bool {
        match at {
            Point::Send => true,
            Point::Reply => matches!(self, Fault::ChildDies | Fault::Lost),
        }
    }
}

/// A reconnect held on its way (tests only: [`crate::Client::hold_next_install`]):
/// the client's supervisor has dialled a new `hc connect` child and had its
/// hello, and waits before making it the live connection (`install` in
/// `conn.rs`) until this is released or dropped. It lets a test put
/// something (a close) in that gap every time, with no sleep standing in for
/// it.
pub struct Held {
    reached: Receiver<()>,
    release: Sender<()>,
}

impl Held {
    /// Whether the supervisor got to the gap within `d`.
    pub fn reached(&self, d: Duration) -> bool {
        future::block_on(future::or(async { self.reached.recv().await.is_ok() }, async {
            async_io::Timer::after(d).await;
            false
        }))
    }

    /// Let the install go on (dropping it does the same).
    pub fn release(self) {
        drop(self.release);
    }
}

/// The supervisor's side of a [`Held`].
pub(crate) struct Hold {
    reached: Sender<()>,
    release: Receiver<()>,
}

impl Hold {
    pub fn new() -> (Hold, Held) {
        let (reached_tx, reached_rx) = async_channel::bounded(1);
        let (release_tx, release_rx) = async_channel::bounded(1);
        (Hold { reached: reached_tx, release: release_rx }, Held { reached: reached_rx, release: release_tx })
    }

    /// Say the gap is reached, then block this thread (the supervisor's)
    /// until the [`Held`] is released or dropped. Called with no lock held.
    pub fn wait(self) {
        let _ = self.reached.try_send(());
        let _ = future::block_on(self.release.recv());
    }
}

/// The faults armed on one client.
#[derive(Default)]
pub(crate) struct Armed {
    /// (method, point, fault, times left).
    list: Vec<(String, Point, Fault, usize)>,
    /// Faults met so far.
    pub fired: usize,
    /// The next reconnect waits before its install.
    pub hold: Option<Hold>,
}

impl Armed {
    pub fn arm(&mut self, method: &str, at: Point, fault: Fault, times: usize) {
        assert!(fault.fits(at), "{fault:?} is not a fault at {at:?}");
        self.list.retain(|(m, p, _, _)| !(m == method && *p == at));
        self.list.push((method.to_string(), at, fault, times));
    }

    pub fn disarm(&mut self) {
        self.list.clear();
        self.hold = None;
    }

    /// The fault armed for `method` at `at`, counted as met.
    pub fn take(&mut self, method: &str, at: Point) -> Option<Fault> {
        let slot = self.list.iter_mut().find(|(m, p, _, n)| m == method && *p == at && *n > 0)?;
        slot.3 -= 1;
        self.fired += 1;
        Some(slot.2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fault_is_met_as_often_as_it_was_armed_and_only_where() {
        let mut a = Armed::default();
        a.arm("doc.set", Point::Send, Fault::Lost, 2);
        assert_eq!(a.take("doc.get", Point::Send), None);
        assert_eq!(a.take("doc.set", Point::Reply), None);
        assert_eq!(a.take("doc.set", Point::Send), Some(Fault::Lost));
        assert_eq!(a.take("doc.set", Point::Send), Some(Fault::Lost));
        assert_eq!(a.take("doc.set", Point::Send), None);
        assert_eq!(a.fired, 2);
        a.arm("doc.set", Point::Send, Fault::ChildDies, 1);
        a.disarm();
        assert_eq!(a.take("doc.set", Point::Send), None);
    }

    #[test]
    fn a_hold_says_it_was_reached_and_waits_until_released() {
        let (hold, held) = Hold::new();
        assert!(!held.reached(Duration::from_millis(10)), "not before the supervisor gets there");
        let waiter = std::thread::spawn(move || hold.wait());
        assert!(held.reached(Duration::from_secs(5)));
        assert!(!waiter.is_finished(), "it waits");
        held.release();
        waiter.join().unwrap();
    }

    #[test]
    #[should_panic(expected = "not a fault at Reply")]
    fn a_fault_that_cant_happen_at_a_point_is_refused() {
        Armed::default().arm("doc.set", Point::Reply, Fault::StaleVersion, 1);
    }
}
