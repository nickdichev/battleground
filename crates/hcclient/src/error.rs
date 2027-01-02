//! Everything a call can fail with, typed where a caller would act on it.

use std::fmt;
use std::time::Duration;

use serde_json::Value;

use crate::{Addr, Machine, Version};

/// An error reply from herdr-core, as it sent it (`data.kind` is stable).
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub kind: String,
    pub message: String,
    pub hint: Option<String>,
}

impl RpcError {
    pub(crate) fn from_value(v: &Value) -> Self {
        RpcError {
            kind: v.pointer("/data/kind").and_then(Value::as_str).unwrap_or("error").into(),
            message: v.get("message").and_then(Value::as_str).unwrap_or("?").into(),
            hint: v.pointer("/data/hint").and_then(Value::as_str).map(String::from),
        }
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)?;
        if let Some(h) = &self.hint {
            write!(f, " ({h})")?;
        }
        Ok(())
    }
}

/// Strings in errors (`message`, `why`) can come from another machine's
/// core: strip control characters before printing them to a terminal.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The transport couldn't start (see [`battleground_transport::Error`]):
    /// its text, and whether retrying is pointless.
    Transport { message: String, permanent: bool },
    /// The far side didn't answer `hello` in time (a command that runs but
    /// doesn't reach a core, a hung network), or said hello and then didn't
    /// answer the first `machine.list` within `ping_timeout` (a stuck core).
    /// Nothing was changed: both are reads.
    HelloTimeout(Duration),
    /// The far side answered, but not as a herdr-core we can use.
    Handshake(String),
    /// The local core is older than [`crate::MIN_VERSION`] (or the minimum
    /// in [`crate::Options`]).
    CoreTooOld { version: String, minimum: Version },
    /// The connection to the local core is down (the client is
    /// reconnecting). Nothing was sent.
    NotConnected,
    /// The connection dropped after the request was sent and before its
    /// reply: it may or may not have happened.
    ConnectionLost,
    /// The client was closed.
    Closed,
    /// The local core can't reach this machine right now, and the call was
    /// refused before it went there: it did not happen. For input, nothing
    /// was sent (hc would have dropped it silently).
    MachineUnreachable { machine: String, why: Option<String> },
    /// Input refused because the client's probe finds the machine
    /// [`crate::Link::Silent`] (hc itself still calls it connected): nothing
    /// was sent. Word it as "not answering", not "disconnected".
    MachineSilent { machine: String, for_ms: u64 },
    /// The local core lost its line to this machine while the call was out:
    /// like [`Error::ConnectionLost`], **it may or may not have happened
    /// there**. A write that matters has to be checked once the line is back
    /// (see [`crate::Client::doc_set`]).
    LineLost { machine: String, why: Option<String> },
    /// The machine's hc is older than the minimum, or its version isn't one
    /// ([`crate::Compat::Unknown`]): nothing is sent to it. `hc machine update
    /// NAME` fixes it.
    MachineTooOld { machine: String, version: String, minimum: Version },
    /// The local core has no machine by that name.
    MachineUnknown { machine: String, hint: Option<String> },
    /// `ensure_machine`: that core is already added here under another name.
    AlreadyAdded { machine: String, message: String },
    /// A version-checked document write lost: someone wrote it since you read
    /// it. Read it again and retry.
    Conflict { machine: Machine, name: String, message: String },
    /// No such terminal (or it isn't live, for an attach).
    NotFound { what: String, message: String },
    /// The terminal's stream has ended (it exited, was killed, or was lost).
    Ended { addr: Addr },
    /// Input to a terminal attached with [`crate::AttachOptions::observe`].
    ObserveOnly { addr: Addr },
    /// Anything else herdr-core refused.
    Rpc(RpcError),
    /// The core sent something this client can't read.
    Protocol(String),
}

impl Error {
    /// Map an error reply to a typed error, given what the call was about.
    ///
    /// `sent_usable`: the client believed the machine usable when it sent the
    /// call. An `unavailable` reply then means the line went during the call
    /// (hc also says "during the call"; either sign is enough), so the call
    /// may have happened there.
    pub(crate) fn from_rpc(e: RpcError, on: Option<&str>, what: Option<&str>, sent_usable: bool) -> Self {
        match (e.kind.as_str(), on) {
            ("unavailable", Some(m)) if sent_usable || e.message.contains("during the call") => Error::LineLost { machine: m.into(), why: Some(e.message) },
            ("unavailable", Some(m)) => Error::MachineUnreachable { machine: m.into(), why: Some(e.message) },
            _ => Self::from_rpc_kind(e, on, what),
        }
    }

    fn from_rpc_kind(e: RpcError, on: Option<&str>, what: Option<&str>) -> Self {
        match e.kind.as_str() {
            "machine_unknown" => Error::MachineUnknown { machine: on.map(String::from).unwrap_or_default(), hint: e.hint },
            "not_found" | "finished" => Error::NotFound { what: what.unwrap_or("").into(), message: e.message },
            _ => Error::Rpc(e),
        }
    }

    /// True when this error says the machine is unreachable or silent
    /// (whether or not the call got there).
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Error::MachineUnreachable { .. } | Error::MachineSilent { .. } | Error::LineLost { .. })
    }

    /// True when hc typed nothing because the program's status wasn't the
    /// one asked for when it typed ([`crate::Client::send_text_if`]).
    pub fn is_status_mismatch(&self) -> bool {
        matches!(self, Error::Rpc(e) if e.kind == "status_mismatch")
    }

    /// True when the call may have happened although it failed: the
    /// connection ([`Error::ConnectionLost`]) or the machine's line
    /// ([`Error::LineLost`]) went while it was out.
    pub fn may_have_happened(&self) -> bool {
        matches!(self, Error::ConnectionLost | Error::LineLost { .. })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Transport { message, .. } => f.write_str(message),
            Error::HelloTimeout(d) => write!(f, "no answer from herdr-core within {:.1}s", d.as_secs_f32()),
            Error::Handshake(m) => write!(f, "herdr-core handshake: {m}"),
            Error::CoreTooOld { version, minimum } => {
                write!(f, "herdr-core {version} is too old; Battleground needs {minimum} or newer (hc update)")
            }
            Error::NotConnected => f.write_str("not connected to herdr-core (reconnecting)"),
            Error::ConnectionLost => f.write_str("the connection to herdr-core dropped before it answered"),
            Error::Closed => f.write_str("the client is closed"),
            Error::MachineUnreachable { machine, why } => {
                write!(f, "{machine} is unreachable")?;
                if let Some(w) = why {
                    write!(f, ": {w}")?;
                }
                Ok(())
            }
            Error::MachineSilent { machine, for_ms } => {
                write!(f, "{machine} hasn't answered for {:.1}s", *for_ms as f64 / 1000.0)
            }
            Error::LineLost { machine, why } => {
                write!(f, "the line to {machine} was lost during the call; it may or may not have happened")?;
                if let Some(w) = why {
                    write!(f, " ({w})")?;
                }
                Ok(())
            }
            Error::MachineTooOld { machine, version, minimum } if Version::parse(version).is_none() => {
                write!(f, "{machine} reports no hc version this client can read ({version:?}); Battleground needs {minimum} or newer (hc machine update {machine})")
            }
            Error::MachineTooOld { machine, version, minimum } => {
                write!(f, "{machine} runs hc {version}; Battleground needs {minimum} or newer (hc machine update {machine})")
            }
            Error::MachineUnknown { machine, hint } => {
                write!(f, "no machine {machine:?}")?;
                if let Some(h) = hint {
                    write!(f, " ({h})")?;
                }
                Ok(())
            }
            Error::AlreadyAdded { message, .. } => f.write_str(message),
            Error::Conflict { message, .. } => f.write_str(message),
            Error::NotFound { message, .. } => f.write_str(message),
            Error::Ended { addr } => write!(f, "{addr} has ended"),
            Error::ObserveOnly { addr } => write!(f, "{addr} is attached to watch only"),
            Error::Rpc(e) => write!(f, "{e}"),
            Error::Protocol(m) => write!(f, "protocol: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<battleground_transport::Error> for Error {
    fn from(e: battleground_transport::Error) -> Self {
        Error::Transport { permanent: e.is_permanent(), message: e.to_string() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unavailable(message: &str) -> RpcError {
        RpcError { kind: "unavailable".into(), message: message.into(), hint: None }
    }

    #[test]
    fn a_line_lost_during_a_call_may_have_happened() {
        // Sent while the machine looked usable: hc's wording doesn't matter.
        let e = Error::from_rpc(unavailable("b is unreachable"), Some("b"), None, true);
        assert!(matches!(&e, Error::LineLost { machine, .. } if machine == "b"), "{e:?}");
        assert!(e.may_have_happened() && e.is_unreachable());
        // hc says so although the client thought the line was down.
        let e = Error::from_rpc(unavailable("lost the line to b during the call"), Some("b"), None, false);
        assert!(matches!(e, Error::LineLost { .. }), "{e:?}");
        // Refused before sending.
        let e = Error::from_rpc(unavailable("b is unreachable"), Some("b"), None, false);
        assert!(matches!(&e, Error::MachineUnreachable { .. }) && !e.may_have_happened(), "{e:?}");
        // Not about a machine: hc's own.
        assert!(matches!(Error::from_rpc(unavailable("x"), None, None, true), Error::Rpc(_)));
    }

    #[test]
    fn an_unreadable_version_says_so() {
        let e = Error::MachineTooOld { machine: "c".into(), version: "".into(), minimum: Version(0, 1, 23) };
        assert!(e.to_string().contains("no hc version"), "{e}");
    }
}
