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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::Context;

use super::CanvasView;

/// Lanes, and the writes in flight.
#[derive(Default)]
pub struct Writes {
    busy: Arc<AtomicUsize>,
    /// What each write in flight is, in words (for the note at the next
    /// start, if the app is closed before they land).
    live: Arc<Mutex<HashMap<u64, String>>>,
    next: u64,
    /// Each lane's last write: closed when it is done.
    tails: HashMap<String, async_channel::Receiver<()>>,
}

impl Writes {
    pub fn in_flight(&self) -> usize {
        self.busy.load(Ordering::SeqCst)
    }

    /// What the writes in flight are, each once.
    pub fn describe(&self) -> Vec<String> {
        let mut v: Vec<String> = self.live.lock().map(|m| m.values().cloned().collect()).unwrap_or_default();
        v.sort();
        v.dedup();
        v
    }

    /// Whether a write on `lane` is in flight.
    pub fn busy(&self, lane: &str) -> bool {
        self.tails.get(lane).is_some_and(|r| !r.is_closed())
    }

    /// The lanes with a write in flight.
    pub fn lanes(&self) -> Vec<String> {
        self.tails.iter().filter(|(_, r)| !r.is_closed()).map(|(l, _)| l.clone()).collect()
    }

    /// `fut`, once the earlier writes on `lanes` are done; counted until it is.
    pub fn ordered<F>(&mut self, what: String, lanes: &[String], fut: F) -> impl Future<Output = F::Output> + Send + 'static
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
        self.next += 1;
        let busy = Busy::new(self.busy.clone(), self.live.clone(), self.next, what);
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

struct Busy(Arc<AtomicUsize>, Arc<Mutex<HashMap<u64, String>>>, u64);

impl Busy {
    fn new(n: Arc<AtomicUsize>, live: Arc<Mutex<HashMap<u64, String>>>, id: u64, what: String) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut m) = live.lock() {
            m.insert(id, what);
        }
        Busy(n, live, id)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if let Ok(mut m) = self.1.lock() {
            m.remove(&self.2);
        }
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A write the headless tests' view made and could not send (it has no
/// `State`), kept in `unsent` for them to assert on (`Harness::take_unsent`).
/// Only the writes a ported scene needs are kept so far; another kind
/// goes here when a test needs it (docs/testing.md, "The scenes").
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub enum Unsent {
    /// A new workspace (`new_workspace`): its name and rect (x, y, w, h),
    /// and the nodes it would be made around.
    Workspace { name: String, rect: (f64, f64, f64, f64), members: Vec<battleground_state::NodeRef> },
    /// A project made (`create_project`): its name.
    Project { name: String },
    /// A project or workspace renamed (`rename_region`): `kind` says which.
    Rename { key: battleground_state::RegionKey, kind: &'static str, name: String },
    /// A project or workspace deleted (`delete_side_item`).
    DeleteRegion { key: battleground_state::RegionKey, kind: &'static str },
    /// A node moved onto a project's canvas (`move_node_to_project`; `None`: the Inbox).
    MoveToProject { node: battleground_state::NodeRef, project: Option<battleground_state::RegionKey> },
    /// A node moved into a workspace (`move_node_to_region`).
    MoveToWorkspace { node: battleground_state::NodeRef, target: battleground_state::RegionKey },
    /// A workspace moved to a project (`move_workspace_to_project`).
    MoveWorkspace { key: battleground_state::RegionKey, project: Option<battleground_state::RegionKey> },
    /// A `bg-view` field written (`State::set_view`): the folds, the order,
    /// the project on screen, the split.
    View { key: &'static str, value: serde_json::Value },
    /// Card changes (`change_cards`): each card with its change, `None` for
    /// deleting it.
    Cards(Vec<(battleground_state::CardRef, Option<battleground_state::CardChange>)>),
    /// A new card (`add_card_then`): its colour and text, and the terminal
    /// it is pinned to.
    NewCard { color: String, text: String, pinned_to: Option<battleground_hcclient::Addr>, then: Option<super::cardedit::Editing> },
    /// A terminal's new `bg.name` (`rename_terminal`); empty clears it.
    RenameTerminal { addr: battleground_hcclient::Addr, name: String },
    /// A terminal closed (`close_terminal`).
    Close(battleground_hcclient::Addr),
    /// A terminal started (`create_on`): what it runs and where (the
    /// folder as asked for: `None` is home), the point it was asked for
    /// (`None`: placed like a spawn), the canvas on screen then, and the
    /// focused node then. `Harness::answer_create` is herdr-core's answer.
    Create {
        machine: battleground_hcclient::Machine,
        argv: Vec<String>,
        cwd: Option<String>,
        pos: Option<gpui::Point<f32>>,
        project: Option<battleground_state::RegionKey>,
        from: Option<usize>,
    },
    /// A resume clicked (`resume`): typed (`go`) or dismissed.
    Resume { addr: battleground_hcclient::Addr, go: bool },
    /// A counted `done` the user has now seen (`mark_seen`).
    Seen(battleground_hcclient::Addr),
    /// A source's widget, or a thing placed on its own (`fleet_save`): its
    /// entry, in `target`, at `at` (an agent's middle, else a corner).
    Place { node: battleground_state::NodeRef, target: battleground_state::RegionKey, at: (f64, f64) },
    /// A thing placed on its own dropped back on a widget of its source
    /// (`fleet_save`): its entry in `from` goes.
    Unplace { node: battleground_state::NodeRef, from: battleground_state::RegionKey },
    /// A widget's entry written (`write_entry`): its frame and filter
    /// (`write_widget`), or its pins (`ItemAt`, `ItemsCleared`: `write_pins`,
    /// `reset_widget_layout`); `saved`: it has an entry (a stand-in is placed
    /// first, which is not kept here).
    Layout { node: battleground_state::NodeRef, saved: bool, changes: Vec<battleground_state::LayoutChange> },
    /// A widget added (`add_widget`): its source, the canvas, where, and its filter.
    AddWidget { source: String, project: Option<battleground_state::RegionKey>, at: gpui::Point<f32>, filter: String },
    /// A workspace's rect written (`write_region_rect`): moved or resized with its
    /// members, or (`keep_members`) grown around them by `fit_region`. (x, y, w, h).
    Region { key: battleground_state::RegionKey, keep_members: bool, rect: (f64, f64, f64, f64) },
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
    pub(super) fn write_thread(&mut self, name: &str, what: String, lanes: &[String], fut: impl Future<Output = ()> + Send + 'static) {
        let fut = self.writes.ordered(what, lanes, fut);
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || futures_lite::future::block_on(fut));
        if let Err(e) = spawned {
            self.status = format!("Not saved: {e}");
        }
    }

    /// Write the queued layout once quiet, after the writes on `lanes`
    /// (the ones that queued it). Counted from now, so quitting waits.
    pub(super) fn flush_layout_soon(&mut self, what: String, mut lanes: Vec<String>) {
        let Some(s) = self.state.clone() else { return };
        lanes.push(FLUSH_LANE.to_string());
        // Errors come as `Change::WriteFailed`.
        let fut = self.writes.ordered(what, &lanes, async move {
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
        what: impl Into<String>,
        lanes: &[String],
        fut: impl Future<Output = R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let fut = self.writes.ordered(what.into(), lanes, fut);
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
        // After every write in flight now. A failed flush says so itself
        // (`Change::WriteFailed`), which stops the quit.
        let mut lanes = self.writes.lanes();
        lanes.extend([VIEW_LANE.to_string(), FLUSH_LANE.to_string()]);
        self.write_thread("bg-quit-flush", "the layout".into(), &lanes, async move {
            let _ = s.flush().await;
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
        if left > 0 && since.elapsed() > Duration::from_millis(300) {
            let line =
                format!("Saving your last change{} before quitting… (⌘Q again quits now and loses {})", if left == 1 { "" } else { "s" }, if left == 1 { "it" } else { "them" });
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
        let first = w.ordered("x".into(), &["n:a".into()], async move {
            let _ = gate_rx.recv().await;
            l1.lock().unwrap().push("move");
        });
        let l2 = log.clone();
        let second = w.ordered("x".into(), &["n:a".into(), "r:x".into()], async move { l2.lock().unwrap().push("resize") });
        let l3 = log.clone();
        let other = w.ordered("x".into(), &["n:b".into()], async move { l3.lock().unwrap().push("other") });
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
        // What is in flight reads back, once each, until it is done.
        let a = w.ordered("the move of t1".into(), &["n:z".into()], async {});
        let b = w.ordered("the move of t1".into(), &["n:y".into()], async {});
        let c = w.ordered("a card".into(), &["c:x".into()], async {});
        assert_eq!(w.describe(), vec!["a card".to_string(), "the move of t1".to_string()]);
        assert!(w.busy("n:z") && !w.busy("n:q"));
        drop((a, b));
        assert_eq!(w.describe(), vec!["a card".to_string()]);
        drop(c);
        assert!(w.describe().is_empty());
        // A dropped write frees its lane too.
        let dropped = w.ordered("x".into(), &["n:a".into()], async {});
        drop(dropped);
        let after = w.ordered("x".into(), &["n:a".into()], async { 7 });
        assert_eq!(futures_lite::future::block_on(after), 7);
        assert_eq!(w.in_flight(), 0);
    }
}
