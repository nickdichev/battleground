//! One confirm rule. Anything that ends a running program or deletes for
//! good asks first, the same way from the mouse, a key or ⌘K: the menu
//! opens with the row armed ("Click again to …"), a second press on the
//! same thing does it, Esc or a click elsewhere cancels. Anything that can
//! be undone happens at once.
//!
//! [`needs_confirm`] says whether an action asks; [`Confirm`] remembers
//! what is armed. Both are pure, so the rule is tested here rather than
//! through the canvas.

use battleground_hcclient::TerminalInfo;
use battleground_state::attention::is_bare_shell;

/// An action that may ask first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// ⌘W, ×, ⋯ → Close, the selection bar's Close: a terminal ends its
    /// program, a card is archived, a run or opened deploy is put away.
    Close,
    /// A card, workspace or project, deleted for good.
    Delete,
}

/// One thing an action applies to, as far as asking goes.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    /// A terminal and its record (`None`: not read, or its machine can't
    /// be reached).
    Terminal(Option<&'a TerminalInfo>),
    /// A card (Close archives it; restore brings it back).
    Card,
    /// A workspace or project.
    Region,
    /// Anything else: a run, an opened deploy, a widget, a member this
    /// computer can't reach.
    Other,
}

/// Whether `act` on `targets` asks first. The whole decisions table:
///
/// | Action | Asks |
/// |---|---|
/// | Close a live program (an agent, or a program run in a shell) | yes |
/// | Close a plain shell at its prompt ([`is_bare_shell`]) | no |
/// | Close a terminal whose foreground is unknown | yes |
/// | Close an exited terminal | no |
/// | Close (archive) a card, close a run or opened deploy | no |
/// | Close a mixed selection | when any one of them would |
/// | Delete a card, workspace or project for good | always |
///
/// Taking out a todo item and removing a widget can be undone too; they
/// never come here.
pub fn needs_confirm(act: Act, targets: &[Target]) -> bool {
    match act {
        Act::Delete => true,
        Act::Close => targets.iter().any(|t| match t {
            Target::Terminal(Some(t)) => t.is_live() && !is_bare_shell(t),
            Target::Terminal(None) => true,
            Target::Card | Target::Region | Target::Other => false,
        }),
    }
}

/// What is armed: the action and the exact things it applies to.
#[derive(Clone, Debug, PartialEq)]
pub struct Armed<T> {
    pub act: Act,
    pub targets: Vec<T>,
}

/// What a press did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// Armed (or still armed): ask.
    Armed,
    /// The second press on the same thing: do it.
    Confirmed,
}

/// At most one armed action. The first press arms, a second press on the
/// same action and targets confirms, anything else replaces or clears it.
/// `T` is whatever names a target where it is used (a node id, a card, a
/// sidebar row).
#[derive(Clone, Debug)]
pub struct Confirm<T> {
    armed: Option<Armed<T>>,
}

impl<T> Default for Confirm<T> {
    fn default() -> Self {
        Confirm { armed: None }
    }
}

impl<T: PartialEq> Confirm<T> {
    /// Press `act` on `targets`. `held`: a key repeat (holding ⌘W or
    /// Enter), which may arm but never confirms.
    pub fn press(&mut self, act: Act, targets: Vec<T>, held: bool) -> Press {
        if !held && self.is(act, &targets) {
            self.armed = None;
            return Press::Confirmed;
        }
        self.armed = Some(Armed { act, targets });
        Press::Armed
    }

    /// `act` is armed on exactly `targets`.
    pub fn is(&self, act: Act, targets: &[T]) -> bool {
        self.armed.as_ref().is_some_and(|a| a.act == act && a.targets == targets)
    }

    /// `act` is armed, on whatever.
    pub fn is_act(&self, act: Act) -> bool {
        self.armed.as_ref().is_some_and(|a| a.act == act)
    }

    pub fn is_armed(&self) -> bool {
        self.armed.is_some()
    }

    pub fn clear(&mut self) {
        self.armed = None;
    }

    /// Disarm unless what is armed applies to exactly `targets` (some of
    /// them went away, or others came). True if it disarmed.
    pub fn keep_if(&mut self, targets: &[T]) -> bool {
        if self.armed.as_ref().is_some_and(|a| a.targets != targets) {
            self.armed = None;
            return true;
        }
        false
    }

    /// Disarm unless every armed target still passes `here` (one of them
    /// left the list it was armed in). True if it disarmed.
    pub fn keep_while(&mut self, here: impl Fn(&T) -> bool) -> bool {
        if self.armed.as_ref().is_some_and(|a| !a.targets.iter().all(&here)) {
            self.armed = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_hcclient::{Addr, Foreground};

    fn term(state: &str, argv: &[&str], fg: Option<(u64, &str, &[&str])>) -> TerminalInfo {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        TerminalInfo {
            addr: Addr::parse("t1").unwrap(),
            name: None,
            labels: Default::default(),
            argv,
            cwd: "/".into(),
            state: state.into(),
            cols: 80,
            rows: 24,
            pid: Some(5),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: fg.map(|(pid, name, argv)| Foreground { pid, name: name.into(), argv: argv.iter().map(|s| s.to_string()).collect(), cwd: "/".into() }),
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
        }
    }

    const ZSH: &[&str] = &["/bin/zsh", "-l"];

    fn close(t: &TerminalInfo) -> bool {
        needs_confirm(Act::Close, &[Target::Terminal(Some(t))])
    }

    #[test]
    fn a_live_agent_asks() {
        let t = term("live", &["claude"], Some((5, "claude", &["claude"])));
        assert!(close(&t));
    }

    #[test]
    fn a_program_in_a_shell_asks() {
        let t = term("live", ZSH, Some((6, "top", &["top"])));
        assert!(close(&t));
    }

    #[test]
    fn a_bare_shell_closes_at_once() {
        let t = term("live", ZSH, Some((5, "-zsh", ZSH)));
        assert!(!close(&t));
    }

    #[test]
    fn an_unknown_foreground_asks() {
        // A record without a foreground, and no record at all.
        assert!(close(&term("live", ZSH, None)));
        assert!(needs_confirm(Act::Close, &[Target::Terminal(None)]));
    }

    #[test]
    fn an_exited_terminal_closes_at_once() {
        let t = term("finished", &["claude"], Some((5, "claude", &["claude"])));
        assert!(!close(&t));
    }

    #[test]
    fn a_card_archives_at_once_and_deletes_after_asking() {
        assert!(!needs_confirm(Act::Close, &[Target::Card]));
        assert!(needs_confirm(Act::Delete, &[Target::Card]));
        assert!(needs_confirm(Act::Delete, &[Target::Region]));
        // Runs, opened deploys: put away at once.
        assert!(!needs_confirm(Act::Close, &[Target::Other]));
    }

    #[test]
    fn a_mixed_selection_asks_when_any_one_would() {
        let shell = term("live", ZSH, Some((5, "-zsh", ZSH)));
        let agent = term("live", &["claude"], Some((5, "claude", &["claude"])));
        let ended = term("finished", ZSH, None);
        let quiet = [Target::Card, Target::Terminal(Some(&shell)), Target::Terminal(Some(&ended)), Target::Other];
        assert!(!needs_confirm(Act::Close, &quiet));
        let mut busy = quiet.to_vec();
        busy.push(Target::Terminal(Some(&agent)));
        assert!(needs_confirm(Act::Close, &busy));
        assert!(!needs_confirm(Act::Close, &[]));
    }

    #[test]
    fn first_press_arms_and_the_second_on_the_same_thing_confirms() {
        let mut c = Confirm::default();
        assert!(!c.is_armed());
        assert_eq!(c.press(Act::Close, vec![1, 2], false), Press::Armed);
        assert!(c.is(Act::Close, &[1, 2]) && c.is_act(Act::Close));
        assert_eq!(c.press(Act::Close, vec![1, 2], false), Press::Confirmed);
        // Confirming disarms: a third press asks again.
        assert!(!c.is_armed());
        assert_eq!(c.press(Act::Close, vec![1, 2], false), Press::Armed);
    }

    #[test]
    fn anything_else_replaces_it() {
        let mut c = Confirm::default();
        c.press(Act::Close, vec![1], false);
        // Other targets: armed on those instead.
        assert_eq!(c.press(Act::Close, vec![1, 2], false), Press::Armed);
        assert!(c.is(Act::Close, &[1, 2]) && !c.is(Act::Close, &[1]));
        // Another action on the same targets.
        assert_eq!(c.press(Act::Delete, vec![1, 2], false), Press::Armed);
        assert!(c.is_act(Act::Delete) && !c.is_act(Act::Close));
        c.clear();
        assert!(!c.is_armed());
    }

    #[test]
    fn a_key_repeat_never_confirms() {
        let mut c = Confirm::default();
        assert_eq!(c.press(Act::Close, vec![7], true), Press::Armed, "a repeat may arm");
        for _ in 0..5 {
            assert_eq!(c.press(Act::Close, vec![7], true), Press::Armed);
        }
        assert!(c.is(Act::Close, &[7]), "and it stays armed");
        assert_eq!(c.press(Act::Close, vec![7], false), Press::Confirmed);
    }

    #[test]
    fn changed_targets_disarm() {
        let mut c = Confirm::default();
        c.press(Act::Close, vec![1, 2], false);
        assert!(!c.keep_if(&[1, 2]));
        assert!(c.is_armed());
        assert!(c.keep_if(&[1]), "one went away");
        assert!(!c.is_armed());
        assert!(!c.keep_if(&[1]), "nothing armed: nothing to do");
    }

    #[test]
    fn a_target_leaving_disarms() {
        let mut c = Confirm::default();
        c.press(Act::Delete, vec![3], false);
        assert!(!c.keep_while(|t| [3, 4].contains(t)));
        assert!(c.is_armed());
        assert!(c.keep_while(|t| [4].contains(t)), "3 left the list");
        assert!(!c.is_armed());
        // Back in the list it is not armed again: one click only arms.
        assert!(!c.keep_while(|t| [3, 4].contains(t)));
        assert_eq!(c.press(Act::Delete, vec![3], false), Press::Armed);
    }
}
