//! Wire protocol between the Battleground app (and the `bgr` CLI) and
//! `battleground-daemon`.
//!
//! One byte stream (unix socket, or a subprocess's stdio, e.g. over ssh)
//! carries many sessions. Each frame is a big-endian u32 length followed by
//! a postcard-encoded message.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 4;
/// Refuse frames bigger than this (a full-screen snapshot is far smaller).
const MAX_FRAME: u32 = 64 * 1024 * 1024;

pub type SessionId = u64;
pub type CardId = u64;

/// Set in every session's environment: the session's own id.
pub const ENV_SESSION_ID: &str = "BG_SESSION_ID";
/// Set in every session's environment, and read by the daemon and `bgr`:
/// the daemon's unix socket.
pub const ENV_SOCKET: &str = "BATTLEGROUND_SOCKET";
/// Start of the line the daemon types into an agent to say it has mail.
pub const MAIL_NUDGE: &str = "[Battleground] New mail from";

pub fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into());
    home.join(".local/state/battleground")
}

/// `$BATTLEGROUND_SOCKET`, else `~/.local/state/battleground/daemon.sock`.
pub fn socket_path() -> PathBuf {
    std::env::var_os(ENV_SOCKET).map(PathBuf::from).unwrap_or_else(|| state_dir().join("daemon.sock"))
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub id: SessionId,
    /// Human/agent-facing name, e.g. "worker-3". Empty = unnamed.
    pub name: String,
    /// e.g. "orchestrator", "worker". Used for role-addressed mail.
    pub role: Option<String>,
    pub tags: Vec<String>,
    /// Session that spawned this one (e.g. an orchestrator starting a worker).
    pub parent: Option<SessionId>,
    pub command: String,
    /// Title set by the program (OSC 0/2), or empty.
    pub title: String,
    /// Working directory reported by the program (OSC 7), or empty.
    pub pwd: String,
    pub cols: u16,
    pub rows: u16,
    pub alive: bool,
    /// Opaque client data stored with the session (the app keeps node layout here).
    pub meta: String,
    /// Whether the program is working, waiting on the user, or done.
    pub attention: Attention,
    /// Unread messages in this session's mailbox.
    pub unread: u32,
}

pub type MailId = u64;

/// Who a message is for.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Address {
    Session(SessionId),
    Name(String),
    /// Everyone with this role ("all orchestrators").
    Role(String),
    Tag(String),
    /// Everyone (except the sender).
    All,
}

impl std::str::FromStr for Address {
    type Err = String;
    /// `12`, `worker-3`, `role:orchestrator`, `tag:beads`, `all`.
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(if s == "all" || s == "*" {
            Self::All
        } else if let Some(r) = s.strip_prefix("role:") {
            Self::Role(r.into())
        } else if let Some(t) = s.strip_prefix("tag:") {
            Self::Tag(t.into())
        } else if let Ok(id) = s.parse() {
            Self::Session(id)
        } else if s.is_empty() {
            return Err("empty address".into());
        } else {
            Self::Name(s.into())
        })
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    /// Inbox, plus a short nudge typed into the terminal ("you have mail, run
    /// `bgr mail read`") unless the recipient is working with hooks installed
    /// (the hook delivers it). The nudge is held while the recipient is blocked.
    #[default]
    Auto,
    /// Wait in the mailbox for `bgr mail read` (or an agent hook) to pick it up.
    Inbox,
    /// Type it into the recipient's terminal, as if the user had. Held while
    /// the recipient is blocked, so it can't answer a permission prompt.
    Inject,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Mail {
    pub id: MailId,
    pub from: Option<SessionId>,
    /// Sender's name or role, for display ("orch", "session 3", "user").
    pub from_name: String,
    pub to: SessionId,
    /// The address it was sent to (e.g. "role:worker").
    pub address: String,
    pub body: String,
    pub sent_ms: u64,
    pub delivery: Delivery,
    /// Read via the mailbox, or typed into the terminal.
    pub read: bool,
}

/// What an agent is doing, as far as the daemon can tell.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    /// No signal yet (a plain shell, or an agent that hasn't reported).
    #[default]
    Unknown,
    Working,
    /// Waiting on the user: a permission prompt, a question, a dialog.
    Blocked,
    /// Finished its turn and the user hasn't looked yet.
    Done,
    /// At its prompt, nothing pending.
    Idle,
}

impl AgentState {
    /// Should this pull the user over?
    pub fn needs_user(self) -> bool {
        matches!(self, Self::Blocked | Self::Done)
    }
}

impl std::str::FromStr for Delivery {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "inbox" => Ok(Self::Inbox),
            "inject" => Ok(Self::Inject),
            _ => Err(format!("unknown delivery {s:?} (auto, inbox, inject)")),
        }
    }
}

impl std::str::FromStr for AgentState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s {
            "working" | "busy" => Self::Working,
            "blocked" | "waiting" => Self::Blocked,
            "done" => Self::Done,
            "idle" => Self::Idle,
            "unknown" | "clear" => Self::Unknown,
            _ => return Err(format!("unknown state {s:?} (working, blocked, done, idle, unknown)")),
        })
    }
}

/// Where an attention signal came from, weakest first.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    /// Output stopped for a while after a burst.
    OutputIdle,
    /// BEL, or a desktop notification (OSC 9 / 777 / 99).
    Bell,
    /// The window title (Claude Code prefixes a spinner while working, ✳ when idle).
    Title,
    /// Text on screen: a permission prompt or dialog (rules borrowed from herdr).
    Screen,
    /// Program Status Protocol, OSC 7501 (Claude Code 2.1.295+).
    ProgramStatus,
    /// `bgr status`, e.g. from Claude Code hooks.
    Hook,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Attention {
    pub state: AgentState,
    /// For blocked: "permission", "question", "auth", ...
    pub kind: Option<String>,
    /// Short text for the user, e.g. the notification message.
    pub message: Option<String>,
    /// Which signal decided `state`.
    pub signal: Option<Signal>,
    /// Unix ms when `state` last changed.
    pub since_ms: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CardColor {
    /// Blocked / don't touch.
    Red,
    /// Note.
    Yellow,
    /// Done.
    Green,
    Blue,
}

impl std::str::FromStr for CardColor {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s {
            "red" | "blocked" => Self::Red,
            "yellow" | "note" => Self::Yellow,
            "green" | "done" => Self::Green,
            "blue" => Self::Blue,
            _ => return Err(format!("unknown card color {s:?} (red, yellow, green, blue)")),
        })
    }
}

/// A card on the canvas, stored in the daemon so agents can create them and
/// they survive app restarts.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Card {
    pub id: CardId,
    pub text: String,
    pub color: CardColor,
    /// Pinned to this session's node (follows it), or free on the canvas.
    pub session: Option<SessionId>,
    /// Session that created it, if an agent did.
    pub author: Option<SessionId>,
    /// Opaque client data (the app keeps the card's position here).
    pub meta: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct CreateSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cols: u16,
    pub rows: u16,
    pub meta: String,
    pub name: String,
    pub role: Option<String>,
    pub tags: Vec<String>,
    pub parent: Option<SessionId>,
    /// Working directory; the daemon user's home if None.
    pub cwd: Option<String>,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum ClientMsg {
    Hello { version: u32 },
    List,
    Create(CreateSpec),
    /// Start receiving a session: a `Snapshot`, then live `Output`.
    Attach { id: SessionId },
    Detach { id: SessionId },
    Input { id: SessionId, data: Vec<u8> },
    Resize { id: SessionId, cols: u16, rows: u16, cell_width: u16, cell_height: u16 },
    SetMeta { id: SessionId, meta: String },
    /// Change name/role/tags. `role: Some(None)` clears the role.
    Update {
        id: SessionId,
        name: Option<String>,
        role: Option<Option<String>>,
        add_tags: Vec<String>,
        remove_tags: Vec<String>,
    },
    Kill { id: SessionId },
    /// Report an agent's state (what `bgr status` and hooks send).
    SetStatus { id: SessionId, state: AgentState, kind: Option<String>, message: Option<String> },
    /// The user looked at this session: `done` becomes `idle`.
    MarkSeen { id: SessionId },
    SendMail { from: Option<SessionId>, to: Address, body: String, delivery: Delivery },
    /// A session's mail: unread only unless `all`; `mark_read` marks what's returned.
    ReadMail { id: SessionId, all: bool, mark_read: bool },
    /// Receive `SessionChanged` / `SessionRemoved` / `Cards` whenever anything changes.
    Subscribe,
    /// The session's screen as plain text; with `scrollback`, history too.
    ReadScreen { id: SessionId, scrollback: bool },
    ListCards,
    AddCard { text: String, color: CardColor, session: Option<SessionId>, author: Option<SessionId>, meta: String },
    RemoveCard { id: CardId },
    SetCardMeta { id: CardId, meta: String },
    /// Echoed back as `Pong`. Replies are in order, so this also works as a
    /// barrier: once `Pong` arrives, earlier requests have been handled.
    Ping { nonce: u64 },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum DaemonMsg {
    Hello { version: u32, hostname: String },
    Sessions(Vec<SessionInfo>),
    Created { id: SessionId },
    /// VT bytes that recreate the session's current screen when fed to a fresh terminal.
    Snapshot { id: SessionId, cols: u16, rows: u16, data: Vec<u8> },
    Output { id: SessionId, data: Vec<u8> },
    Exited { id: SessionId },
    Error { message: String },
    Pong { nonce: u64 },
    /// To subscribers: a session was created or changed.
    SessionChanged(SessionInfo),
    /// To subscribers: a session is gone.
    SessionRemoved { id: SessionId },
    Screen { id: SessionId, text: String },
    /// All cards. Sent for `ListCards`, and to subscribers on any card change.
    Cards(Vec<Card>),
    CardCreated { id: CardId },
    /// Reply to `SendMail`, and to subscribers (one per recipient) for the canvas.
    MailSent(Vec<Mail>),
    Mail(Vec<Mail>),
}

pub fn write_frame<T: Serialize>(w: &mut impl Write, msg: &T) -> io::Result<()> {
    let body = postcard::to_stdvec(msg).map_err(io::Error::other)?;
    w.write_all(&(body.len() as u32).to_be_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

pub fn read_frame<T: for<'de> Deserialize<'de>>(r: &mut impl Read) -> io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    postcard::from_bytes(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let msg = ClientMsg::Input { id: 7, data: b"ls -la\r".to_vec() };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).unwrap();
        let back: ClientMsg = read_frame(&mut buf.as_slice()).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn update_round_trip() {
        let msg = ClientMsg::Update {
            id: 3,
            name: Some("worker-3".into()),
            role: Some(None),
            add_tags: vec!["beads".into()],
            remove_tags: vec![],
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).unwrap();
        assert_eq!(read_frame::<ClientMsg>(&mut buf.as_slice()).unwrap(), msg);
    }
}
