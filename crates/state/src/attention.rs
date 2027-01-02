//! Attention: "does this terminal need the user?" A pure function of the
//! terminal's record, its children's and its parent's, when this client
//! first saw each child end, and the time. See `docs/design/state.md`,
//! "Status and attention".

use std::collections::{BTreeMap, BTreeSet};

use battleground_harness::{self as harness, Harness as _, Source, State as HState, Status as HStatus};
use battleground_hcclient::{Addr, Machine, TerminalInfo};

use crate::labels::{self, Decl, Hook};

/// What a node shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Shown {
    /// Not live, or nothing reported.
    #[default]
    Unknown,
    Working,
    /// Its turn ended, but it isn't done: workers or a declared wait still run.
    Waiting,
    /// A prompt, a question, an agent's `need-user`; also an error (kind `error`).
    Blocked,
    Done,
    Idle,
}

impl Shown {
    pub fn as_str(self) -> &'static str {
        match self {
            Shown::Unknown => "unknown",
            Shown::Working => "working",
            Shown::Waiting => "waiting",
            Shown::Blocked => "blocked",
            Shown::Done => "done",
            Shown::Idle => "idle",
        }
    }
}

/// What a waiting terminal waits on.
#[derive(Clone, Debug, PartialEq)]
pub enum WaitingOn {
    Children(Vec<Addr>),
    Declared { what: String, until_ms: u64 },
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Attention {
    pub state: Shown,
    pub kind: Option<String>,
    pub message: Option<String>,
    /// Whose report it came from (none for a declaration-only or no report).
    pub source: Option<Source>,
    pub since_ms: u64,
    /// The badge, ⌘J and the attention list count only this.
    pub needs_user: bool,
    /// A `done` (or error) that its live parent agent has: shown `done · t3
    /// has it`, not counted.
    pub reports_to: Option<Addr>,
    pub waiting_on: Option<WaitingOn>,
    /// Compute again at this time (ms), if nothing else changes first.
    pub recheck_ms: Option<u64>,
}

/// What attention needs to know about one terminal.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Facts {
    pub addr: Option<Addr>,
    pub live: bool,
    pub pid: Option<u64>,
    /// hc's OSC 7501 root status, and `status_ms`.
    pub program: Option<(HStatus, u64)>,
    /// hc says `working` (raw), with `status_ms`.
    pub program_working_since: Option<u64>,
    pub hook: Option<Hook>,
    /// `bg.turn`: host ms when the current turn began.
    pub turn_began: Option<u64>,
    pub seen: Option<u64>,
    pub decl: Option<Decl>,
    pub hc_turn: u64,
    pub reported: bool,
    /// As read here (`t3`, `box/t3`, `<core id>/t3`).
    pub parent: Option<Addr>,
    pub created_ms: u64,
    pub finished_ms: Option<u64>,
    /// Its root and foreground are the same plain shell.
    pub bare_shell: bool,
}

const SHELLS: [&str; 8] = ["sh", "bash", "zsh", "fish", "dash", "ksh", "csh", "tcsh"];

/// How the app starts the host user's own login shell, whatever it is
/// (`sh -c` `exec`s it, so the foreground becomes `<shell> -l`).
pub const LOGIN_SHELL: [&str; 3] = ["/bin/sh", "-c", "exec \"${SHELL:-/bin/sh}\" -l"];

/// The terminal's foreground is a bare shell: `foreground.pid == pid`, its
/// argv is the terminal's own, and its name is a shell (after a leading
/// `-`). hc's OSC 7577 launcher is also a root zsh with that pid, but it has
/// no foreground until it `exec`s, and its argv differs. A terminal started as [`LOGIN_SHELL`]
/// counts `<shell> -l` (what it `exec`s) as its own argv too.
pub fn is_bare_shell(t: &TerminalInfo) -> bool {
    let Some(fg) = &t.foreground else { return false };
    let name = fg.name.strip_prefix('-').unwrap_or(&fg.name);
    let name = name.rsplit('/').next().unwrap_or(name);
    let own = fg.argv == t.argv || (t.argv == LOGIN_SHELL && matches!(fg.argv.as_slice(), [_, l] if l == "-l"));
    t.pid == Some(fg.pid) && own && SHELLS.contains(&name)
}

/// Whether a terminal whose program ended keeps its pane, as "exited", until
/// it is closed: one with a role (`bg.role`) or run by an agent program (its
/// `argv[0]`, or the program in its foreground, is claimed by a specific
/// harness). A plain shell is not: its pane closes when it exits. Decided
/// from the record alone, so it gives the same answer after a restart.
pub fn keeps_pane_when_exited(t: &TerminalInfo) -> bool {
    let specific = |argv: &[String]| argv.first().is_some_and(|p| harness::for_argv(argv).name() != harness::GENERIC.name() && !p.is_empty());
    t.labels.get(labels::ROLE).is_some_and(|r| !r.is_empty())
        || specific(&t.argv)
        || t.foreground.as_ref().is_some_and(|f| harness::for_foreground_program(&f.name, &f.argv).is_some())
}

/// What an ended terminal's pane says: how it ended, with the exit code or
/// signal when hc knows it.
pub fn exit_text(t: &TerminalInfo) -> String {
    match (t.exit_code, t.signal) {
        (Some(c), _) => format!("exited with code {c}"),
        (_, Some(s)) => format!("ended by signal {s}"),
        _ => "exited".to_string(),
    }
}

/// Which signal on `t`'s own record says it is blocked, if any: hc's OSC
/// 7501 status (`blocked` or `error`), or its hook's report for the
/// program running now. Any one is enough, whichever is newer: nothing is
/// typed into a terminal a signal calls blocked, because the typed Enter
/// would answer its dialog. [`crate::State::typing_held`] adds the
/// attention (a `need-user`).
pub fn blocked_signal(t: &TerminalInfo) -> Option<&'static str> {
    if t.status.as_ref().is_some_and(|s| matches!(s.state.as_str(), "blocked" | "error")) {
        return Some("its program says it is blocked");
    }
    if live_hook(t).is_some_and(|h| h.status.state == HState::Blocked) {
        return Some("its hook says it is blocked");
    }
    None
}

/// `t`'s hook report, while its pid is the terminal's (any state).
fn live_hook(t: &TerminalInfo) -> Option<Hook> {
    let hook = t.labels.get(labels::HOOK).filter(|v| !v.is_empty()).and_then(|s| Hook::parse(s))?;
    (hook.pid.is_some() && hook.pid == t.pid).then_some(hook)
}

/// The program running in `t` has hooks that run: its hook's report is
/// for this pid, in any state, whichever of it and the program's own
/// status (OSC 7501) is newer. Its next hook can hand it its mail, and a
/// dialog it opens may show only in a hook, never in that status.
pub fn hook_live(t: &TerminalInfo) -> bool {
    live_hook(t).is_some()
}

impl Facts {
    pub fn of(t: &TerminalInfo) -> Facts {
        let label = |k: &str| t.labels.get(k).filter(|v| !v.is_empty());
        let program = t.status.as_ref().and_then(|s| {
            let status = HStatus::from_program(&s.state, s.kind.as_deref(), Some(&s.msg), Some(&s.title))?;
            Some((status, t.status_ms.unwrap_or(0)))
        });
        Facts {
            addr: Some(t.addr.clone()),
            live: t.is_live(),
            pid: t.pid,
            program_working_since: t.status.as_ref().filter(|s| s.state == "working").map(|_| t.status_ms.unwrap_or(0)),
            program,
            hook: label(labels::HOOK).and_then(|s| Hook::parse(s)),
            turn_began: label(labels::TURN).and_then(|s| labels::ms(s)),
            seen: label(labels::SEEN).and_then(|s| labels::ms(s)),
            decl: label(labels::DECL).and_then(|s| Decl::parse(s)),
            hc_turn: t.turn,
            reported: t.reported,
            parent: t.parent.as_deref().and_then(Addr::parse),
            created_ms: t.created_ms,
            finished_ms: t.finished_ms,
            bare_shell: is_bare_shell(t),
        }
    }

    /// T's report: the hook (only while its pid is the terminal's) or the
    /// program's own, the newer winning, a tie to the hook.
    pub fn report(&self) -> harness::Picked {
        let hook = self.hook.as_ref().filter(|h| h.pid.is_some() && h.pid == self.pid).filter(|h| h.status.state != HState::Unknown);
        harness::pick(hook.map(|h| (&h.status, h.ms)), self.program.as_ref().map(|(s, ms)| (s, *ms)))
    }

    fn report_since(&self) -> u64 {
        let p = self.report();
        match p.source {
            Some(Source::Hook) => self.hook.as_ref().map_or(0, |h| h.ms),
            Some(Source::Program) => self.program.as_ref().map_or(0, |p| p.1),
            None => 0,
        }
    }

    /// A declaration that counts now: its pid is the terminal's, no turn
    /// has begun since, and (a wait) it hasn't run out. `Err(decl)`: a wait
    /// that ran out.
    fn declaration(&self, now: u64) -> Option<Result<&Decl, &Decl>> {
        let d = self.decl.as_ref()?;
        if d.pid.is_none() || d.pid != self.pid {
            return None;
        }
        let turned = self.turn_began.is_some_and(|t| t > d.ms) || (self.reported && (self.hc_turn > d.turn || self.program_working_since.is_some_and(|s| s > d.ms)));
        if turned {
            return None;
        }
        match d.want.as_str() {
            "user" => Some(Ok(d)),
            "wait" => {
                let until = d.until_ms.unwrap_or(d.ms.saturating_add(labels::MAX_WAIT_MS)).min(d.ms.saturating_add(labels::MAX_WAIT_MS));
                Some(if now < until { Ok(d) } else { Err(d) })
            }
            _ => None,
        }
    }
}

/// When `f` ended (`done`, error, or finished), if it did: its time.
pub fn ended_at(f: &Facts) -> Option<u64> {
    World::ended(f)
}

/// What `bgr wait` waits for on a terminal.
#[derive(Clone, Debug, PartialEq)]
pub enum Until {
    /// Until it shows one of these (`--until`).
    States(Vec<Shown>),
    /// The default: until it shows `blocked` or `done`, or a turn that was
    /// running when the wait began, or began after, has ended, whatever it
    /// shows then (`idle` after an interrupted turn, `waiting` on its
    /// workers or a declared wait).
    TurnEnd(TurnEnd),
}

impl Until {
    /// One read of the terminal (`f`: its facts; `None` if it wasn't
    /// read) and its attention `a`: whether the wait is over. Feed it
    /// every read, in order.
    pub fn met(&mut self, f: Option<&Facts>, a: &Attention) -> bool {
        match self {
            Until::States(s) => s.contains(&a.state),
            Until::TurnEnd(t) => f.is_some_and(|f| t.over(f, a)),
        }
    }
}

/// [`Until::TurnEnd`]'s memory: the turn markers of the first read, and
/// whether a read showed `working`. No time is compared with this
/// machine's clock: a report's time is the terminal's machine's, compared
/// only with `bg.turn`, written there too.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct TurnEnd {
    first: Option<Marks>,
    ran: bool,
}

/// What moves when a turn begins or ends.
#[derive(Clone, Debug, PartialEq)]
struct Marks {
    /// hc's count of the program's status leaving `working`.
    hc_turn: u64,
    /// `bg.turn`: a hook saw a turn begin.
    turn_began: Option<u64>,
    /// The time of a `done` report.
    done_ms: Option<u64>,
}

impl Marks {
    fn of(f: &Facts) -> Marks {
        let done = f.report().status.state == HState::Done;
        Marks { hc_turn: f.hc_turn, turn_began: f.turn_began, done_ms: done.then(|| f.report_since()) }
    }
}

impl TurnEnd {
    fn over(&mut self, f: &Facts, a: &Attention) -> bool {
        let now = Marks::of(f);
        let first = self.first.get_or_insert_with(|| now.clone());
        // An ended terminal is `bgr wait`'s own error, not a turn's end.
        if !f.live {
            return false;
        }
        match a.state {
            Shown::Working => {
                self.ran = true;
                false
            }
            Shown::Blocked | Shown::Done => true,
            // A turn ran since the first read: one read showed it, hc
            // counted a `working` that ended, a hook saw one begin and the
            // report shown is newer than that, or a new `done` came
            // (turned into `waiting` or `idle`). A newer `bg.turn` alone
            // is a turn beginning: after an interrupt the hook's `working`
            // isn't rewritten, so hc's older `idle` is still shown.
            _ => {
                let began = now.turn_began > first.turn_began && now.turn_began.is_some_and(|t| f.report_since() > t);
                self.ran || now.hc_turn > first.hc_turn || began || (now.done_ms.is_some() && now.done_ms != first.done_ms)
            }
        }
    }
}

/// The terminals one client can see, for [`attention`].
#[derive(Clone, Debug, Default)]
pub struct World {
    pub terms: BTreeMap<Addr, Facts>,
    /// Machines whose line isn't connected.
    pub down: BTreeSet<Machine>,
    /// When this client first saw a terminal end, by the end's time `e`:
    /// `(e, seen_ms)`. A `once` client leaves it empty and uses `e`.
    pub saw_end: BTreeMap<Addr, (u64, u64)>,
    pub grace_ms: u64,
}

/// At most this many levels of children are followed.
pub const MAX_DEPTH: usize = 16;

impl World {
    pub fn insert(&mut self, f: Facts) {
        if let Some(a) = f.addr.clone() {
            self.terms.insert(a, f);
        }
    }

    pub fn children(&self, t: &Addr) -> impl Iterator<Item = &Facts> {
        self.terms.values().filter(move |c| c.parent.as_ref() == Some(t))
    }

    /// When `c` ended (`done`, error, finished), if it did: its time `e`.
    fn ended(c: &Facts) -> Option<u64> {
        if !c.live {
            return Some(c.finished_ms.unwrap_or(c.created_ms));
        }
        let r = c.report();
        let error = r.status.state == HState::Blocked && r.status.kind.as_deref() == Some("error");
        (r.status.state == HState::Done || error).then(|| c.report_since())
    }

    /// When this client first saw `c` end at `e`.
    fn first_saw(&self, c: &Facts, e: u64) -> u64 {
        c.addr.as_ref().and_then(|a| self.saw_end.get(a)).filter(|(at, _)| *at == e).map_or(e, |(_, seen)| *seen)
    }

    fn live_agent(&self, p: &Addr) -> bool {
        if self.down.contains(&p.machine) {
            return false;
        }
        self.terms.get(p).is_some_and(|f| f.live && f.report().source.is_some() && !f.bare_shell)
    }
}

/// Attention for `t` at `now` (ms). See the module docs; the first rule
/// that matches wins.
pub fn attention(w: &World, t: &Addr, now: u64) -> Attention {
    match w.terms.get(t) {
        Some(f) => of(w, f, now, 0),
        None => Attention::default(),
    }
}

fn of(w: &World, t: &Facts, now: u64, depth: usize) -> Attention {
    let report = t.report();
    let base = Attention { source: report.source, ..Attention::default() };
    // 1. Not live.
    if !t.live {
        return base;
    }
    let since = t.report_since();
    let decl = t.declaration(now);
    // 2. "I need the user".
    if let Some(Ok(d)) = decl.filter(|d| d.is_ok_and(|d| d.want == "user")) {
        return Attention { state: Shown::Blocked, kind: Some("user".into()), message: Some(d.msg.clone()), since_ms: d.ms, needs_user: true, ..base };
    }
    let st = &report.status;
    let error = st.state == HState::Blocked && st.kind.as_deref() == Some("error");
    let with_report = |state: Shown, a: Attention| Attention { state, kind: st.kind.clone(), message: st.message.clone(), since_ms: since, ..a };
    // 3. Blocked on something only the user can answer.
    if st.state == HState::Blocked && !error {
        return Attention { needs_user: true, ..with_report(Shown::Blocked, base) };
    }
    // 4.
    if st.state == HState::Working {
        return with_report(Shown::Working, base);
    }
    // 5. Children hold it.
    let mut ended_children = Vec::new();
    if let Some(me) = &t.addr {
        let mut holding = Vec::new();
        let mut recheck: Option<u64> = None;
        let mut at = |r: u64| recheck = Some(recheck.map_or(r, |x: u64| x.min(r)));
        for c in w.children(me) {
            let Some(ca) = &c.addr else { continue };
            let e = World::ended(c);
            if let Some(e) = e.filter(|&e| e > since) {
                ended_children.push(e);
            }
            if w.down.contains(&ca.machine) || depth + 1 >= MAX_DEPTH {
                continue;
            }
            let ca_att = of(w, c, now, depth + 1);
            let holds = if matches!(ca_att.state, Shown::Working | Shown::Waiting | Shown::Blocked) && !(ca_att.state == Shown::Blocked && ca_att.kind.as_deref() == Some("error"))
            {
                if let Some(r) = ca_att.recheck_ms {
                    at(r);
                }
                true
            } else if c.live && c.report().source.is_none() && !c.reported && now < c.created_ms.saturating_add(w.grace_ms) {
                at(c.created_ms.saturating_add(w.grace_ms));
                true
            } else if let Some(e) = e.filter(|&e| e > since) {
                let seen = w.first_saw(c, e);
                let until = seen.saturating_add(w.grace_ms);
                if now < until {
                    at(until);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if holds {
                holding.push(ca.clone());
            }
        }
        if !error && !holding.is_empty() {
            return Attention { waiting_on: Some(WaitingOn::Children(holding)), recheck_ms: recheck, ..with_report(Shown::Waiting, base) };
        }
    }
    // 6. A declared wait.
    if let Some(Ok(d)) = decl {
        let until = d.until_ms.unwrap_or(d.ms.saturating_add(labels::MAX_WAIT_MS)).min(d.ms.saturating_add(labels::MAX_WAIT_MS));
        return Attention {
            state: Shown::Waiting,
            message: Some(d.msg.clone()),
            since_ms: d.ms,
            waiting_on: Some(WaitingOn::Declared { what: d.msg.clone(), until_ms: until }),
            recheck_ms: Some(until),
            ..base
        };
    }
    // 7. `idle`, unless a child ended after `since`: its `done` went to T
    // (rule 8), so T goes on like a `done` to rules 9 and 10.
    let idle_with_news = st.state == HState::Idle && !ended_children.is_empty();
    match st.state {
        HState::Idle if !idle_with_news => return with_report(Shown::Idle, base),
        HState::Unknown => return base,
        _ => {}
    }
    // 8. (done or error) A live parent agent has it.
    let shown = if error { Shown::Blocked } else { Shown::Done };
    if let Some(p) = t.parent.as_ref().filter(|p| !idle_with_news && w.live_agent(p)) {
        return Attention { reports_to: Some(p.clone()), ..with_report(shown, base) };
    }
    // 9. Seen.
    let d = ended_children.into_iter().fold(since, u64::max);
    if !error && t.seen.is_some_and(|s| s >= d) {
        return Attention { since_ms: d, ..with_report(Shown::Idle, base) };
    }
    // 10. Counted.
    let message = match decl {
        Some(Err(w)) if w.want == "wait" => {
            let until = w.until_ms.unwrap_or(w.ms).min(w.ms.saturating_add(labels::MAX_WAIT_MS));
            Some(format!("waited {} min on {}", until.saturating_sub(w.ms) / 60_000, w.msg))
        }
        _ => st.message.clone(),
    };
    Attention { needs_user: true, since_ms: d, message, ..with_report(shown, base) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: u64 = 60_000;
    const NOW: u64 = 10_000_000;

    fn a(s: &str) -> Addr {
        Addr::parse(s).unwrap()
    }

    /// A live terminal with pid 100 and no report.
    fn term(addr: &str) -> Facts {
        Facts { addr: Some(a(addr)), live: true, pid: Some(100), created_ms: NOW - 10 * GRACE, ..Facts::default() }
    }

    fn hook(f: Facts, state: HState, ms: u64) -> Facts {
        Facts { hook: Some(Hook { status: HStatus::new(state), ms, pid: Some(100) }), ..f }
    }

    fn agent(addr: &str, state: HState, ms: u64) -> Facts {
        hook(term(addr), state, ms)
    }

    fn child(f: Facts, parent: &str) -> Facts {
        Facts { parent: Some(a(parent)), ..f }
    }

    fn world(fs: impl IntoIterator<Item = Facts>) -> World {
        let mut w = World { grace_ms: GRACE, ..World::default() };
        for f in fs {
            w.insert(f);
        }
        w
    }

    fn need_user(f: Facts, why: &str, ms: u64) -> Facts {
        Facts { decl: Some(Decl { want: "user".into(), msg: why.into(), ms, until_ms: None, pid: Some(100), turn: 0 }), ..f }
    }

    fn waiting(f: Facts, what: &str, ms: u64, until: u64) -> Facts {
        Facts { decl: Some(Decl { want: "wait".into(), msg: what.into(), ms, until_ms: Some(until), pid: Some(100), turn: 0 }), ..f }
    }

    // ----- the case table -----

    #[test]
    fn worker_done_orchestrator_alive() {
        let w = world([agent("t1", HState::Working, NOW - 100), child(agent("t2", HState::Done, NOW - 50), "t1")]);
        let worker = attention(&w, &a("t2"), NOW);
        assert_eq!((worker.state, worker.needs_user, worker.reports_to.clone()), (Shown::Done, false, Some(a("t1"))));
        // Its own done is counted after grace, once nothing holds it.
        let w = world([agent("t1", HState::Done, NOW - 80), child(agent("t2", HState::Done, NOW - 50), "t1")]);
        let orch = attention(&w, &a("t1"), NOW);
        assert_eq!(orch.state, Shown::Waiting, "the worker's end is news for grace");
        assert_eq!(orch.recheck_ms, Some(NOW - 50 + GRACE));
        let later = attention(&w, &a("t1"), NOW - 50 + GRACE);
        assert_eq!((later.state, later.needs_user), (Shown::Done, true));
    }

    #[test]
    fn orchestrator_turn_ends_while_workers_work() {
        let w = world([agent("t1", HState::Done, NOW - 100), child(agent("t2", HState::Working, NOW - 500), "t1"), child(agent("t3", HState::Working, NOW - 500), "t1")]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.needs_user), (Shown::Waiting, false));
        assert_eq!(o.waiting_on, Some(WaitingOn::Children(vec![a("t2"), a("t3")])));
    }

    #[test]
    fn parent_exited_or_killed() {
        // An outliving worker's parent is finished: its done is counted.
        let w = world([Facts { live: false, finished_ms: Some(NOW - 9), ..agent("t1", HState::Working, NOW - 100) }, child(agent("t2", HState::Done, NOW - 50), "t1")]);
        let k = attention(&w, &a("t2"), NOW);
        assert_eq!((k.state, k.needs_user, k.reports_to), (Shown::Done, true, None));
        // A die-with-parent helper ended with it: not live, unknown.
        let w = world([Facts { live: false, ..agent("t3", HState::Working, NOW - 9) }]);
        assert_eq!(attention(&w, &a("t3"), NOW).state, Shown::Unknown);
        // A parent that exited into a shell (a bare shell is no agent).
        let w = world([Facts { bare_shell: true, ..agent("t1", HState::Done, NOW - 9) }, child(agent("t2", HState::Done, NOW - 5), "t1")]);
        assert!(attention(&w, &a("t2"), NOW).needs_user);
    }

    #[test]
    fn workers_with_no_hc_parent() {
        let w = world([agent("t1", HState::Done, NOW - 100), agent("t2", HState::Done, NOW - 50)]);
        let k = attention(&w, &a("t2"), NOW);
        assert!(k.needs_user);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Done, "the orchestrator must declare a wait to show waiting");
        let w = world([waiting(agent("t1", HState::Done, NOW - 100), "my workers", NOW - 90, NOW + 1000)]);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Waiting);
    }

    #[test]
    fn parent_on_a_machine_this_viewer_cant_see() {
        // Parent named by a core id this viewer hasn't added: not listed.
        let w = world([child(agent("box/t2", HState::Done, NOW - 50), "0123456789abcdef0123456789abcdef/t1")]);
        assert!(attention(&w, &a("box/t2"), NOW).needs_user);
        // Listed but its machine is down: in doubt, counted.
        let mut w = world([agent("box/t1", HState::Working, NOW - 100), child(agent("box/t2", HState::Done, NOW - 50), "box/t1")]);
        w.down.insert(Machine::named("box"));
        assert!(attention(&w, &a("box/t2"), NOW).needs_user);
    }

    #[test]
    fn worker_blocked_on_an_approval() {
        let w = world([agent("t1", HState::Done, NOW - 100), child(hook(term("t2"), HState::Blocked, NOW - 50), "t1")]);
        let k = attention(&w, &a("t2"), NOW);
        assert_eq!((k.state, k.needs_user), (Shown::Blocked, true), "a parent agent can't approve a prompt on T's screen");
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.needs_user), (Shown::Waiting, false));
    }

    #[test]
    fn all_workers_finished() {
        let w = world([
            agent("t1", HState::Done, NOW - 100),
            child(Facts { live: false, finished_ms: Some(NOW - 30), ..agent("t2", HState::Done, NOW - 60) }, "t1"),
            child(agent("t3", HState::Done, NOW - 40), "t1"),
        ]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!(o.state, Shown::Waiting);
        assert_eq!(o.recheck_ms, Some(NOW - 40 + GRACE));
        let o = attention(&w, &a("t1"), NOW + GRACE);
        assert_eq!((o.state, o.needs_user, o.since_ms), (Shown::Done, true, NOW - 30));
    }

    #[test]
    fn waiting_on_a_script() {
        let w = world([waiting(agent("t1", HState::Done, NOW - 100), "CI run 123", NOW - 90, NOW + 20 * 60_000)]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.needs_user, o.recheck_ms), (Shown::Waiting, false, Some(NOW + 20 * 60_000)));
        assert_eq!(o.waiting_on, Some(WaitingOn::Declared { what: "CI run 123".into(), until_ms: NOW + 20 * 60_000 }));
        // Its next turn ends it.
        let w = world([Facts { turn_began: Some(NOW - 10), ..waiting(agent("t1", HState::Done, NOW - 5), "CI run 123", NOW - 90, NOW + 20 * 60_000) }]);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Done);
    }

    #[test]
    fn needs_the_user_while_workers_run() {
        let w = world([need_user(agent("t1", HState::Working, NOW - 100), "pick a schema", NOW - 50), child(agent("t2", HState::Working, NOW), "t1")]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.kind.as_deref(), o.message.as_deref(), o.needs_user, o.since_ms), (Shown::Blocked, Some("user"), Some("pick a schema"), true, NOW - 50));
    }

    #[test]
    fn a_declared_wait_never_ends() {
        let w = world([waiting(agent("t1", HState::Done, NOW - 3_000_000), "CI run 123", NOW - 2_000_000, NOW - 200_000)]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.needs_user), (Shown::Done, true));
        assert_eq!(o.message.as_deref(), Some("waited 30 min on CI run 123"));
    }

    // ----- the rules, one by one -----

    #[test]
    fn not_live_and_no_report() {
        let w = world([Facts { live: false, ..term("t1") }, term("t2"), agent("t3", HState::Idle, 1)]);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Unknown);
        assert_eq!(attention(&w, &a("t2"), NOW).state, Shown::Unknown);
        assert_eq!(attention(&w, &a("t3"), NOW).state, Shown::Idle);
        assert_eq!(attention(&w, &a("t9"), NOW), Attention::default());
    }

    #[test]
    fn a_hook_from_another_program_doesnt_count() {
        let mut f = agent("t1", HState::Blocked, NOW);
        f.hook.as_mut().unwrap().pid = Some(99);
        let w = world([f]);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Unknown);
    }

    #[test]
    fn the_newer_report_wins() {
        let f = Facts { program: Some((HStatus::new(HState::Done), NOW - 10)), ..agent("t1", HState::Working, NOW - 20) };
        let w = world([f]);
        let att = attention(&w, &a("t1"), NOW);
        assert_eq!((att.state, att.source), (Shown::Done, Some(Source::Program)));
    }

    /// Rule 9's `d`: a child that ends after T was seen counts T again, and
    /// seeing it clears that.
    #[test]
    fn a_late_child_is_cleared_by_seeing_it() {
        let orch = |seen: u64| Facts { seen: Some(seen), ..agent("t1", HState::Done, NOW - 1000) };
        let late = || child(Facts { live: false, finished_ms: Some(NOW - 500), ..agent("t2", HState::Working, NOW - 900) }, "t1");
        let after = NOW + GRACE;
        let w = world([orch(NOW - 1000), late()]);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Waiting, "news on its way for grace");
        let o = attention(&w, &a("t1"), after);
        assert_eq!((o.state, o.needs_user, o.since_ms), (Shown::Done, true, NOW - 500));
        let w = world([orch(NOW - 500), late()]);
        assert_eq!(attention(&w, &a("t1"), after).state, Shown::Idle);
    }

    /// A parent whose program reports `idle` (OSC 7501, a future harness),
    /// and a child that finished after it: the child's `done` went to the
    /// parent (rule 8), so the parent is counted like a `done` (rules 9 and
    /// 10), after grace, until seen. An `idle` with no such child stays idle.
    #[test]
    fn an_idle_parent_with_a_finished_child_is_counted_until_seen() {
        let idle = |seen: Option<u64>| Facts { program: Some((HStatus::new(HState::Idle), NOW - 1000)), seen, ..term("t1") };
        let kid = || child(agent("t2", HState::Done, NOW - 500), "t1");
        let after = NOW + GRACE;
        let w = world([idle(None), kid()]);
        let k = attention(&w, &a("t2"), after);
        assert_eq!((k.needs_user, k.reports_to.clone()), (false, Some(a("t1"))), "the child's done is the parent's");
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Waiting, "news on its way for grace");
        let o = attention(&w, &a("t1"), after);
        assert_eq!((o.state, o.needs_user, o.since_ms), (Shown::Done, true, NOW - 500));
        // Seeing it clears it.
        let w = world([idle(Some(NOW - 500)), kid()]);
        let o = attention(&w, &a("t1"), after);
        assert_eq!((o.state, o.needs_user), (Shown::Idle, false));
        // A child that ended before the parent went idle: idle.
        let w = world([idle(None), child(agent("t2", HState::Done, NOW - 2000), "t1")]);
        assert_eq!(attention(&w, &a("t1"), after).state, Shown::Idle);
        // Its own parent being a live agent doesn't take it: still counted.
        let w = world([agent("t0", HState::Working, NOW), child(idle(None), "t0"), kid()]);
        let o = attention(&w, &a("t1"), after);
        assert_eq!((o.state, o.needs_user, o.reports_to), (Shown::Done, true, None));
    }

    /// The `bgr need-user` call itself may need an approval: approving it
    /// comes before the declaration, so it doesn't end it, for hooks and for
    /// a 7501 program alike. A later approval in the same turn does, for a
    /// 7501 program.
    #[test]
    fn approving_the_need_user_call_doesnt_end_it() {
        // Hooks: blocked (approval), then working again (the call runs), then
        // the declaration is written. bg.turn is older.
        let f = Facts { turn_began: Some(NOW - 900), ..need_user(agent("t1", HState::Working, NOW - 100), "pick", NOW - 50) };
        assert!(attention(&world([f]), &a("t1"), NOW).needs_user);
        // OSC 7501: turn 0 working → blocked (turn 1) → working at NOW-100;
        // written at NOW-50 while working: turn bound 2.
        let p = |turn: u64, since: u64, state: HState| Facts {
            reported: true,
            hc_turn: turn,
            program: Some((HStatus::new(state), since)),
            program_working_since: (state == HState::Working).then_some(since),
            decl: Some(Decl { want: "user".into(), msg: "pick".into(), ms: NOW - 50, until_ms: None, pid: Some(100), turn: 2 }),
            ..term("t1")
        };
        assert!(attention(&world([p(1, NOW - 100, HState::Working)]), &a("t1"), NOW).needs_user);
        // The turn ends (turn 2): still counts.
        assert!(attention(&world([p(2, NOW - 10, HState::Done)]), &a("t1"), NOW).needs_user);
        // A later approval in the same turn: working again after it.
        let later = attention(&world([p(2, NOW - 10, HState::Working)]), &a("t1"), NOW);
        assert_eq!((later.state, later.needs_user), (Shown::Working, false));
        // The next turn (turn 3).
        assert!(!attention(&world([p(3, NOW - 10, HState::Done)]), &a("t1"), NOW).kind.is_some_and(|k| k == "user"));
    }

    /// A host can forge a `parent`: a forged working child keeps an
    /// orchestrator waiting (shown waiting on it), but nothing hides a
    /// `blocked` or a `need-user` of the orchestrator's own.
    #[test]
    fn a_forged_parent() {
        let w = world([agent("t1", HState::Done, NOW - 100), child(agent("box/t9", HState::Working, NOW), "t1")]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!(o.waiting_on, Some(WaitingOn::Children(vec![a("box/t9")])));
        let w = world([hook(term("t1"), HState::Blocked, NOW - 100), child(agent("box/t9", HState::Working, NOW), "t1")]);
        assert!(attention(&w, &a("t1"), NOW).needs_user);
        let w = world([need_user(agent("t1", HState::Done, NOW - 100), "x", NOW - 90), child(agent("box/t9", HState::Working, NOW), "t1")]);
        assert!(attention(&w, &a("t1"), NOW).needs_user);
        // A forged parent on the laptop's agent hides that host's own done.
        let w = world([agent("t1", HState::Working, NOW), child(agent("box/t2", HState::Done, NOW - 5), "t1")]);
        assert!(!attention(&w, &a("box/t2"), NOW).needs_user);
    }

    #[test]
    fn a_starting_child_holds_for_grace_only() {
        let kid = |created: u64| child(Facts { created_ms: created, ..term("t2") }, "t1");
        let w = world([agent("t1", HState::Done, NOW - 100), kid(NOW - 1000)]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.recheck_ms), (Shown::Waiting, Some(NOW - 1000 + GRACE)));
        let w = world([agent("t1", HState::Done, NOW - 100), kid(NOW - 2 * GRACE)]);
        assert_eq!(attention(&w, &a("t1"), NOW).state, Shown::Done, "a dev server stops holding after grace");
    }

    #[test]
    fn an_error_is_counted_and_never_waits() {
        let err = Facts { program: Some((HStatus::from_program("error", None, Some("rate limited"), None).unwrap(), NOW - 10)), ..term("t1") };
        let w = world([err.clone(), child(agent("t2", HState::Working, NOW), "t1")]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.kind.as_deref(), o.needs_user), (Shown::Blocked, Some("error"), true));
        // With a live parent agent it reports to it.
        let w = world([agent("t0", HState::Working, NOW), child(err, "t0")]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.needs_user, o.reports_to), (false, Some(a("t0"))));
    }

    #[test]
    fn children_are_followed_at_most_16_deep_and_cycles_end() {
        let mut fs = vec![agent("t0", HState::Done, NOW - 10)];
        for i in 1..40 {
            fs.push(child(agent(&format!("t{i}"), HState::Done, NOW - 10), &format!("t{}", i - 1)));
        }
        fs.push(child(agent("t40", HState::Working, NOW), "t39"));
        let w = world(fs);
        let _ = attention(&w, &a("t0"), NOW);
        // A cycle (forged): terminates.
        let w = world([child(agent("t1", HState::Done, NOW - 5), "t2"), child(agent("t2", HState::Done, NOW - 5), "t1")]);
        let _ = attention(&w, &a("t1"), NOW);
    }

    #[test]
    fn bare_shells() {
        let mut t = TerminalInfo {
            addr: a("t1"),
            name: None,
            labels: Default::default(),
            argv: vec!["/bin/zsh".into(), "-l".into()],
            cwd: "/".into(),
            state: "live".into(),
            cols: 80,
            rows: 24,
            pid: Some(5),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: Some(battleground_hcclient::Foreground { pid: 5, name: "-zsh".into(), argv: vec!["/bin/zsh".into(), "-l".into()], cwd: "/".into() }),
            exit_code: None,
            signal: None,
            reason: None,
            keep: true,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: serde_json::Value::Null,
        };
        assert!(is_bare_shell(&t));
        // hc's 7577 launcher has no foreground until it `exec`s; a foreground that
        // looks like it (a root zsh, other arguments) is not a bare shell.
        t.foreground.as_mut().unwrap().argv = vec!["/bin/zsh".into(), "-lic".into(), "exec \"$1\" __resume".into()];
        assert!(!is_bare_shell(&t));
        t.foreground.as_mut().unwrap().argv = t.argv.clone();
        t.foreground.as_mut().unwrap().pid = 6;
        assert!(!is_bare_shell(&t), "a program in the shell");
        t.foreground.as_mut().unwrap().pid = 5;
        t.foreground.as_mut().unwrap().name = "claude".into();
        assert!(!is_bare_shell(&t));
        // The app's login-shell wrapper, once it has `exec`ed the user's
        // shell: the foreground is `<shell> -l` with the terminal's pid.
        t.argv = LOGIN_SHELL.iter().map(|s| s.to_string()).collect();
        let fg = t.foreground.as_mut().unwrap();
        (fg.pid, fg.name, fg.argv) = (5, "zsh".into(), vec!["/bin/zsh".into(), "-l".into()]);
        assert!(is_bare_shell(&t));
        // Before it `exec`s (still `sh -c`), the same as its own argv.
        let fg = t.foreground.as_mut().unwrap();
        (fg.name, fg.argv) = ("sh".into(), t.argv.clone());
        assert!(is_bare_shell(&t));
        // Under the wrapper, a shell running a command is not bare.
        let fg = t.foreground.as_mut().unwrap();
        (fg.name, fg.argv) = ("zsh".into(), vec!["/bin/zsh".into(), "-lic".into(), "exec \"$1\" __resume".into()]);
        assert!(!is_bare_shell(&t));
        // Nor is another root's `<shell> -l` foreground.
        t.argv = vec!["/bin/sh".into(), "-c".into(), "something else".into()];
        let fg = t.foreground.as_mut().unwrap();
        fg.argv = vec!["/bin/zsh".into(), "-l".into()];
        assert!(!is_bare_shell(&t));
    }

    fn ended(argv: &[&str], fg: Option<&str>, role: Option<&str>) -> TerminalInfo {
        let mut t = TerminalInfo {
            addr: a("t1"),
            name: None,
            labels: Default::default(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: "/".into(),
            state: "finished".into(),
            cols: 80,
            rows: 24,
            pid: Some(5),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: fg.map(|n| battleground_hcclient::Foreground { pid: 5, name: n.into(), argv: vec![n.into()], cwd: "/".into() }),
            exit_code: None,
            signal: None,
            reason: None,
            keep: true,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: serde_json::Value::Null,
        };
        if let Some(r) = role {
            t.labels.insert(labels::ROLE.into(), r.into());
        }
        t
    }

    #[test]
    fn an_ended_agent_or_role_keeps_its_pane_and_a_plain_shell_does_not() {
        assert!(!keeps_pane_when_exited(&ended(&["/bin/zsh", "-l"], Some("-zsh"), None)));
        assert!(!keeps_pane_when_exited(&ended(&["/bin/sh", "-c", "make"], None, None)));
        assert!(!keeps_pane_when_exited(&ended(&["/bin/zsh"], Some("zsh"), Some(""))));
        assert!(keeps_pane_when_exited(&ended(&["claude", "--model", "x"], None, None)));
        assert!(keeps_pane_when_exited(&ended(&["/nix/store/x/bin/claude"], None, None)));
        assert!(keeps_pane_when_exited(&ended(&["/bin/zsh", "-l"], Some(".claude-wrapped"), None)));
        assert!(keeps_pane_when_exited(&ended(&["/bin/zsh", "-l"], Some("-zsh"), Some("worker"))));
    }

    #[test]
    fn the_exit_text_says_how_it_ended() {
        let mut t = ended(&["claude"], None, None);
        assert_eq!(exit_text(&t), "exited");
        t.exit_code = Some(0);
        assert_eq!(exit_text(&t), "exited with code 0");
        t.exit_code = Some(2);
        assert_eq!(exit_text(&t), "exited with code 2");
        t.exit_code = None;
        t.signal = Some(9);
        assert_eq!(exit_text(&t), "ended by signal 9");
    }

    #[test]
    fn any_signal_that_says_blocked_holds_typing() {
        let mut t = TerminalInfo {
            addr: a("t1"),
            name: None,
            labels: Default::default(),
            argv: vec!["claude".into()],
            cwd: "/".into(),
            state: "live".into(),
            cols: 80,
            rows: 24,
            pid: Some(5),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: None,
            exit_code: None,
            signal: None,
            reason: None,
            keep: true,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: serde_json::Value::Null,
        };
        assert_eq!(blocked_signal(&t), None);
        let hook = |state, pid| Hook { status: HStatus { state, kind: Some("question".into()), message: None }, ms: 1, pid }.to_label();
        // The hook says blocked, although the program's newer status says working.
        t.labels.insert(labels::HOOK.into(), hook(HState::Blocked, Some(5)));
        t.status = Some(battleground_hcclient::Status { state: "working".into(), ..Default::default() });
        t.status_ms = Some(99);
        assert!(blocked_signal(&t).is_some_and(|w| w.contains("hook")));
        // A report of an earlier program (another pid) says nothing.
        t.labels.insert(labels::HOOK.into(), hook(HState::Blocked, Some(4)));
        assert_eq!(blocked_signal(&t), None);
        t.labels.insert(labels::HOOK.into(), hook(HState::Working, Some(5)));
        assert_eq!(blocked_signal(&t), None);
        // The program's own status: blocked, or an error.
        for word in ["blocked", "error"] {
            t.status = Some(battleground_hcclient::Status { state: word.into(), ..Default::default() });
            assert!(blocked_signal(&t).is_some_and(|w| w.contains("program")), "{word}");
        }
    }

    // A `bg.decl` label is outside data: a huge `ms` must not overflow (a panic in a debug build).
    #[test]
    fn declared_wait_with_a_huge_ms_does_not_overflow() {
        // Rule 6: the declared wait is still open.
        let w = world([waiting(agent("t1", HState::Done, 1), "CI", u64::MAX, u64::MAX)]);
        let o = attention(&w, &a("t1"), NOW);
        assert_eq!((o.state, o.recheck_ms), (Shown::Waiting, Some(u64::MAX)));
    }

    #[test]
    fn counted_wait_with_a_huge_ms_does_not_overflow() {
        // Rule 10: the wait ran out, so it is counted. `until_ms` is lower than `ms` here.
        let w =
            world([Facts { decl: Some(Decl { want: "wait".into(), msg: "CI".into(), ms: u64::MAX, until_ms: Some(0), pid: Some(100), turn: 0 }), ..agent("t1", HState::Done, 1) }]);
        let o = attention(&w, &a("t1"), NOW);
        assert!(o.needs_user);
    }

    // ----- `bgr wait`'s default -----

    /// Feed `reads` (one world each, with `t1` in it) to a fresh default
    /// wait: whether each read ends it.
    fn turn_end(reads: &[World]) -> Vec<bool> {
        let mut u = Until::TurnEnd(TurnEnd::default());
        reads.iter().map(|w| u.met(w.terms.get(&a("t1")), &attention(w, &a("t1"), NOW))).collect()
    }

    fn program(f: Facts, state: HState, ms: u64, hc_turn: u64) -> Facts {
        Facts { program: Some((HStatus::new(state), ms)), reported: true, hc_turn, ..f }
    }

    /// The hang reproduced with a real Claude: Esc ends its turn with no
    /// `Stop` hook, so the hook still says `working` while hc's status (the
    /// newer) says `idle`. `--until blocked,done` never ends.
    #[test]
    fn an_interrupted_turn_ends_the_default_wait() {
        let working = world([program(agent("t1", HState::Working, NOW - 500), HState::Working, NOW - 400, 1)]);
        let interrupted = world([program(agent("t1", HState::Working, NOW - 500), HState::Idle, NOW - 10, 2)]);
        assert_eq!(attention(&interrupted, &a("t1"), NOW).state, Shown::Idle);
        assert_eq!(turn_end(&[working.clone(), interrupted.clone()]), [false, true]);
        let mut old = Until::States(vec![Shown::Blocked, Shown::Done]);
        assert!(!old.met(interrupted.terms.get(&a("t1")), &attention(&interrupted, &a("t1"), NOW)));
        // A turn too short for any read to show `working`: hc counted it.
        let before = world([program(agent("t1", HState::Working, NOW - 500), HState::Idle, NOW - 900, 1)]);
        assert_eq!(turn_end(&[before, interrupted]), [false, true]);
    }

    /// The review of 4.4: after an interrupt the hook still says `working`
    /// and hc's newer `idle` is shown. The next prompt's
    /// `UserPromptSubmit` leaves that report alone but moves `bg.turn`; a
    /// turn beginning isn't one ending, until hc says `working` and then
    /// not.
    #[test]
    fn a_turn_beginning_after_an_interrupt_doesnt_end_the_default_wait() {
        let interrupted = |turn_began: u64, st: HState, ms: u64, hc_turn: u64| {
            world([program(Facts { turn_began: Some(turn_began), ..agent("t1", HState::Working, NOW - 900) }, st, ms, hc_turn)])
        };
        let before = interrupted(NOW - 900, HState::Idle, NOW - 800, 2);
        let submitted = interrupted(NOW - 300, HState::Idle, NOW - 800, 2);
        assert_eq!(attention(&submitted, &a("t1"), NOW).state, Shown::Idle);
        let working = interrupted(NOW - 300, HState::Working, NOW - 200, 2);
        let ended = interrupted(NOW - 300, HState::Idle, NOW - 10, 3);
        assert_eq!(turn_end(&[before.clone(), submitted.clone(), working, ended.clone()]), [false, false, false, true]);
        // hc counted it, though no read showed `working`.
        assert_eq!(turn_end(&[before, submitted, ended]), [false, false, true]);
    }

    /// A turn no read showed, known only from hooks (`bgr status working`,
    /// then `idle`): `bg.turn` moved, and the report shown is newer.
    #[test]
    fn a_hook_turn_no_read_showed_ends_the_default_wait() {
        let idle = |turn_began: u64, ms: u64| world([Facts { turn_began: Some(turn_began), ..agent("t1", HState::Idle, ms) }]);
        assert_eq!(turn_end(&[idle(NOW - 900, NOW - 800), idle(NOW - 300, NOW - 10)]), [false, true]);
        // The report from the moment the turn began: that's its start.
        assert_eq!(turn_end(&[idle(NOW - 900, NOW - 800), idle(NOW - 300, NOW - 300)]), [false, false]);
    }

    #[test]
    fn a_turn_that_ends_in_waiting_ends_the_default_wait() {
        let orch = |state: HState, ms: u64| agent("t1", state, ms);
        let worker = child(agent("t2", HState::Working, NOW - 900), "t1");
        let working = world([orch(HState::Working, NOW - 800), worker.clone()]);
        let waiting = world([orch(HState::Done, NOW - 100), worker.clone()]);
        assert_eq!(attention(&waiting, &a("t1"), NOW).state, Shown::Waiting);
        assert_eq!(turn_end(&[working, waiting.clone()]), [false, true]);
        // A turn no read showed: a hook saw it begin, and its `done` is new.
        let earlier = world([Facts { turn_began: Some(NOW - 5000), ..orch(HState::Done, NOW - 4000) }, worker.clone()]);
        let later = world([Facts { turn_began: Some(NOW - 300), ..orch(HState::Done, NOW - 100) }, worker]);
        assert_eq!(turn_end(&[earlier.clone(), later]), [false, true]);
        // Waiting when the wait began, and nothing ran since: not over.
        assert_eq!(turn_end(&[earlier.clone(), earlier]), [false, false]);
    }

    #[test]
    fn the_default_wait_still_ends_on_blocked_or_done() {
        assert_eq!(turn_end(&[world([agent("t1", HState::Done, NOW - 100)])]), [true]);
        assert_eq!(turn_end(&[world([agent("t1", HState::Blocked, NOW - 100)])]), [true]);
        assert_eq!(turn_end(&[world([need_user(agent("t1", HState::Working, NOW - 100), "pick", NOW - 50)])]), [true]);
        // Idle (a `done` seen) before the wait began: nothing ran since.
        let seen = world([Facts { seen: Some(NOW - 100), ..agent("t1", HState::Done, NOW - 100) }]);
        assert_eq!(attention(&seen, &a("t1"), NOW).state, Shown::Idle);
        assert_eq!(turn_end(&[seen.clone(), seen]), [false, false]);
    }

    #[test]
    fn an_ended_terminal_is_not_a_turn_end() {
        let working = world([agent("t1", HState::Working, NOW - 500)]);
        let gone = world([Facts { live: false, finished_ms: Some(NOW - 5), ..agent("t1", HState::Working, NOW - 500) }]);
        assert_eq!(turn_end(&[working, gone]), [false, false]);
        assert!(!Until::TurnEnd(TurnEnd::default()).met(None, &Attention::default()));
    }
}
