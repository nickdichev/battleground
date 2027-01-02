//! Failure points on the write engine's error paths (plan item 5.10).
//!
//! Each test arms one named fault (`battleground_hcclient::fail`, compiled
//! only with hcclient's `failpoints` feature, which this crate's
//! dev-dependencies turn on) on the client a `State` writes through, makes a
//! write meet it, and checks three things:
//!
//! - the error keeps "nothing was sent" ([`Error::did_not_happen`], `bgr`
//!   exit 1) apart from "it may have happened"
//!   ([`Error::MayNotHaveBeenSaved`], `bgr` exit 75, `ctx::failure`);
//! - a retry converges: the document ends as one clean write would leave it,
//!   one version on (applied twice equals once);
//! - nothing leaks ([`Rig::run`]): no `hc connect` child or its watchdog, no
//!   core of the test's own, no socket and no temp dir, also when the test
//!   fails.
//!
//! The tests take turns ([`SERIAL`]): "no child of this process is left"
//! only means something while no other test is starting children.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use battleground_hcclient::fail::{Fault, Point};
use battleground_hcclient::{Client, Machine, Options as HcOptions};
use battleground_state::{Error, NewCard, NewRegion, Options, State};
use battleground_testkit::{Traces, budget, budget_below};
use battleground_transport::{Target, Transports};
use common::{Core, CoreExt, Root, T, need_hc, raw, within};

static SERIAL: Mutex<()> = Mutex::new(());

const CARDS: &str = "bg-cards";
const TOKEN: &str = "fault-test-card";
/// The `pending_expiry` the tests give `State` (`rig.state(30 s)`): a write that waited for it
/// instead of retrying past its fault would end there.
const PENDING_EXPIRY: Duration = Duration::from_secs(30);

/// A client that can meet faults and a second, clean client to look with, on
/// a core and a dir that [`Rig::run_checked`] owns: it drops the clients
/// first and looks for their children while the core still runs, then stops
/// the core.
struct Rig<'a> {
    looker: Arc<Client>,
    client: Arc<Client>,
    root: &'a Root,
}

impl Rig<'_> {
    /// Run `f` on a fresh rig, then drop everything and fail if anything of
    /// it is left. The check runs when `f` panics too (and the panic is
    /// passed on after it), so a failing test is also checked for leaks.
    fn run(tag: &str, f: impl FnOnce(&Rig)) {
        let hc = need_hc!();
        let (r, left) = Self::run_checked(&hc, tag, f);
        if let Err(p) = r {
            if !left.is_empty() {
                eprintln!("and it left behind: {left:#?}");
            }
            std::panic::resume_unwind(p);
        }
        assert!(left.is_empty(), "left behind: {left:#?}");
    }

    /// [`Self::run`], returning `f`'s outcome and what was left behind. The
    /// order matters: a live `hc connect` child exits with its core, so a
    /// leaked client shows only while the core is up. So: `f`, drop the
    /// clients, look for children (`hc connect` and its watchdog) with the
    /// core still running, then stop the core and look for the rest (core
    /// process, socket, temp dir). A teardown step that fails is reported in
    /// the list, and the leak check runs regardless.
    fn run_checked(hc: &std::path::Path, tag: &str, f: impl FnOnce(&Rig)) -> (std::thread::Result<()>, Vec<String>) {
        let _turn = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let mut traces = Traces::new();
        let root = Root::new(tag);
        let core = Core::new(&root, hc, "a");
        let looker = core.client();
        traces.cores.extend(core.pid());
        traces.paths.extend([root.0.clone(), core.dir.join("hc.sock")]);
        let client = Arc::new(within(T, Client::connect(dial_options(&core, &root))).expect("connect"));
        let rig = Rig { looker, client, root: &root };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&rig)));
        drop(rig);
        let mut left: Vec<String> =
            traces.children_left(budget(Duration::from_secs(10))).into_iter().map(|c| format!("{c} (after its clients were dropped, core still up)")).collect();
        let mut teardown = |what: &str, drop_it: Box<dyn FnOnce()>| {
            if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(drop_it)) {
                let msg = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                left.push(format!("teardown of {what} failed: {msg}"));
            }
        };
        teardown("the core", Box::new(move || drop(core)));
        teardown("the temp dir", Box::new(move || drop(root)));
        left.extend(traces.left(budget(Duration::from_secs(10))));
        (r, left)
    }

    /// A `State` on the faulty client. `expiry`: how long a write whose
    /// outcome is unknown waits for the line before it gives up (75).
    fn state(&self, expiry: Duration) -> State {
        let o = Options { call_timeout: Duration::from_millis(800), conflict_budget: Duration::from_secs(1), pending_expiry: expiry, ..Options::default() };
        within(T, State::once(self.client.clone(), o)).unwrap()
    }

    /// `name` as the core has it now, asked by the clean client.
    fn doc(&self, name: &str) -> (u64, serde_json::Value) {
        raw(&self.looker, &Machine::Local, name)
    }

    fn cards(&self) -> Vec<String> {
        let (_, v) = self.doc(CARDS);
        let mut t: Vec<String> = v["cards"].as_object().into_iter().flatten().filter_map(|(_, c)| c["text"].as_str().map(String::from)).collect();
        t.sort();
        t
    }

    /// The pid of the faulty client's `hc connect` child.
    fn child(&self) -> Option<u32> {
        self.client.connection().map(|i| i.pid)
    }

    /// While this file exists the client can't dial its core (its line is
    /// down); [`dial_options`]'s script refuses.
    fn line_down(&self, down: bool) {
        let f = self.dial_down();
        if down {
            std::fs::write(f, "").unwrap();
        } else {
            let _ = std::fs::remove_file(f);
        }
    }

    fn dial_down(&self) -> PathBuf {
        self.root.0.join("dial-down")
    }
}

/// The faulty client's options: its connection is a script that becomes `hc
/// connect` unless `dial-down` exists in `root`, and a silent connection is
/// given up after 1 s (so a frozen child is noticed quickly).
fn dial_options(core: &Core, root: &Root) -> HcOptions {
    let hc = core.hc.display();
    let down = root.0.join("dial-down");
    let script = root.script("dial", &format!("if [ -e '{}' ]; then echo 'dial: the line is down' >&2; exit 1; fi\nexec '{hc}' connect", down.display()));
    let t = Transports { env: core.env(), forward_stderr: false, grace: Duration::from_millis(300), ..Transports::new() };
    let mut o = HcOptions::new(t, Target::new("local", &script.display().to_string()));
    o.ping_timeout = Duration::from_secs(1);
    o
}

fn card(token: Option<&str>) -> NewCard {
    NewCard { text: "once".into(), token: token.map(String::from), ..NewCard::default() }
}

/// One card write meets `fault` at `at` (once, then the retry goes
/// through); the write succeeds, and a second run with the same token
/// changes nothing: one card, one version on.
fn converges(tag: &str, at: Point, fault: Fault) {
    Rig::run(tag, |rig| {
        let s = rig.state(Duration::from_secs(30));
        let (v0, _) = rig.doc(CARDS);
        rig.client.arm("doc.set", at, fault, 1);
        let started = Instant::now();
        let first = within(T, s.add_card(&Machine::Local, card(Some(TOKEN))));
        assert_eq!(rig.client.faults_met(), 1, "the write met its fault");
        let c = first.unwrap_or_else(|e| panic!("{fault:?} at {at:?}: {e}"));
        assert!(started.elapsed() < budget_below(Duration::from_secs(15), PENDING_EXPIRY), "took {:?}", started.elapsed());
        let again = within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        assert_eq!(again, c, "the same card");
        assert_eq!(rig.cards(), ["once"]);
        assert_eq!(rig.doc(CARDS).0, v0 + 1, "exactly one write landed");
    });
}

#[test]
fn a_child_that_dies_with_the_write_in_its_pipe_is_retried_once() {
    converges("childsend", Point::Send, Fault::ChildDies);
}

#[test]
fn a_child_that_dies_after_the_write_landed_is_not_written_twice() {
    converges("childreply", Point::Reply, Fault::ChildDies);
}

#[test]
fn a_write_that_never_went_out_times_out_and_is_retried() {
    converges("lostsend", Point::Send, Fault::Lost);
}

#[test]
fn a_lost_reply_times_out_and_is_not_written_twice() {
    converges("lostreply", Point::Reply, Fault::Lost);
}

#[test]
fn a_frozen_child_with_a_full_pipe_is_replaced_and_the_write_retried() {
    converges("frozen", Point::Send, Fault::Frozen);
}

#[test]
fn a_version_conflict_reads_again_and_writes_once() {
    Rig::run("conflict", |rig| {
        let s = rig.state(Duration::from_secs(30));
        let (v0, _) = rig.doc(CARDS);
        rig.client.arm("doc.set", Point::Send, Fault::StaleVersion, 1);
        within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        assert_eq!(s.conflicts(), 1);
        assert_eq!(rig.cards(), ["once"]);
        assert_eq!(rig.doc(CARDS).0, v0 + 1);
    });
}

/// Conflicts past the budget: `Busy`, and nothing was written (not 75).
#[test]
fn conflicts_past_the_budget_are_busy_and_write_nothing() {
    Rig::run("busy", |rig| {
        let s = rig.state(Duration::from_secs(30));
        let (v0, _) = rig.doc(CARDS);
        rig.client.arm("doc.set", Point::Send, Fault::StaleVersion, usize::MAX);
        assert_eq!(within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))), Err(Error::Busy));
        assert_eq!(rig.doc(CARDS).0, v0, "nothing written");
        rig.client.disarm();
        within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        assert_eq!((rig.cards(), rig.doc(CARDS).0), (vec!["once".to_string()], v0 + 1));
    });
}

/// A closed pipe refuses the write before anything is sent: "nothing was
/// changed" (exit 1, the app undoes it on screen), and the document is as
/// it was. The client dials again; a second run writes it once.
#[test]
fn a_closed_pipe_is_nothing_sent() {
    Rig::run("pipe", |rig| {
        let s = rig.state(Duration::from_secs(30));
        let (v0, _) = rig.doc(CARDS);
        let old = rig.child();
        rig.client.arm("doc.set", Point::Send, Fault::PipeClosed, 1);
        let e = within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap_err();
        assert!(e.did_not_happen() && matches!(e, Error::DidNotHappen { .. }), "{e:?}");
        assert_eq!(rig.doc(CARDS).0, v0, "nothing written");
        common::until(T, "dialled again", || rig.client.is_connected() && rig.child() != old);
        within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        assert_eq!((rig.cards(), rig.doc(CARDS).0), (vec!["once".to_string()], v0 + 1));
    });
}

/// Every try times out until the expiry: "may not have been saved" (75),
/// never "nothing changed". Run again (as `bgr` says), it lands once.
#[test]
fn writes_that_keep_timing_out_may_not_have_been_saved() {
    Rig::run("expire", |rig| {
        let s = rig.state(Duration::from_secs(3));
        let (v0, _) = rig.doc(CARDS);
        rig.client.arm("doc.set", Point::Send, Fault::Lost, usize::MAX);
        let e = within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap_err();
        assert!(matches!(e, Error::MayNotHaveBeenSaved { .. }) && !e.did_not_happen(), "{e:?}");
        rig.client.disarm();
        within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        assert_eq!((rig.cards(), rig.doc(CARDS).0), (vec!["once".to_string()], v0 + 1));
    });
}

/// The write lands, the child dies before its reply, and the line stays
/// down past the expiry: 75, though it went in. Run again with the same
/// token (the operation's own retry), it is not written twice.
#[test]
fn a_write_that_landed_while_the_line_went_is_75_and_safe_to_repeat() {
    Rig::run("landed", |rig| {
        let s = rig.state(Duration::from_secs(2));
        let (v0, _) = rig.doc(CARDS);
        rig.line_down(true);
        rig.client.arm("doc.set", Point::Reply, Fault::ChildDies, 1);
        let e = within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap_err();
        assert!(matches!(e, Error::MayNotHaveBeenSaved { .. }), "{e:?}");
        assert_eq!((rig.cards(), rig.doc(CARDS).0), (vec!["once".to_string()], v0 + 1), "it went in");
        rig.line_down(false);
        assert!(within(T, rig.client.wait_connected(T)));
        within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        assert_eq!((rig.cards(), rig.doc(CARDS).0), (vec!["once".to_string()], v0 + 1));
    });
}

/// What `bgr card add` does when told "75: run it again": a new process, so
/// a new token (`crates/cli/src/main.rs`, `NewCard { .. }` with no token).
/// When the first write had landed, the card is made twice. Scan bug 26.
#[test]
#[ignore = "scan bug 26: after exit 75 `bgr card add` (also `card item add`, `mail send`) run again makes a second card, as each run has a fresh token"]
fn running_bgr_again_after_75_does_not_make_a_second_card() {
    Rig::run("again", |rig| {
        let s = rig.state(Duration::from_secs(2));
        rig.line_down(true);
        rig.client.arm("doc.set", Point::Reply, Fault::ChildDies, 1);
        let e = within(T, s.add_card(&Machine::Local, card(None))).unwrap_err();
        assert!(matches!(e, Error::MayNotHaveBeenSaved { .. }), "{e:?}");
        rig.line_down(false);
        assert!(within(T, rig.client.wait_connected(T)));
        // The second run: another `bgr`, another client, another token.
        let again = within(T, State::once(rig.looker.clone(), Options::default())).unwrap();
        within(T, again.add_card(&Machine::Local, card(None))).unwrap();
        assert_eq!(rig.cards(), ["once"], "one card");
    });
}

/// `set_at` (deleting a region writes `null` at the version read) resolves
/// an unknown outcome by reading: at version + 1 with its value, it went in.
#[test]
fn a_delete_whose_reply_is_lost_is_resolved_by_reading() {
    for (tag, at, fault) in [("dellost", Point::Reply, Fault::Lost), ("delchild", Point::Reply, Fault::ChildDies), ("delsend", Point::Send, Fault::Lost)] {
        Rig::run(tag, |rig| {
            let s = rig.state(Duration::from_secs(30));
            let r = within(T, s.create_region(&Machine::Local, NewRegion { name: "doomed".into(), rect: (0.0, 0.0, 500.0, 400.0), ..NewRegion::default() })).unwrap();
            let (v0, _) = rig.doc(&r.doc());
            rig.client.arm("doc.set", at, fault, 1);
            within(T, s.delete_region(&r)).unwrap_or_else(|e| panic!("{fault:?} at {at:?}: {e}"));
            assert_eq!(rig.client.faults_met(), 1);
            let (v1, value) = rig.doc(&r.doc());
            assert_eq!((v1, value), (v0 + 1, serde_json::Value::Null), "{fault:?} at {at:?}: one null written");
            assert!(rig.doc("bg-regions").1["regions"].get(&r.id).is_none(), "unlisted");
            within(T, s.delete_region(&r)).unwrap();
            assert_eq!(rig.doc(&r.doc()).0, v0 + 1, "deleting again writes nothing");
        });
    }
}

/// A test that fails half-way, with a child frozen and a fault armed,
/// still leaves nothing behind: the rig's drop runs while it unwinds.
///
/// Its line is down first, so the client can't dial a new child: the
/// frozen one is either still live when the test fails (and the drop closes
/// it) or already killed by the ping timeout, with every redial refused.
/// Either way no reconnect can finish, so the test never meets scan bug 30
/// (a client dropped mid-reconnect keeps its new child), which made it fail
/// about one run in twenty before. The write's expiry plays no part: the
/// timed-out future is dropped with the test.
///
/// It runs twice, to reach both branches on purpose: failing after 0.3 s,
/// before the 1 s ping timeout, so the drop closes a child that is still
/// live (stopped); and after 2 s, when the ping timeout has killed it. (On
/// a machine loaded enough that the 0.3 s timer fires after the ping
/// timeout, the first run takes the second branch; both must pass.)
#[test]
fn a_failing_fault_test_leaves_nothing_behind() {
    let hc = need_hc!();
    for (tag, fail_after) in [("failing-live", Duration::from_millis(300)), ("failing", Duration::from_secs(2))] {
        let (r, left) = Rig::run_checked(&hc, tag, |rig| {
            let s = rig.state(Duration::from_secs(30));
            rig.line_down(true);
            rig.client.arm("doc.set", Point::Send, Fault::Frozen, usize::MAX);
            // Fails (times out) with the write out and the child stopped.
            within(fail_after, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap();
        });
        let msg = *r.unwrap_err().downcast::<String>().unwrap();
        assert!(msg.contains("timed out"), "{tag}: {msg}");
        assert!(left.is_empty(), "{tag}: left behind: {left:#?}");
    }
}

/// The leak check itself: a client that is never dropped keeps its `hc
/// connect` child, and the check, which looks while the core is still up,
/// must say so (after the core stops the child would exit on its own and the
/// leak would go unseen).
#[test]
fn a_leaked_client_is_seen_by_the_leak_check() {
    let hc = need_hc!();
    let (r, left) = Rig::run_checked(&hc, "leaked", |rig| {
        // Its line is refused from now on, so the leaked client cannot dial a
        // new core when this one stops; it keeps only the child it has.
        rig.line_down(true);
        Box::leak(Box::new(rig.client.clone()));
    });
    assert!(r.is_ok());
    assert!(left.iter().any(|l| l.contains("connect")), "the leaked client's `hc connect` child is reported: {left:#?}");
}

/// The write lands, its reply is lost, and the read that resolves the
/// unknown outcome meets a dying child: the engine returns the read's
/// `ConnectionLost` as it is (`engine.rs`, `update`'s read arm only keeps
/// waiting for `did_not_happen` and `MayNotHaveBeenSaved`), so `bgr` exits 1,
/// "failed", for a card that was saved. It should be 75. Scan bug 28.
#[test]
#[ignore = "scan bug 28: a read that fails while a write's outcome is unknown returns Client(ConnectionLost) (exit 1), not MayNotHaveBeenSaved (75), though the write landed"]
fn a_read_that_fails_after_an_unknown_write_is_75_not_a_plain_failure() {
    Rig::run("readfails", |rig| {
        let s = rig.state(Duration::from_secs(2));
        let (v0, _) = rig.doc(CARDS);
        rig.client.arm("doc.set", Point::Reply, Fault::Lost, 1);
        // The read that resolves the unknown outcome meets the dying child,
        // not the first read: arm it once the write's reply has been lost.
        let e = std::thread::scope(|sc| {
            sc.spawn(|| {
                common::until(T, "the write's fault was met", || rig.client.faults_met() >= 1);
                rig.client.arm("doc.get", Point::Reply, Fault::ChildDies, 1);
            });
            within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap_err()
        });
        assert!(rig.client.faults_met() >= 2, "both faults were met: {} met, error {e:?}", rig.client.faults_met());
        assert_eq!((rig.cards(), rig.doc(CARDS).0), (vec!["once".to_string()], v0 + 1), "it went in");
        assert!(matches!(e, Error::MayNotHaveBeenSaved { .. }), "{e:?}");
    });
}

/// A client closed (what dropping its last handle does) while it dials
/// again, after its new `hc connect` child has said hello and before that
/// child is installed: `shutdown` finds no live connection to close, then
/// `install` (`crates/hcclient/src/conn.rs`) makes the child live without
/// looking at `closed`, and nothing closes it after. The child, its
/// watchdog and its connection thread run until the core stops. The hold
/// ([`Client::hold_next_install`]) puts the close in that gap every time.
/// Scan bug 30.
#[test]
#[ignore = "scan bug 30: a client dropped while it reconnects keeps its new `hc connect` child (and watchdog and thread) until its core stops, as `install` doesn't check `closed`"]
fn a_client_dropped_while_it_dials_again_leaves_no_child() {
    Rig::run("redial", |rig| {
        let s = rig.state(Duration::from_secs(30));
        let held = rig.client.hold_next_install();
        rig.client.arm("doc.set", Point::Send, Fault::PipeClosed, 1);
        // Nothing sent; the connection is closed and dialled again.
        let e = within(T, s.add_card(&Machine::Local, card(Some(TOKEN)))).unwrap_err();
        assert!(e.did_not_happen(), "{e:?}");
        assert!(held.reached(T), "the reconnect got between its child's hello and its install");
        rig.client.close();
        held.release();
        // `Rig::run` drops the clients and fails if a child of theirs is
        // still there while the core runs.
    });
}

/// Plan 6.5, the start-up calls: a core that takes `events.subscribe` and
/// never answers it doesn't hold the app's start. `State::watch` fails
/// within the call timeout with "not answering" (a read: nothing changed,
/// `bgr` exit 1), and works once the core answers again. It used to wait
/// for ever.
#[test]
fn a_subscribe_never_answered_fails_the_watch_start_in_time() {
    Rig::run("subscribe", |rig| {
        let o = Options { call_timeout: Duration::from_millis(800), ..Options::default() };
        rig.client.arm("events.subscribe", Point::Reply, Fault::Lost, 1);
        let started = Instant::now();
        let r = within(T, State::watch(rig.client.clone(), o.clone()));
        let e = r.err().expect("the start fails");
        assert_eq!(rig.client.faults_met(), 1);
        assert!(started.elapsed() < budget(Duration::from_secs(5)), "took {:?}", started.elapsed());
        assert!(e.did_not_happen() && matches!(e, Error::DidNotHappen { machine: Machine::Local, silent: true }), "{e:?}");
        let (w, _e) = within(T, State::watch(rig.client.clone(), o)).unwrap();
        drop(w);
    });
}

/// Plan 6.5, the start-up timeouts: every `machine.list` reply is lost, so
/// `State::watch`'s first call (the machines) fails within the call timeout
/// with "not answering" (a read: exit 1), not a hang. The call timeout is
/// well below the client's 1 s ping timeout, so the start's own timer
/// decides, not a lost connection. Once the core answers again, the start
/// works.
#[test]
fn a_machine_list_never_answered_fails_the_watch_start_in_time() {
    Rig::run("machinelist", |rig| {
        let o = Options { call_timeout: Duration::from_millis(300), ..Options::default() };
        rig.client.arm("machine.list", Point::Reply, Fault::Lost, usize::MAX);
        let started = Instant::now();
        let e = within(T, State::watch(rig.client.clone(), o.clone())).err().expect("the start fails");
        assert!(started.elapsed() < budget(Duration::from_secs(3)), "took {:?}", started.elapsed());
        assert!(rig.client.faults_met() >= 1);
        assert!(e.did_not_happen() && matches!(e, Error::DidNotHappen { machine: Machine::Local, silent: true }), "{e:?}");
        rig.client.disarm();
        // The client's own poll may have given the silent connection up meanwhile: wait for it to be back.
        common::until(T, "the start works again", || within(T, State::watch(rig.client.clone(), o.clone())).is_ok());
    });
}

/// Plan 6.5, the time-boxed listing: every `terminal.list` reply is lost.
/// The watch still starts, within its listing timeout (no hang), and a
/// listing that never came cleans nothing up: the placed terminal keeps
/// its placement and its mailbox.
#[test]
fn a_listing_never_answered_does_not_hold_the_watch_start_or_clean_up() {
    Rig::run("listlost", |rig| {
        let s = rig.state(Duration::from_secs(30));
        let spec =
            battleground_hcclient::Spec { argv: vec!["sh".into(), "-c".into(), "exec cat".into()], labels: [("bg".to_string(), "1".to_string())].into(), ..Default::default() };
        let t = within(T, rig.looker.create(&spec)).unwrap().addr;
        common::until(T, "listed", || {
            within(T, s.refresh()).unwrap();
            s.terminals().iter().any(|x| x.addr == t)
        });
        let r = within(T, s.create_region(&Machine::Local, NewRegion { name: "here".into(), rect: (0.0, 0.0, 800.0, 600.0), ..NewRegion::default() })).unwrap();
        let n = s.node_of(&t).unwrap();
        within(T, s.place(&n, &r, Some((10.0, 10.0)))).unwrap();
        let sent = within(T, s.send_mail(&Machine::Local, None, &battleground_state::Address::Terminal(t.id.clone()), "keep me", battleground_state::Delivery::Inbox)).unwrap();
        assert!(sent.iter().all(|x| x.result.is_ok()), "{sent:?}");
        drop(s);

        rig.client.arm("terminal.list", Point::Reply, Fault::Lost, usize::MAX);
        let o = Options { call_timeout: Duration::from_millis(800), list_timeout: Duration::from_secs(1), ..Options::default() };
        let started = Instant::now();
        let (w, _e) = within(T, State::watch(rig.client.clone(), o)).unwrap();
        assert!(started.elapsed() < budget(Duration::from_secs(6)), "took {:?}", started.elapsed());
        assert!(rig.client.faults_met() >= 1, "a listing was lost");
        std::thread::sleep(Duration::from_secs(3));
        assert!(common::placed_in(&rig.looker, &r, &n), "its placement");
        let (_, mail) = rig.doc(&format!("bg-mail-{}", t.id));
        assert_eq!(mail["mail"].as_object().map(|m| m.len()), Some(1), "its mailbox: {mail}");
        drop(w);
        rig.client.disarm();
    });
}
