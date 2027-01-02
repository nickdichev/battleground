//! The watch loop's reads (plan item 6.5): documents read together, per
//! machine and across machines; mailboxes counted by the loop after the
//! start, not during it; a listing that doesn't come in time; a machine
//! name, or the local socket, that points at another core. Isolated cores
//! joined with `--via`; skipped when `herdr-core` isn't on PATH.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use battleground_hcclient::{Addr, Client, Machine, Reach};
use battleground_state::*;
use common::*;

fn b() -> Machine {
    Machine::named("b")
}

fn c() -> Machine {
    Machine::named("c")
}

/// `python3` on PATH (the delaying line's relay); `None`: skipped.
fn python() -> Option<PathBuf> {
    let found = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).map(|d| d.join("python3")).find(|p| p.is_file());
    if found.is_none() {
        battleground_testkit::skip_if(battleground_testkit::hc_required(std::env::var_os("BG_REQUIRE_HC").as_deref()), "no python3 on PATH");
    }
    found
}

/// Add `core` to the client's core as `name`, through a line that holds
/// every chunk each way for the seconds in `delay` (none yet: no delay).
fn add_slow(ca: &Client, core: &Core, name: &str, python: &Path, delay: &Path) {
    let via = core.slow_via(python, delay);
    within(Duration::from_secs(30), ca.ensure_machine(name, &Reach::Via(via.display().to_string()), None)).unwrap();
    until(T, &format!("{name} connected"), || ca.machine(name).is_some_and(|m| m.usable()));
}

/// The app's options: the relay on, as `hosts.rs` starts it.
fn app() -> Options {
    Options { relay: true, ..Options::default() }
}

/// `n` terminals on `m`, each with one unread message and a pinned card.
fn furnish(s: &State, ca: &Client, m: &Machine, n: usize) -> Vec<Addr> {
    let ts: Vec<Addr> = (0..n).map(|i| cat(ca, m.clone(), &format!("w{i}-{m}"))).collect();
    until(T, "listed", || {
        within(T, s.refresh()).unwrap();
        ts.iter().all(|t| s.terminals().iter().any(|x| x.addr == *t))
    });
    for t in &ts {
        let sent = within(T, s.send_mail(m, None, &Address::Terminal(t.id.clone()), "hello", Delivery::Inbox)).unwrap();
        assert!(sent.iter().all(|x| x.result.is_ok()), "{sent:?}");
        within(T, s.add_card(m, NewCard { text: format!("card for {t}"), pin: Some((t.id.clone(), 5.0, 5.0)), ..NewCard::default() })).unwrap();
    }
    ts
}

/// Three cores, `b` and `c` behind lines that wait `DELAY` per chunk each
/// way (a slow network), each with `PER` terminals that have mail and a
/// pinned card. Timed: the app's `State::watch` (the first full read), its
/// mailboxes counted, a resync after the local connection drops, and
/// `bgr`'s `State::once` + `load_all`. Read one after another, each of b's
/// and c's documents costs a round trip of at least 2 × `DELAY`; read
/// together, a machine costs a few. The numbers are in the 6.5 pull request.
#[test]
fn documents_are_read_together() {
    const DELAY: f64 = 0.25;
    const PER: usize = 6;
    let hc = need_hc!();
    let Some(python) = python() else { return };
    let root = Root::new("wread");
    let a = Core::new(&root, &hc, "a");
    let cb = Core::new(&root, &hc, "b");
    let cc = Core::new(&root, &hc, "c");
    let ca = a.logged_client(&root, true);
    let delay = root.0.join("delay");
    add_slow(&ca, &cb, "b", &python, &delay);
    add_slow(&ca, &cc, "c", &python, &delay);
    let setup = within(T, State::once(ca.clone(), Options::default())).unwrap();
    let mut all = Vec::new();
    for m in [Machine::Local, b(), c()] {
        all.extend(furnish(&setup, &ca, &m, PER));
    }
    drop(setup);
    std::fs::write(&delay, DELAY.to_string()).unwrap();

    let t0 = Instant::now();
    let (w, e) = within(Duration::from_secs(120), State::watch(ca.clone(), app())).unwrap();
    let start = t0.elapsed();
    until(Duration::from_secs(120), "every mailbox counted", || all.iter().all(|t| w.unread(t) == 1));
    let counted = t0.elapsed();

    while e.try_recv().is_some() {}
    let dials = a.local_dials();
    let t1 = Instant::now();
    a.drop_local();
    until(T, "dialled again", || a.local_dials() > dials);
    expect(&e, Duration::from_secs(120), "the resync", |c| matches!(c, Change::Resynced));
    let resync = t1.elapsed();
    drop(w);

    let t2 = Instant::now();
    let s = within(Duration::from_secs(120), State::once(ca.clone(), Options::default())).unwrap();
    within(Duration::from_secs(120), s.load_all());
    let once = t2.elapsed();
    let cards = within(T, s.cards(&b(), false)).unwrap();
    assert_eq!(cards.len(), PER, "b's cards were read");

    eprintln!(
        "watch-timing: 3 machines (2 at {DELAY} s per chunk each way), {PER} terminals with mail each: watch start {start:.2?}, mailboxes counted {counted:.2?}, resync {resync:.2?}, once + load_all {once:.2?}"
    );
    // Read one after another this took 14 s and more (numbers in the PR);
    // together, under 3 s here.
    assert!(start < budget(Duration::from_secs(6)), "the watch's start took {start:.2?}");
    assert!(resync < budget(Duration::from_secs(8)), "the resync took {resync:.2?}");
    assert!(once < budget(Duration::from_secs(6)), "once + load_all took {once:.2?}");
}

/// The watch's start doesn't wait for mailboxes: they are counted by the
/// loop after it (`Change::Mailbox`), and the mail already there is not
/// told as new (`Change::Mail`). b's line waits 1 s per chunk, so when
/// `State::watch` returns b's mailbox can't have been read yet.
#[test]
fn mailboxes_are_counted_after_the_start() {
    let hc = need_hc!();
    let Some(python) = python() else { return };
    let root = Root::new("wmail");
    let a = Core::new(&root, &hc, "a");
    let cb = Core::new(&root, &hc, "b");
    let ca = a.client();
    let delay = root.0.join("delay");
    add_slow(&ca, &cb, "b", &python, &delay);
    let setup = within(T, State::once(ca.clone(), Options::default())).unwrap();
    let t = furnish(&setup, &ca, &b(), 1).remove(0);
    drop(setup);
    std::fs::write(&delay, "1").unwrap();

    let (w, e) = within(Duration::from_secs(60), State::watch(ca.clone(), Options::default())).unwrap();
    assert_eq!(w.unread(&t), 0, "b's mailbox is read after the start, not during it");
    let told = expect(&e, Duration::from_secs(30), "b's mailbox counted", |c| matches!(c, Change::Mailbox { terminal, .. } | Change::Mail { to: terminal, .. } if *terminal == t));
    assert_eq!(told, Change::Mailbox { terminal: t.clone(), unread: 1 }, "counted, and the old message not told as new");
    assert_eq!(w.unread(&t), 1);
    // The message that was there before the start is never told.
    std::thread::sleep(Duration::from_secs(3));
    while let Some(c) = e.try_recv() {
        assert!(!matches!(c, Change::Mail { .. }), "an old message told as new: {c:?}");
    }
}

/// Stop `core`, wipe its state and give it a new identity: the next
/// `hc connect` to it starts a core with another id and no documents.
fn new_identity(core: &Core) -> String {
    let out = core.hc(&["server", "stop"]);
    assert!(out.status.success(), "server stop: {}", String::from_utf8_lossy(&out.stderr));
    let state = core.dir.join("state/herdr-core").join(&core.session);
    std::fs::remove_dir_all(&state).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let id = format!("{:032x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    std::fs::write(state.join("core.json"), serde_json::json!({"id": id, "name": format!("core-{}-new", core.session)}).to_string()).unwrap();
    id
}

fn card_texts(s: &State, m: &Machine) -> Vec<String> {
    within(T, s.cards(m, false)).map(|cs| cs.into_iter().map(|c| c.data.text).collect()).unwrap_or_default()
}

/// Machine `b` comes back as another core (reinstalled, its state lost; hc
/// refuses a new identity on a line, so the user removes b and adds it
/// again under the same name): the watch forgets what it read from the old one. Without that, the old
/// core's `bg-cards` (version 2) beat the new core's none (version 0) in
/// the cache, and the old cards were shown for ever.
#[test]
fn a_machine_name_on_another_core_is_not_served_the_old_cores_documents() {
    let hc = need_hc!();
    let p = pair("wcoreb", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, _e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    within(T, w.add_card(&b(), NewCard { text: "old core's".into(), ..NewCard::default() })).unwrap();
    within(T, w.add_card(&b(), NewCard { text: "old core's too".into(), ..NewCard::default() })).unwrap();
    until(T, "the watch has b's cards", || card_texts(&w, &b()).len() == 2);
    let old = ca.machine("b").unwrap().id;

    let new = new_identity(&p.b);
    assert_ne!(old, new);
    // hc pins a machine's identity ("a different core answers there"): the user removes b and adds it again.
    let out = p.a.hc(&["machine", "rm", "b"]);
    assert!(out.status.success(), "machine rm: {}", String::from_utf8_lossy(&out.stderr));
    until(T, "b removed", || ca.machine("b").is_none());
    p.add_b(&ca);
    let end = Instant::now() + Duration::from_secs(40);
    while !ca.machine("b").is_some_and(|m| m.id == new && m.usable()) {
        assert!(Instant::now() < end, "b is not the new core: {:?}", ca.machine("b"));
        std::thread::sleep(Duration::from_millis(200));
    }
    until(T, "the old core's cards are gone", || card_texts(&w, &b()).is_empty());
    // And the new core's are read as they come.
    within(T, w.add_card(&b(), NewCard { text: "new core's".into(), ..NewCard::default() })).unwrap();
    until(T, "the new core's card", || card_texts(&w, &b()) == ["new core's"]);
}

/// The local core is replaced under the same socket (its state lost): after
/// the reconnect the watch is this new core's, with none of the old one's
/// documents.
#[test]
fn a_new_local_core_is_not_served_the_old_cores_documents() {
    let hc = need_hc!();
    let root = Root::new("wcorea");
    let a = Core::new(&root, &hc, "a");
    let ca = a.logged_client(&root, true);
    let (w, e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    within(T, w.add_card(&Machine::Local, NewCard { text: "old core's".into(), ..NewCard::default() })).unwrap();
    within(T, w.add_card(&Machine::Local, NewCard { text: "old core's too".into(), ..NewCard::default() })).unwrap();
    until(T, "the watch has the cards", || card_texts(&w, &Machine::Local).len() == 2);
    assert_eq!(w.core_id(), a.id);

    while e.try_recv().is_some() {}
    let new = new_identity(&a);
    // The connection went with the core; the client dials again, which starts the new one.
    expect(&e, Duration::from_secs(40), "the resync", |c| matches!(c, Change::Resynced));
    assert_eq!(ca.core().map(|c| c.id).as_deref(), Some(new.as_str()));
    assert_eq!(w.core_id(), new, "the state's core id follows");
    until(T, "the old core's cards are gone", || card_texts(&w, &Machine::Local).is_empty());
}

/// The local core is replaced under the same socket, and the new core's
/// `bg-cards` happens to be at the version this client cached from the old
/// one (2). A write before anything has re-read (a `once` client has no
/// resync) is built from the new core's copy: the gate sees the new local
/// core id (from the reconnect's hello) and forgets the old core first.
/// Without that, the write at the cached version lands, carrying the old
/// core's cards over the new core's.
#[test]
fn a_write_after_a_new_local_core_is_built_from_the_new_cores_copy() {
    let hc = need_hc!();
    let root = Root::new("wcorew");
    let a = Core::new(&root, &hc, "a");
    let ca = a.client();
    let card = |s: &State, text: &str| within(T, s.add_card(&Machine::Local, NewCard { text: text.into(), ..NewCard::default() })).unwrap();
    let s = within(T, State::once(ca.clone(), Options::default())).unwrap();
    card(&s, "old core's");
    card(&s, "old core's too");
    let (cached, _) = raw(&ca, &Machine::Local, "bg-cards");

    let new = new_identity(&a);
    // The connection went with the core; the client dials again, which starts the new one.
    until(Duration::from_secs(40), "on the new core", || ca.is_connected() && ca.core().is_some_and(|c| c.id == new));
    // Another client brings the new core's `bg-cards` to the same version.
    let other = within(T, State::once(ca.clone(), Options::default())).unwrap();
    for i in 1..=cached {
        card(&other, &format!("new core's {i}"));
    }
    assert_eq!(raw(&ca, &Machine::Local, "bg-cards").0, cached);

    card(&s, "after");
    let (_, v) = raw(&ca, &Machine::Local, "bg-cards");
    let mut texts: Vec<&str> = v["cards"].as_object().into_iter().flatten().filter_map(|(_, c)| c["text"].as_str()).collect();
    texts.sort();
    assert_eq!(texts, ["after", "new core's 1", "new core's 2"], "{v}");
}

/// Rule: nothing is cleaned up because it is missing from a listing, and a
/// listing that times out is no listing at all. b freezes (hc's listing
/// waits ~3 s for it) and the watch's listings are given 1 s: each times
/// out. The watch still starts, in time, and b's terminal keeps its
/// placement, mail and card, as does the local one.
#[test]
fn a_listing_that_times_out_cleans_nothing_up() {
    let hc = need_hc!();
    let p = pair("wlist", &hc);
    let ca = p.a.logged_client(&p.root, false);
    p.add_b(&ca);
    let setup = within(T, State::once(ca.clone(), Options::default())).unwrap();
    let ra = within(T, setup.create_region(&Machine::Local, NewRegion { name: "here".into(), rect: (0.0, 0.0, 1000.0, 600.0), ..NewRegion::default() })).unwrap();
    let tb = furnish(&setup, &ca, &b(), 1).remove(0);
    let ta = furnish(&setup, &ca, &Machine::Local, 1).remove(0);
    let (nb, na) = (setup.node_of(&tb).unwrap(), setup.node_of(&ta).unwrap());
    within(T, setup.place(&nb, &ra, Some((10.0, 10.0)))).unwrap();
    within(T, setup.place(&na, &ra, Some((300.0, 10.0)))).unwrap();
    drop(setup);

    let _frozen = p.b.freeze_guard();
    let o = Options { list_timeout: Duration::from_secs(1), call_timeout: Duration::from_secs(2), ..Options::default() };
    let t0 = Instant::now();
    let (w, e) = within(Duration::from_secs(60), State::watch(ca.clone(), o)).unwrap();
    let took = t0.elapsed();
    // A listing (1 s), b's reads (2 s), the look's listing (1 s), b's card check: well under hc's
    // listing of a frozen machine a few times over.
    assert!(took < budget(Duration::from_secs(12)), "the start took {took:?}");
    // A look asks again; give it time to clean up if it would.
    while e.try_recv().is_some() {}
    std::thread::sleep(Duration::from_secs(5));
    for (t, n) in [(&tb, &nb), (&ta, &na)] {
        assert!(placed_in(&ca, &ra, n), "{t}'s placement");
    }
    drop(w);
    drop(_frozen);
    until(Duration::from_secs(40), "b answers", || within(Duration::from_secs(40), ca.get(&tb)).is_ok());
    let (_, mail) = raw(&ca, &b(), &format!("bg-mail-{}", tb.id));
    assert_eq!(mail["mail"].as_object().map(|m| m.len()), Some(1), "b's mailbox: {mail}");
    let (_, cards) = raw(&ca, &b(), "bg-cards");
    assert_eq!(cards["cards"].as_object().map(|m| m.len()), Some(1), "b's pinned card: {cards}");
    let (_, mail) = raw(&ca, &Machine::Local, &format!("bg-mail-{}", ta.id));
    assert_eq!(mail["mail"].as_object().map(|m| m.len()), Some(1), "the local mailbox: {mail}");
}
