//! A session's state as a harness reports it.
//!
//! "Done until seen" is not here: that is the state layer's, because it
//! depends on the user, not on the program.

/// Same words as OSC 7501, plus `Unknown` for "nothing reported".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Unknown,
    Working,
    /// Waiting on the user: a permission prompt, a question, an error.
    Blocked,
    /// Finished its turn.
    Done,
    /// At its prompt, nothing pending.
    Idle,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Idle => "idle",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    pub state: State,
    /// For blocked: `permission`, `question`, `auth`, `error`, ...
    pub kind: Option<String>,
    /// Short text for the user.
    pub message: Option<String>,
}

impl Status {
    pub fn new(state: State) -> Self {
        Self { state, kind: None, message: None }
    }

    pub fn blocked(kind: &str, message: impl Into<String>) -> Self {
        Self { state: State::Blocked, kind: Some(kind.into()), message: Some(message.into()) }
    }

    /// herdr-core's root OSC 7501 record (`Terminal.status`: `state`, `kind`,
    /// `msg`, `title`). herdr-core keeps records with an id (subagents,
    /// background tasks) apart, so they never get here. Unknown words: None.
    pub fn from_program(state: &str, kind: Option<&str>, msg: Option<&str>, title: Option<&str>) -> Option<Self> {
        let state_ = match state {
            "working" => State::Working,
            "blocked" | "error" => State::Blocked,
            "done" => State::Done,
            "idle" => State::Idle,
            _ => return None,
        };
        let kind = kind.filter(|k| !k.is_empty()).map(String::from).or_else(|| (state == "error").then(|| "error".into()));
        let message = [msg, title].into_iter().flatten().find(|m| !m.is_empty()).map(String::from);
        Some(Self { state: state_, kind, message })
    }
}

/// Which report won in [`pick`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Hook,
    /// The program's own OSC 7501.
    Program,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Picked {
    pub status: Status,
    /// None when neither side reported.
    pub source: Option<Source>,
}

/// The session's status from its hook report and its program's OSC 7501
/// report, each with the time it was made (ms): **the newer one wins**, a tie
/// goes to the hook.
///
/// This is a deliberate change: the old daemon ranked hook above 7501 whatever
/// the time (`attention.rs:361`). Newest-wins is what the hc translator does
/// (§18) and needs no ranking table. The source is returned because the
/// nudge rule needs it: a nudge is skipped only while a *hook* says the agent
/// is working (`daemon/src/main.rs:404`), since only a hook can hand the mail
/// over. The caller also drops a hook report whose program is gone (herdr-core
/// started a shell in its place), so a stale "working" never outlives Claude.
pub fn pick(hook: Option<(&Status, u64)>, program: Option<(&Status, u64)>) -> Picked {
    let (status, source) = match (hook, program) {
        (Some((h, ht)), Some((p, pt))) => {
            if ht >= pt {
                (h, Source::Hook)
            } else {
                (p, Source::Program)
            }
        }
        (Some((s, _)), None) => (s, Source::Hook),
        (None, Some((s, _))) => (s, Source::Program),
        (None, None) => return Picked::default(),
    };
    Picked { status: status.clone(), source: Some(source) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_words() {
        let s = Status::from_program("blocked", Some("permission"), Some("Bash curl"), None).unwrap();
        assert_eq!(s, Status::blocked("permission", "Bash curl"));
        let e = Status::from_program("error", None, None, Some("rate limited")).unwrap();
        assert_eq!((e.state, e.kind.as_deref(), e.message.as_deref()), (State::Blocked, Some("error"), Some("rate limited")));
        assert_eq!(Status::from_program("done", None, Some(""), None), Some(Status::new(State::Done)));
        assert_eq!(Status::from_program("thinking", None, None, None), None);
    }

    #[test]
    fn newest_report_wins_and_says_whose_it_is() {
        let working = Status::new(State::Working);
        let blocked = Status::blocked("permission", "Allow?");
        let p = pick(Some((&working, 10)), Some((&blocked, 20)));
        assert_eq!((p.status, p.source), (blocked.clone(), Some(Source::Program)));
        let p = pick(Some((&working, 30)), Some((&blocked, 20)));
        assert_eq!((p.status, p.source), (working.clone(), Some(Source::Hook)));
        assert_eq!(pick(Some((&working, 20)), Some((&blocked, 20))).source, Some(Source::Hook));
        let p = pick(None, Some((&blocked, 1)));
        assert_eq!((p.status, p.source), (blocked, Some(Source::Program)));
        let p = pick(None, None);
        assert_eq!((p.status.state, p.source), (State::Unknown, None));
    }
}
