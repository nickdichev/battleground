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

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The transport couldn't start (see [`battleground_transport::Error`]):
    /// its text, and whether retrying is pointless.
    Transport { message: String, permanent: bool },
    /// The far side didn't answer `hello` in time (a command that runs but
    /// doesn't reach a core, a hung network).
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
    /// The local core can't reach this machine right now. For input, nothing
    /// was sent (hc would have dropped it silently).
    MachineUnreachable { machine: String, why: Option<String> },
    /// The machine's hc is older than the minimum: nothing is sent to it.
    /// `hc machine update NAME` fixes it.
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
    /// Anything else herdr-core refused.
    Rpc(RpcError),
    /// The core sent something this client can't read.
    Protocol(String),
}

impl Error {
    /// Map an error reply to a typed error, given what the call was about.
    pub(crate) fn from_rpc(e: RpcError, on: Option<&str>, what: Option<&str>) -> Self {
        let machine = || on.map(String::from).unwrap_or_else(|| "local".into());
        match e.kind.as_str() {
            "unavailable" if on.is_some() => Error::MachineUnreachable { machine: machine(), why: Some(e.message) },
            "machine_unknown" => Error::MachineUnknown { machine: on.map(String::from).unwrap_or_default(), hint: e.hint },
            "not_found" | "finished" => Error::NotFound { what: what.unwrap_or("").into(), message: e.message },
            _ => Error::Rpc(e),
        }
    }

    /// True when this error says the machine is unreachable.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Error::MachineUnreachable { .. })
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
