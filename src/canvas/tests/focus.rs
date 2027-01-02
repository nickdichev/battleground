//! The focus and attention: a new terminal taking the focus, "needs you"
//! and ⌘J, the resume button, mail arriving, and where ⌘T starts a shell.
//!
//! These are the `focus` family of screenshot scenes (`newfocus`,
//! `attention`, `attn`, `mail`), `flat`'s "needs you" step and `wand`'s ⌘T
//! in the focused terminal's folder, ported (item 5.7 of docs/plan.md): one
//! test each, each step asserting what the scene only drew or printed.
//!
//! What stands in for the core here:
//!
//! - **Attention** is what the state computes: the same pure
//!   `attention::attention` over each terminal's record (its hooks' report,
//!   its `bgr need-user`, its parent), handed to the view's own
//!   `on_changes` as the state's events (`Harness::attend`). A test sets the
//!   labels (`Term::hook`, `Term::needs_user`, `Harness::set_label`), never
//!   the attention.
//! - **A terminal made** (`create_session`) is a write the view keeps
//!   (`Unsent::Create`); herdr-core's answer is a record handed to the view's
//!   own `created` (`Harness::answer_create`), and the place it writes lands
//!   with `Harness::answer_place`. The terminal is attached offline, which
//!   the view counts as attached (`is_attached`).
//! - ⌘T and ⌘J need a herdr-core connection to be routed as keys: ⌘J is the
//!   palette's "Go to next node that needs you"; ⌘T is the `create_session`
//!   it runs, called directly.

use battleground_harness::State as Hook;
use battleground_hcclient::{Addr, Machine};
use battleground_state::Change;
use gpui::{TestAppContext, point};

use crate::canvas::attention;
use crate::canvas::harness::{Harness, Scene, blocked, region_key, term};
use crate::canvas::writes::Unsent;

/// "Now" for the attention (ms since the epoch); reports are dated before it.
const NOW: u64 = 1_800_000_000_000;
const S: u64 = 1000;

fn addr(name: &str) -> Addr {
    Addr::local(format!("t-{name}"))
}

/// The palette row `title`, run: ⌘K, the query, down to the row, Enter.
fn palette(h: &mut Harness, query: &str, title: &str) {
    h.keys("cmd-k");
    h.type_text(query);
    let rows = h.read(|v| v.palette.as_ref().map(|p| p.titles()).unwrap_or_default());
    let k = rows.iter().position(|t| *t == title).unwrap_or_else(|| panic!("no row {title:?} among {rows:?}"));
    for _ in 0..k {
        h.keys("down");
    }
    h.keys("enter");
}

/// ⌘J, from the palette.
fn next_needs_you(h: &mut Harness) {
    palette(h, "next node", "Go to next node that needs you");
}

/// The attention chip on the named terminal's header (its words), as the
/// header takes it: the view's attention for it, unless it is parked.
fn chip(h: &mut Harness, name: &str) -> Option<String> {
    let id = h.id(name);
    h.read(|v| {
        let n = &v.nodes[v.node_index(id)?];
        let a = v.attention_of(n).filter(|_| !v.parked.contains(&n.id))?;
        attention::state_label(a, |t| v.addr_name(t))
    })
}

/// The named terminals in the order ⌘J visits them.
fn queue(h: &mut Harness) -> Vec<String> {
    h.read(|v| v.attention_queue().into_iter().filter_map(|id| v.node_index(id)).filter_map(|i| v.term_name(&v.nodes[i])).collect())
}

/// The named node lies wholly in the canvas part of the window.
fn on_screen(h: &mut Harness, name: &str) -> bool {
    let (x, y, w, hh) = h.rect(name);
    h.read(|v| {
        let (a, b) = (v.camera.world_to_screen(point(x, y)), v.camera.world_to_screen(point(x + w, y + hh)));
        let (vw, vh) = v.last_viewport;
        a.x >= v.sidebar_width() - 1. && a.y >= -1. && b.x <= vw + 1. && b.y <= vh - crate::canvas::STATUS_H + 1.
    })
}

/// The world point under the middle of the view.
fn center(h: &mut Harness) -> (f32, f32) {
    h.read(|v| {
        let (w, hh) = v.last_viewport;
        let c = v.camera.screen_to_world(point(w / 2., hh / 2.));
        (c.x, c.y)
    })
}

/// `newfocus`: a terminal made here takes the focus once it is attached and
/// placed, and the camera stays (it is on screen); so does the next (⌘T);
/// one made behind a maximized terminal doesn't.
#[gpui::test]
fn the_newfocus_scene(cx: &mut TestAppContext) {
    // Step 0: on a project's canvas ("alpha"; making it is the sidebar's
    // test), the minimap off.
    let mut h = Harness::new(cx, Scene::new().project("alpha").show("alpha"));
    h.update(|v, _| v.show_minimap = false);
    assert_eq!(h.canvas_name(), "alpha");

    // Step 1: a shell made left of the middle of the view. What is asked
    // for: a login shell on this computer at that point, on "alpha", from
    // no focus.
    let (cx0, cy0) = center(&mut h);
    let at = point(cx0 - 250., cy0 - 300.);
    h.update(|v, cx| v.create_session(Machine::Local, Some(at), cx));
    let made = h.answer_create("first", "/");
    let Unsent::Create { machine, cwd, pos, project, from, .. } = made else { panic!("{made:?}") };
    assert_eq!((machine, cwd, pos, project, from), (Machine::Local, None, Some(at), Some(region_key("alpha")), None));
    // Started, but neither placed nor attached: nothing yet, and the
    // focus waits for it.
    assert_eq!(h.shown(), Vec::<String>::new());
    assert!(h.read(|v| v.focus_new.is_some()), "waiting to take the focus");
    assert_eq!(h.focused(), None);
    // Its place lands (in "alpha", where it was asked for) and it is
    // attached: drawn there, and it takes the focus; the camera stays.
    let camera = h.read(|v| v.camera);
    assert_eq!(h.answer_place("first"), "alpha");
    assert_eq!(h.shown(), ["first"]);
    let (x, y, _, _) = h.rect("first");
    assert_eq!((x, y), (at.x, at.y));
    assert_eq!(h.focused().as_deref(), Some("first"), "placed and attached: it takes the focus");
    assert!(h.read(|v| v.flight.is_none() && v.camera == camera), "the camera stays: it is on screen");

    // Step 2: ⌘T (what it runs: a shell left of and above the middle, on
    // the focused node's machine) asked from "first": the new one takes the
    // focus from it.
    let first = h.id("first");
    h.update(|v, cx| {
        let (w, hh) = v.last_viewport;
        let c = v.camera.screen_to_world(point(w / 2., hh / 2.));
        let m = v.current_machine();
        v.create_session(m, Some(point(c.x - 300., c.y - 200.)), cx);
    });
    let made = h.answer_create("second", "/");
    assert!(matches!(made, Unsent::Create { from: Some(f), .. } if f == first), "asked from the focused node: {made:?}");
    assert_eq!(h.focused().as_deref(), Some("first"), "not before it is placed");
    h.answer_place("second");
    assert_eq!(h.focused().as_deref(), Some("second"));
    let mut shown = h.shown();
    shown.sort();
    assert_eq!(shown, ["first", "second"]);

    // Step 3: the focused one maximized (⌘↩), then a shell made the
    // palette's way (which doesn't restore): it can't take the keys behind
    // the maximized one, so the focus stays, and so does the maximized view.
    h.keys("cmd-enter");
    assert_eq!(h.maximized().as_deref(), Some("second"));
    let (cx1, cy1) = center(&mut h);
    h.update(|v, cx| v.create_session(Machine::Local, Some(point(cx1 - 300., cy1 - 200.)), cx));
    h.answer_create("third", "/");
    h.answer_place("third");

    // Step 4: three terminals on the canvas; the focus and the maximized
    // view are where they were, and nothing waits to take the focus.
    assert_eq!(h.shown().len(), 3);
    assert_eq!(h.focused().as_deref(), Some("second"));
    assert_eq!(h.maximized().as_deref(), Some("second"));
    assert!(h.read(|v| v.focus_new.is_none()), "the new one gave up the focus, not waiting for it");
    h.update(|v, _| v.restore_maximized());
    assert_eq!(h.maximized(), None);
}

/// The other order of `newfocus`'s race: herdr-core lists the new terminal
/// (no entry yet) before its place lands. It is drawn where it was asked
/// for at once, the focus waits until it is placed, then takes it. On the
/// Inbox.
#[gpui::test]
fn a_new_terminal_listed_before_its_place_lands_takes_the_focus_on_the_inbox(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new());
    let (cx0, cy0) = center(&mut h);
    let at = point(cx0 - 250., cy0 - 300.);
    h.update(|v, cx| v.create_session(Machine::Local, Some(at), cx));
    h.answer_create("first", "/");
    h.listed("first");
    assert_eq!(h.shown(), ["first"]);
    let (x, y, _, _) = h.rect("first");
    assert_eq!((x, y), (at.x, at.y));
    assert_eq!(h.focused(), None, "not before it is placed");
    h.answer_place("first");
    assert_eq!(h.focused().as_deref(), Some("first"));
}

/// The same on a project's canvas: it should be drawn on that canvas and
/// take the focus once placed. It isn't (scan bug 22): the place it was asked
/// for holds it (`pending_pos` sets `hold_until`), so it stays on the Inbox
/// for the hold (`inherit_projects` and `sync_node` leave a held node's
/// project alone), and when its place lands `try_focus_new` finds it not
/// shown and gives the focus up.
#[gpui::test]
#[ignore = "scan bug 22: a new terminal listed before its place lands stays on the Inbox and loses the focus"]
fn a_new_terminal_listed_before_its_place_lands_takes_the_focus_on_a_project(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().project("alpha").show("alpha"));
    let (cx0, cy0) = center(&mut h);
    h.update(|v, cx| v.create_session(Machine::Local, Some(point(cx0 - 250., cy0 - 300.)), cx));
    h.answer_create("first", "/");
    h.listed("first");
    assert_eq!(h.shown(), ["first"], "drawn on the canvas it was made on");
    h.answer_place("first");
    assert_eq!(h.focused().as_deref(), Some("first"), "placed: it takes the focus");
}

/// `attention`: ⌘J visits what needs the user, blocked first (oldest
/// first), then a `done` nobody else has; a parked terminal is skipped;
/// working is not counted. Visiting a `done` marks it seen.
#[gpui::test]
fn the_attention_scene(cx: &mut TestAppContext) {
    let scene = Scene::new()
        .terminal(term("perm").at(0., 0.).running("claude").hook(Hook::Blocked, Some("permission"), Some("Bash: rm -rf build"), NOW - 30 * S))
        .terminal(term("ask").at(900., 0.).running("claude").hook(Hook::Blocked, Some("question"), Some("which schema?"), NOW - 60 * S))
        .terminal(term("fin").at(0., 700.).running("claude").hook(Hook::Done, None, None, NOW - 20 * S))
        .terminal(term("busy").at(900., 700.).running("claude").hook(Hook::Working, None, None, NOW - 10 * S))
        .terminal(term("parked").at(1800., 0.).running("claude").hook(Hook::Blocked, Some("permission"), None, NOW - 90 * S))
        .card(blocked("waiting on legal").pinned_to("parked", 0., -80.));
    let mut h = Harness::new(cx, scene);
    h.attend(NOW);

    // Step 0: everything fits; the chips.
    h.fit_all();
    assert_eq!(chip(&mut h, "perm").as_deref(), Some("needs you · permission"));
    assert_eq!(chip(&mut h, "ask").as_deref(), Some("needs you · question"));
    assert_eq!(chip(&mut h, "fin").as_deref(), Some("done"));
    assert_eq!(chip(&mut h, "busy").as_deref(), Some("working"));
    assert_eq!(chip(&mut h, "parked"), None, "parked: no chip");
    assert_eq!(queue(&mut h), ["ask", "perm", "fin"]);

    // Steps 1-3: ⌘J three times: to each in turn, framed on screen and focused,
    // the status saying which of how many and its message.
    for (k, (name, msg)) in [("ask", ": which schema?"), ("perm", ": Bash: rm -rf build"), ("fin", "")].into_iter().enumerate() {
        let before = h.read(|v| v.camera);
        next_needs_you(&mut h);
        assert_eq!(h.focused().as_deref(), Some(name));
        assert_eq!(h.status(), format!("→ {name} ({} of 3){msg}", k + 1));
        assert!(h.read(|v| v.flight.as_ref().is_some_and(|f| f.from() == before)), "it flies from where the camera was");
        h.land();
        assert!(on_screen(&mut h, name), "{name} is on screen");
    }
    // Visiting the `done` marked it seen: that is a write.
    assert!(h.take_unsent().contains(&Unsent::Seen(addr("fin"))), "fin marked seen");

    // Step 4: the core took it (`bg.seen`): fin is no longer counted, and ⌘J
    // goes round to the first again.
    h.set_label("fin", "bg.seen", &NOW.to_string());
    h.attend(NOW + S);
    assert_eq!(chip(&mut h, "fin"), None, "seen: idle");
    assert_eq!(queue(&mut h), ["ask", "perm"]);
    next_needs_you(&mut h);
    assert_eq!(h.focused().as_deref(), Some("ask"));
    assert_eq!(h.status(), "→ ask (1 of 2): which schema?");
    // Visiting a blocked one writes nothing.
    assert_eq!(h.take_unsent(), []);
}

/// `attn`: an orchestrator and its workers' chips (waiting on them, a
/// `done` it has, one blocked), a `bgr need-user`, the queue, ⌘J, and the
/// resume button.
#[gpui::test]
fn the_attn_scene(cx: &mut TestAppContext) {
    let agent = |name: &str| term(name).running("claude");
    let scene = Scene::new()
        .terminal(agent("orch").at(0., 0.).role("orchestrator").hook(Hook::Done, None, None, NOW - 100 * S))
        .terminal(agent("w1").at(900., 0.).role("worker").child_of("orch").hook(Hook::Working, None, None, NOW - 5 * S))
        .terminal(agent("w2").at(900., 700.).role("worker").child_of("orch").hook(Hook::Done, None, None, NOW - 90 * S))
        .terminal(agent("w3").at(1800., 0.).role("worker").child_of("orch").hook(Hook::Blocked, Some("permission"), Some("Edit schema.sql"), NOW - 40 * S))
        .terminal(agent("solo").at(0., 700.).needs_user("pick a migration", NOW - 10 * S))
        .terminal(term("old").at(1800., 700.).at_prompt().resume_offered(&["claude", "--resume", "abc"]));
    let mut h = Harness::new(cx, scene);
    h.attend(NOW);

    // Step 0: the sidebar shown, everything in view; each terminal's chip.
    h.update(|v, _| v.show_sidebar = true);
    h.fit_all();
    assert_eq!(chip(&mut h, "orch").as_deref(), Some("waiting on 2 workers"), "w1 works and w3 is blocked; w2 ended long ago");
    assert_eq!(chip(&mut h, "w1").as_deref(), Some("working"));
    assert_eq!(chip(&mut h, "w2").as_deref(), Some("done · orch has it"));
    assert_eq!(chip(&mut h, "w3").as_deref(), Some("needs you · permission"));
    assert_eq!(chip(&mut h, "solo").as_deref(), Some("needs you"));
    assert_eq!(chip(&mut h, "old"), None);
    let counted: Vec<bool> = ["orch", "w1", "w2", "w3", "solo"]
        .iter()
        .map(|n| {
            let a = addr(n);
            h.read(|v| v.attn.get(&a).is_some_and(|x| x.needs_user))
        })
        .collect();
    assert_eq!(counted, [false, false, false, true, true], "only w3 and solo need the user");
    assert_eq!(queue(&mut h), ["w3", "solo"]);
    assert_eq!(h.read(|v| v.offered.iter().cloned().collect::<Vec<_>>()), [addr("old")]);

    // Step 1: ⌘J goes to the oldest blocked one.
    next_needs_you(&mut h);
    assert_eq!(h.focused().as_deref(), Some("w3"));
    assert_eq!(h.status(), "→ w3 (1 of 2): Edit schema.sql");

    // Step 2: the resume button on "old" clicked: a write.
    h.update(|v, cx| v.resume(&addr("old"), true, cx));
    assert_eq!(h.take_unsent(), [Unsent::Resume { addr: addr("old"), go: true }]);
    // (Its status, "Resuming in …", is set once the write is sent: not here.)

    // Step 3: the state says it is resumed and the offer is gone.
    h.changes(vec![Change::Restored { terminal: addr("old"), result: Ok(()) }, Change::ResumeWithdrawn { terminal: addr("old") }]);
    assert_eq!(h.status(), "Resumed in t-old");
    assert!(h.read(|v| v.offered.is_empty()), "no resume offered now");
}

/// `mail`: mail from the orchestrator to its workers: an envelope flies
/// from it to each worker on the canvas, and each shows one unread.
#[gpui::test]
fn the_mail_scene(cx: &mut TestAppContext) {
    let scene = Scene::new()
        .terminal(term("orch").at(0., 0.).role("orchestrator"))
        .terminal(term("w1").at(900., 0.).role("worker").child_of("orch"))
        .terminal(term("w2").at(900., 700.).role("worker").child_of("orch"));
    let mut h = Harness::new(cx, scene);

    // Step 0: everything in view.
    h.fit_all();
    let (orch, w1, w2) = (h.id("orch"), h.id("w1"), h.id("w2"));

    // Step 1: `bgr mail role:worker` from the orchestrator, as the state
    // tells it: a message to each worker, and each mailbox's count. Read in
    // the same step: an envelope is drawn for a moment of the wall clock.
    let mail = |to: &str, n: u64| Change::Mail { to: addr(to), from: Some(addr("orch")), n };
    let box_of = |t: &str| Change::Mailbox { terminal: addr(t), unread: 1 };
    let flying = h.update(|v, cx| {
        v.on_changes(vec![mail("w1", 1), mail("w2", 1), box_of("w1"), box_of("w2")], cx);
        v.envelopes.iter().map(|e| (e.from, e.to)).collect::<Vec<_>>()
    });
    assert_eq!(flying, [(Some(orch), w1), (Some(orch), w2)]);
    let unread = h.read(|v| (v.unread.get(&addr("w1")).copied(), v.unread.get(&addr("w2")).copied(), v.unread.get(&addr("orch")).copied()));
    assert_eq!(unread, (Some(1), Some(1), None));

    // From the user (no sender: it flies in from below), and to a terminal
    // not on this canvas (no envelope).
    let flying = h.update(|v, cx| {
        v.envelopes.clear();
        v.on_changes(vec![Change::Mail { to: addr("w1"), from: None, n: 2 }, Change::Mail { to: addr("elsewhere"), from: Some(addr("orch")), n: 1 }], cx);
        v.envelopes.iter().map(|e| (e.from, e.to)).collect::<Vec<_>>()
    });
    assert_eq!(flying, [(None, w1)]);
}

/// `flat`'s "needs you" step: the newest terminal's agent runs `bgr
/// need-user`; the other one keeps the focus, and the needy one shows it
/// and can be dismissed.
#[gpui::test]
fn the_flat_scene_needs_you_step(cx: &mut TestAppContext) {
    let scene = Scene::new().terminal(term("api").at(0., 0.)).terminal(term("shell").at(900., 0.).running("claude"));
    let mut h = Harness::new(cx, scene);
    h.attend(NOW);
    h.fit_all();
    h.click("api");
    assert_eq!(queue(&mut h), Vec::<String>::new());

    h.need_user("shell", "pick a migration", NOW - S);
    h.attend(NOW);
    assert_eq!(h.focused().as_deref(), Some("api"), "the focus stays");
    assert_eq!(chip(&mut h, "shell").as_deref(), Some("needs you"));
    assert_eq!(chip(&mut h, "api"), None);
    let dismissable = h.read(|v| v.attn.get(&addr("shell")).is_some_and(|a| a.needs_user && a.kind.as_deref() == Some("user")));
    assert!(dismissable, "its header offers to dismiss it");
    assert_eq!(queue(&mut h), ["shell"]);
    next_needs_you(&mut h);
    assert_eq!(h.status(), "→ shell (1 of 1): pick a migration");

    // Dismissed (`bgr need-user` taken back: the label cleared): nothing needs you.
    h.set_label("shell", "bg.decl", "");
    h.attend(NOW);
    assert_eq!(chip(&mut h, "shell"), None);
    assert_eq!(queue(&mut h), Vec::<String>::new());
}

/// `wand`'s last steps: with `shell cwd="focused"`, ⌘T starts the shell in
/// the focused terminal's folder; with none focused, or the default, at home.
#[gpui::test]
fn the_wand_scene_new_terminal_in_the_focused_folder(cx: &mut TestAppContext) {
    let scene = Scene::new().terminal(term("a").at(0., 0.).at_prompt().cwd("/usr/share")).terminal(term("b").at(900., 0.).at_prompt().cwd("/tmp"));
    let mut h = Harness::new(cx, scene);
    h.fit_all();
    // What ⌘T runs (it needs herdr-core to be routed as a key).
    let new_terminal = |h: &mut Harness| {
        h.update(|v, cx| {
            let m = v.current_machine();
            v.create_session(m, Some(point(0., 0.)), cx);
        });
        let made = h.take_unsent();
        let [Unsent::Create { machine, cwd, .. }] = &made[..] else { panic!("one terminal asked for: {made:?}") };
        (machine.clone(), cwd.clone())
    };

    // The default (home): no folder asked for, whatever is focused.
    h.click("a");
    assert_eq!(new_terminal(&mut h), (Machine::Local, None));

    // Settings: new shells in the focused terminal's folder.
    h.update(|v, cx| v.set_setting("shell.cwd", Some(battleground_config::Value::Text("focused".into())), cx));
    assert_eq!(crate::settings::get().shell_cwd, battleground_config::ShellCwd::Focused);
    assert_eq!(new_terminal(&mut h), (Machine::Local, Some("/usr/share".into())));
    h.click("b");
    assert_eq!(new_terminal(&mut h), (Machine::Local, Some("/tmp".into())));

    // Nothing focused: home.
    h.keys("escape");
    h.update(|v, _| v.set_focused_node(None));
    assert_eq!(new_terminal(&mut h), (Machine::Local, None));
}
