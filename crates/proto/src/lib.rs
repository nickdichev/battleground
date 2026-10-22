//! Wire protocol between the Battleground app (and the `bgr` CLI) and
//! `battleground-daemon`.
//!
//! One byte stream (unix socket, or a subprocess's stdio, e.g. over ssh)
//! carries many sessions. Each frame is a big-endian u32 length followed by
//! a postcard-encoded message.

use std::io::{self, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 3;
/// Refuse frames bigger than this (a full-screen snapshot is far smaller).
const MAX_FRAME: u32 = 64 * 1024 * 1024;

pub type SessionId = u64;
pub type CardId = u64;

/// Set in every session's environment: the session's own id.
pub const ENV_SESSION_ID: &str = "BG_SESSION_ID";
/// Set in every session's environment, and read by the daemon and `bgr`:
/// the daemon's unix socket.
pub const ENV_SOCKET: &str = "BATTLEGROUND_SOCKET";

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
