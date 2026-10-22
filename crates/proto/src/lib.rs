//! Wire protocol between the Battleground app and `battleground-daemon`.
//!
//! One byte stream (unix socket, or a subprocess's stdio, e.g. over ssh)
//! carries many sessions. Each frame is a big-endian u32 length followed by
//! a postcard-encoded message.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;
/// Refuse frames bigger than this (a full-screen snapshot is far smaller).
const MAX_FRAME: u32 = 64 * 1024 * 1024;

pub type SessionId = u64;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub id: SessionId,
    pub command: String,
    /// Title set by the program (OSC 0/2), or empty.
    pub title: String,
    pub cols: u16,
    pub rows: u16,
    pub alive: bool,
    /// Opaque client data stored with the session (the app keeps node layout here).
    pub meta: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum ClientMsg {
    Hello { version: u32 },
    List,
    Create { program: String, args: Vec<String>, cols: u16, rows: u16, meta: String },
    /// Start receiving a session: a `Snapshot`, then live `Output`.
    Attach { id: SessionId },
    Detach { id: SessionId },
    Input { id: SessionId, data: Vec<u8> },
    Resize { id: SessionId, cols: u16, rows: u16, cell_width: u16, cell_height: u16 },
    SetMeta { id: SessionId, meta: String },
    Kill { id: SessionId },
    /// Echoed back as `Pong` (latency checks).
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
}
