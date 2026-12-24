//! Writes to the documents, in order, and quitting without losing them.
//!
//! Every write the user makes goes through a lane (a node, a card, a
//! region, the view): it starts only when the earlier writes on its lanes
//! have finished, so a resize can't be overtaken by the move before it,
//! nor a card's delete by its last edit. The writes in flight are counted:
//! ⌘Q and the window's close button wait for them (and for the queued
//! layout), saying so, and a second ⌘Q quits at once. gpui gives the quit
//! itself only 200 ms, which a write to another machine can outlast.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gpui::Context;

use super::CanvasView;
use crate::remote;

/// Lanes, and the writes in flight.
#[derive(Default)]
pub struct Writes {
    busy: Arc<AtomicUsize>,
    /// Each lane's last write: closed when it is done.
    tails: HashMap<String, async_channel::Receiver<()>>,
}

impl Writes {
    pub fn in_flight(&self) -> usize {
        self.busy.load(Ordering::SeqCst)
    }

    /// The lanes with a write in flight.
    pub fn lanes(&self) -> Vec<String> {
        self.tails.iter().filter(|(_, r)| !r.is_closed()).map(|(l, _)| l.clone()).collect()
    }

    /// `fut`, once the earlier writes on `lanes` are done; counted until it is.
    pub fn ordered<F>(&mut self, lanes: &[String], fut: F) -> impl Future<Output = F::Output> + Send + 'static
    where
        F: Future + Send + 'static,
        F::Output: Send,
    {
        self.tails.retain(|_, r| !r.is_closed());
        let prior: Vec<async_channel::Receiver<()>> = lanes.iter().filter_map(|l| self.tails.get(l).cloned()).collect();
        let (done, rx) = async_channel::bounded::<()>(1);
        for l in lanes {
            self.tails.insert(l.clone(), rx.clone());
        }
        let busy = Busy::new(self.busy.clone());
        async move {
            for p in prior {
                // Closed when that write is done (or dropped).
                let _ = p.recv().await;
            }
            let r = fut.await;
            drop(done);
            drop(busy);
            r
        }
    }
}

struct Busy(Arc<AtomicUsize>);

impl Busy {
    fn new(n: Arc<AtomicUsize>) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Busy(n)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn node_lane(r: &battleground_state::NodeRef) -> String {
    format!("n:{}", r.key())
}

pub fn card_lane(c: &battleground_state::CardRef) -> String {
    format!("c:{}:{}", c.machine, c.n)
}

pub fn region_lane(r: &battleground_state::RegionKey) -> String {
    format!("r:{}:{}", r.machine, r.id)
}

pub fn terminal_lane(a: &battleground_hcclient::Addr) -> String {
    format!("t:{a}")
}

pub const VIEW_LANE: &str = "view";
/// After the last write, how long the quit waits for its news.
const QUIT_SETTLE: Duration = Duration::from_millis(60);
/// Layout flushes, and the moves that must not overlap one (a move copies
/// the node's entry; a flush in flight would write the old one).
pub const FLUSH_LANE: &str = "layout-flush";
/// Queued layout is written once this quiet (the state's own timer is off,
/// so every layout write is one of ours, counted).
pub const LAYOUT_QUIET: Duration = Duration::from_millis(300);
/// For `State::watch`: never flush by itself.
pub const NEVER: Duration = Duration::from_secs(365 * 24 * 3600);

impl CanvasView {
    /// A write on its own thread (no context needed), in order on `lanes`.
    /// It reports refusals itself, on `write_errors`.
    pub(super) fn write_thread(&mut self, name: &str, lanes: &[String], fut: impl Future<Output = ()> + Send + 'static) {
        let fut = self.writes.ordered(lanes, fut);
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || futures_lite::future::block_on(fut));
        if let Err(e) = spawned {
            self.status = format!("Not saved: {e}");
        }
    }

    /// Write the queued layout once quiet, after the writes on `lanes`
    /// (the ones that queued it). Counted from now, so quitting waits.
    pub(super) fn flush_layout_soon(&mut self, mut lanes: Vec<String>) {
        let Some(s) = self.state.clone() else { return };
        lanes.push(FLUSH_LANE.to_string());
        // Errors come as `Change::WriteFailed`.
        let fut = self.writes.ordered(&lanes, async move {
            let _ = s.flush().await;
        });
        let spawned = std::thread::Builder::new().name("bg-layout-flush".into()).spawn(move || {
            std::thread::sleep(LAYOUT_QUIET);
            futures_lite::future::block_on(fut)
        });
        if let Err(e) = spawned {
            self.status = format!("Layout not saved: {e}");
        }
    }

    /// Like [`Self::run`], for a write: in order on `lanes`, and quitting waits for it.
    pub(super) fn run_write<R: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        lanes: &[String],
        fut: impl Future<Output = R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let fut = self.writes.ordered(lanes, fut);
        self.run(cx, fut, done);
    }

    /// ⌘Q, or the window's close button. True: nothing is left to save,
    /// quit now. Else the app quits once its writes are done (a second ⌘Q
    /// quits at once).
    pub fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.quitting.is_some() {
            return true;
        }
        let Some(s) = self.state.clone() else { return true };
        self.quitting = Some(Instant::now());
        // The queued layout and the camera, as writes like the others.
        let cam = (self.camera != self.view_saved.0 && self.maximized.is_none()).then_some(self.camera);
        if cam.is_some() {
            self.view_saved = (self.camera, Instant::now());
        }
        let tx = self.write_errors.clone();
        // After every write in flight now.
        let mut lanes = self.writes.lanes();
        lanes.extend([VIEW_LANE.to_string(), FLUSH_LANE.to_string()]);
        self.write_thread("bg-quit-flush", &lanes, async move {
            if let Err(e) = s.flush().await {
                let _ = tx.send((None, format!("Layout not saved: {}", remote::clean(&e.to_string())))).await;
            }
            if let Some(cam) = cam {
                let _ = s.set_view("camera", super::hosts::camera_json(cam)).await;
            }
        });
        self.wait_to_quit(cx);
        false
    }

    fn wait_to_quit(&mut self, cx: &mut Context<Self>) {
        let Some(since) = self.quitting else { return };
        let left = self.writes.in_flight();
        // Done: once more after a moment, so a refusal sent as the last
        // write ended is shown (and stops the quit) first.
        let settled = self.quit_settle.is_some_and(|t| t.elapsed() >= QUIT_SETTLE);
        if left == 0 && self.write_errors.is_empty() && settled {
            #[cfg(feature = "screenshot")]
            eprintln!("quit: saved, quitting after {} ms", since.elapsed().as_millis());
            cx.quit();
            return;
        }
        if left == 0 {
            self.quit_settle.get_or_insert_with(Instant::now);
        } else {
            self.quit_settle = None;
        }
        if since.elapsed() > Duration::from_millis(300) {
            let line = format!("Saving your last change{} before quitting… (⌘Q again quits now and loses {})", if left == 1 { "" } else { "s" }, if left == 1 { "it" } else { "them" });
            #[cfg(feature = "screenshot")]
            if self.status != line {
                eprintln!("quit: {line}");
            }
            self.status = line;
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(20)).await;
            let _ = this.update(cx, |v, cx| v.wait_to_quit(cx));
        })
        .detach();
    }

    /// A write failed while quitting: stay open, so the user sees it.
    pub(super) fn stop_quitting(&mut self) {
        self.quit_settle = None;
        if self.quitting.take().is_some() {
            self.status.push_str(" · Not quitting, so you can see this (⌘Q again quits)");
            #[cfg(feature = "screenshot")]
            eprintln!("quit stopped: {}", self.status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A later write on a lane waits for the earlier one, whichever is
    /// faster; other lanes don't wait; the count covers both.
    #[test]
    fn lanes_keep_order() {
        let mut w = Writes::default();
        let log = Arc::new(Mutex::new(Vec::new()));
        let (gate_tx, gate_rx) = async_channel::bounded::<()>(1);
        let l1 = log.clone();
        let first = w.ordered(&["n:a".into()], async move {
            let _ = gate_rx.recv().await;
            l1.lock().unwrap().push("move");
        });
        let l2 = log.clone();
        let second = w.ordered(&["n:a".into(), "r:x".into()], async move { l2.lock().unwrap().push("resize") });
        let l3 = log.clone();
        let other = w.ordered(&["n:b".into()], async move { l3.lock().unwrap().push("other") });
        assert_eq!(w.in_flight(), 3);
        let t2 = std::thread::spawn(move || futures_lite::future::block_on(second));
        let t3 = std::thread::spawn(move || futures_lite::future::block_on(other));
        t3.join().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*log.lock().unwrap(), vec!["other"], "the resize waited for the move");
        let t1 = std::thread::spawn(move || futures_lite::future::block_on(first));
        gate_tx.send_blocking(()).unwrap();
        t1.join().unwrap();
        t2.join().unwrap();
        assert_eq!(*log.lock().unwrap(), vec!["other", "move", "resize"]);
        assert_eq!(w.in_flight(), 0);
        // A dropped write frees its lane too.
        let dropped = w.ordered(&["n:a".into()], async {});
        drop(dropped);
        let after = w.ordered(&["n:a".into()], async { 7 });
        assert_eq!(futures_lite::future::block_on(after), 7);
        assert_eq!(w.in_flight(), 0);
    }
}
