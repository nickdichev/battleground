//! A machine whose line freezes: hc 0.1.23 waits about 3 s for it, then
//! lists it as connected with none of its terminals. Nothing of it may be
//! cleaned up for that. Three isolated cores, `a` (the app's), `b` and
//! `c`, joined with `--via`. Skipped when `herdr-core` isn't on PATH.
//!
//! The app's client runs without hcclient's probe here, so its `Silent`
//! verdict can't hide the machine by luck of timing: what must stop the
//! cleanup is `terminal.get` not saying `not_found`.

mod common;

use std::time::{Duration, Instant};

use battleground_hcclient::{Addr, Client, Machine, Reach};
use battleground_state::*;
use common::*;

/// hcclient's verdict on a line that stays silent: `BUSY_CAP` in `crates/hcclient/src/conn.rs`
/// (20 s; the test cannot import it, it is `pub(crate)`). A limit that means "before the
/// verdict" goes through `budget_below(.., VERDICT)`, not `budget`.
const VERDICT: Duration = Duration::from_secs(20);

fn b() -> Machine {
    Machine::named("b")
}

fn c() -> Machine {
    Machine::named("c")
}

fn opts() -> Options {
    Options { call_timeout: Duration::from_secs(3), ..Options::default() }
}

/// `n` is placed in `r` in the app core's `bg-sync`, where every placement is.
fn has_entry(client: &std::sync::Arc<Client>, r: &RegionKey, n: &NodeRef) -> bool {
    placed_in(client, r, n)
}

struct Three {
    p: Pair,
    c: Core,
    ca: std::sync::Arc<Client>,
}

fn three(tag: &str, hc: &std::path::Path) -> Three {
    let p = pair(tag, hc);
    let c = Core::new(&p.root, hc, "c");
    let via_c = c.via(&p.root);
    let ca = p.a.logged_client(&p.root, false);
    p.add_b(&ca);
    within(Duration::from_secs(30), ca.ensure_machine("c", &Reach::Via(via_c.display().to_string()), None)).unwrap();
    until(T, "c connected", || ca.machine("c").is_some_and(|m| m.usable()));
    Three { p, c, ca }
}

/// A terminal on `m`, placed in the local region `r`, with a message and a
/// card pinned to it.
fn furnish(s: &State, ca: &Client, m: Machine, r: &RegionKey, x: f64) -> (Addr, NodeRef, CardRef) {
    let t = cat(ca, m.clone(), &format!("t-{m}"));
    until(T, "listed", || {
        within(T, s.refresh()).unwrap();
        s.terminals().iter().any(|x| x.addr == t)
    });
    let n = s.node_of(&t).unwrap();
    within(T, s.place(&n, r, Some((x, 10.0)))).unwrap();
    let sent = within(T, s.send_mail(&m, None, &Address::Terminal(t.id.clone()), "keep me", Delivery::Inbox)).unwrap();
    assert!(sent.iter().all(|x| x.result.is_ok()), "{sent:?}");
    let card = within(T, s.add_card(&m, NewCard { text: "pinned".into(), pin: Some((t.id.clone(), 5.0, 5.0)), ..NewCard::default() })).unwrap();
    (t, n, card)
}

/// Everything of `t` is still there: its entry in `r`, its mail, its card.
fn intact(ca: &std::sync::Arc<Client>, r: &RegionKey, t: &Addr, n: &NodeRef, card: &CardRef) {
    assert!(has_entry(ca, r, n), "{t}'s entry in the local region");
    let (_, mail) = raw(ca, &t.machine, &format!("bg-mail-{}", t.id));
    assert_eq!(mail["mail"].as_object().map(|m| m.len()), Some(1), "{t}'s mailbox: {mail}");
    let (_, cards) = raw(ca, &t.machine, "bg-cards");
    assert!(cards["cards"].get(card.n.to_string()).is_some(), "{t}'s pinned card: {cards}");
}

/// Watch for `d` that `n`'s entry in `r` stays.
fn stays(ca: &std::sync::Arc<Client>, r: &RegionKey, n: &NodeRef, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        assert!(has_entry(ca, r, n), "{n}'s entry in the local region was removed");
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// A write to a frozen line gives up once `pending_expiry` has passed, not
/// when hcclient finally calls the line silent (reads that time out leave
/// it "up"). When the line is back the card is there at most once, and a
/// retry with the same token makes it exactly once.
#[test]
fn a_pending_write_to_a_frozen_line_expires_on_time() {
    let hc = need_hc!();
    let p = pair("frzexp", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let o = Options { call_timeout: Duration::from_secs(1), pending_expiry: Duration::from_secs(3), ..Options::default() };
    let s = within(T, State::once(ca.clone(), o)).unwrap();
    within(T, s.add_card(&b(), NewCard { text: "warm".into(), ..NewCard::default() })).unwrap();
    p.b.freeze();
    let t0 = Instant::now();
    let card = || NewCard { text: "pending".into(), token: Some("tok-frozen".into()), ..NewCard::default() };
    let r = within(Duration::from_secs(60), s.add_card(&b(), card()));
    let took = t0.elapsed();
    assert!(matches!(r, Err(Error::MayNotHaveBeenSaved { .. })), "{r:?}");
    // 3 s, and a call timeout or two; hcclient's verdict comes ~20 s in (`VERDICT`), so this
    // limit stays under it whatever `BG_TEST_BUDGET` is.
    assert!(took < budget_below(Duration::from_secs(12), VERDICT), "took {took:?}");

    p.b.thaw();
    until(Duration::from_secs(40), "b answers", || ca.machine("b").is_some_and(|m| m.usable()) && within(Duration::from_secs(40), ca.doc_get(&b(), "bg-cards")).is_ok());
    let count = || raw(&ca, &b(), "bg-cards").1["cards"].as_object().map_or(0, |c| c.values().filter(|c| c["op"] == "tok-frozen").count());
    assert!(count() <= 1);
    let s = within(T, State::once(ca.clone(), Options::default())).unwrap();
    within(T, s.add_card(&b(), card())).unwrap();
    assert_eq!(count(), 1);
}

/// b freezes (the app's probe on: b is shown silent), and one of b's
/// terminals is removed on b meanwhile. Its `removed` arrives when b
/// thaws, while b is still silent, so nobody can say yet that it is gone:
/// its record is kept, and once b answers again the next look asks and
/// cleans it up, without waiting for a resync. b's live terminal stays.
#[test]
fn a_terminal_removed_while_its_machine_is_silent_is_cleaned_when_it_answers() {
    let hc = need_hc!();
    let p = pair("frzrm", &hc);
    let ca = p.a.logged_client(&p.root, true);
    p.add_b(&ca);
    let cb = p.b.client();
    let setup = within(T, State::once(ca.clone(), opts())).unwrap();
    let ra = within(T, setup.create_region(&Machine::Local, NewRegion { name: "here".into(), rect: (0.0, 0.0, 1000.0, 600.0), ..NewRegion::default() })).unwrap();
    let (tb, nb, _) = furnish(&setup, &ca, b(), &ra, 10.0);
    let (tb2, nb2, _) = furnish(&setup, &ca, b(), &ra, 300.0);
    drop(setup);
    let (w, _e) = within(T, State::watch(ca.clone(), opts())).unwrap();
    until(T, "watched", || w.terminals().iter().any(|t| t.addr == tb2));

    p.b.freeze();
    // The probe's verdict takes ~20 s; more under load.
    let end = Instant::now() + budget(Duration::from_secs(40));
    while !ca.machine("b").is_some_and(|m| !m.usable()) {
        assert!(Instant::now() < end, "timed out: b silent; links {:?} (frozen), b's line {:?}", p.b.links(), ca.machine("b").map(|m| m.link));
        std::thread::sleep(Duration::from_millis(50));
    }
    let on_b = Addr::local(tb2.id.clone());
    within(T, cb.kill(&on_b)).unwrap();
    within(T, cb.remove(&on_b)).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    p.b.thaw();
    let thawed = Instant::now();
    until(Duration::from_secs(15), "b's removed terminal's entry cleaned", || !has_entry(&ca, &ra, &nb2));
    eprintln!("cleaned {:?} after the thaw", thawed.elapsed());
    assert!(!w.terminals().iter().any(|t| t.addr == tb2), "its record went once b said not_found");
    assert!(has_entry(&ca, &ra, &nb), "b's live terminal stays");
    assert!(w.terminals().iter().any(|t| t.addr == tb));
}

/// The slow set: `#[ignore = "slow: …"]` in a module named `slow`
/// (docs/testing.md, "Speed"; `just slow` runs them).
mod slow {
    use super::*;

    /// c freezes and the app's local connection drops: a resync starts, held
    /// up by c. During it b freezes too, so the resync's listings call b
    /// connected with none of its terminals. b's entry in a local region, its
    /// mail and its pinned card stay, and so does its record.
    #[test]
    #[ignore = "slow: about 41 s, a resync held up by two frozen machines, then 15 s watching that the entry stays"]
    fn a_machine_frozen_during_a_resync_keeps_its_entries() {
        let hc = need_hc!();
        let Three { p, c: core_c, ca } = three("frzrs", &hc);
        let (w, e) = within(T, State::watch(ca.clone(), opts())).unwrap();
        let ra = within(T, w.create_region(&Machine::Local, NewRegion { name: "here".into(), rect: (0.0, 0.0, 1000.0, 600.0), ..NewRegion::default() })).unwrap();
        let (tb, nb, card) = furnish(&w, &ca, b(), &ra, 10.0);
        until(T, "watched", || w.terminals().iter().any(|t| t.addr == tb));

        // The resync to wait for is the next one.
        while e.try_recv().is_some() {}
        core_c.freeze();
        let dials = p.a.local_dials();
        p.a.drop_local();
        until(T, "dialled again", || p.a.local_dials() > dials);
        p.b.freeze();
        expect(&e, Duration::from_secs(90), "the resync", |c| matches!(c, Change::Resynced));
        // The resync's own cleanup has run; give the loop as long again.
        stays(&ca, &ra, &nb, Duration::from_secs(15));
        assert!(w.terminals().iter().any(|t| t.addr == tb), "b's record is kept");
        assert!(matches!(w.canvas().node(&nb).map(|v| v.what.clone()), Some(NodeWhat::Terminal(_))));

        p.b.thaw();
        core_c.thaw();
        until(Duration::from_secs(40), "b answers", || within(Duration::from_secs(40), ca.get(&tb)).is_ok());
        intact(&ca, &ra, &tb, &nb, &card);
    }

    /// b and c are frozen when the app starts watching: the first listing
    /// calls them connected without terminals. Their entries in a local
    /// region, their mail and their pinned cards stay.
    #[test]
    #[ignore = "slow: about 38 s, the watch returns only after its first resync with two machines frozen"]
    fn machines_frozen_at_watch_start_keep_their_entries() {
        let hc = need_hc!();
        let Three { p, c: core_c, ca } = three("frzst", &hc);
        let setup = within(T, State::once(ca.clone(), opts())).unwrap();
        let ra = within(T, setup.create_region(&Machine::Local, NewRegion { name: "here".into(), rect: (0.0, 0.0, 1000.0, 600.0), ..NewRegion::default() })).unwrap();
        let (tb, nb, card_b) = furnish(&setup, &ca, b(), &ra, 10.0);
        let (tc, nc, card_c) = furnish(&setup, &ca, c(), &ra, 300.0);
        drop(setup);

        p.b.freeze();
        core_c.freeze();
        // Returns after its first resync, cleanup included.
        let (w, _e) = within(Duration::from_secs(90), State::watch(ca.clone(), opts())).unwrap();
        stays(&ca, &ra, &nb, Duration::from_secs(5));
        assert!(has_entry(&ca, &ra, &nc));
        drop(w);

        p.b.thaw();
        core_c.thaw();
        until(Duration::from_secs(40), "b and c answer", || within(Duration::from_secs(40), async { ca.get(&tb).await.is_ok() && ca.get(&tc).await.is_ok() }));
        intact(&ca, &ra, &tb, &nb, &card_b);
        intact(&ca, &ra, &tc, &nc, &card_c);
    }
}
