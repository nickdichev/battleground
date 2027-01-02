//! hc's framed mode: after `hello` with `framed: true`, both directions are
//! frames of `channel: u32 LE, kind: u8, len: u32 LE, payload`. Channel 0
//! carries JSON-RPC; `terminal.attach` and `events.subscribe` open others.
//!
//! `fuzz/fuzz_targets/hc_frame.rs` includes this file by `#[path]`, outside the
//! crate: outside its `#[cfg(test)]` module (which the fuzz build does not
//! compile), keep it free of `crate::` and `super::` paths and of any import
//! but `std` and `futures_lite`, or that target stops building (nothing in
//! the workspace builds `fuzz/`).

use futures_lite::io::{AsyncRead, AsyncReadExt as _};

pub const DATA: u8 = 0;
pub const CREDIT: u8 = 1;
pub const CLOSE: u8 = 2;
pub const RESIZE: u8 = 3;
pub const FACTS: u8 = 5;

/// A frame bigger than this is a broken stream, not a message (hc's own
/// limits are 8 MB of data per call).
const MAX_PAYLOAD: usize = 64 << 20;

pub fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(9 + payload.len());
    f.extend_from_slice(&channel.to_le_bytes());
    f.push(kind);
    f.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    f.extend_from_slice(payload);
    f
}

pub fn credit(channel: u32, bytes: usize) -> Vec<u8> {
    encode(channel, CREDIT, &(bytes.min(u32::MAX as usize) as u32).to_le_bytes())
}

pub fn resize(channel: u32, cols: u16, rows: u16) -> Vec<u8> {
    let mut p = cols.to_le_bytes().to_vec();
    p.extend_from_slice(&rows.to_le_bytes());
    encode(channel, RESIZE, &p)
}

pub struct Frame {
    pub channel: u32,
    pub kind: u8,
    pub payload: Vec<u8>,
}

/// The next frame; `None` at a clean EOF between frames.
pub async fn read(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<Frame>> {
    let mut head = [0u8; 9];
    // A clean EOF is one before the first header byte.
    let n = r.read(&mut head).await?;
    if n == 0 {
        return Ok(None);
    }
    r.read_exact(&mut head[n..]).await?;
    let channel = u32::from_le_bytes(head[0..4].try_into().unwrap());
    let kind = head[4];
    let len = u32::from_le_bytes(head[5..9].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("a {len}-byte frame")));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await?;
    Ok(Some(Frame { channel, kind, payload }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mut bytes = encode(7, DATA, b"hi");
        bytes.extend(resize(2, 100, 30));
        bytes.extend(credit(3, 512));
        let mut r = &bytes[..];
        futures_lite::future::block_on(async {
            let f = read(&mut r).await.unwrap().unwrap();
            assert_eq!((f.channel, f.kind, &f.payload[..]), (7, DATA, &b"hi"[..]));
            let f = read(&mut r).await.unwrap().unwrap();
            assert_eq!((f.channel, f.kind, f.payload), (2, RESIZE, vec![100, 0, 30, 0]));
            let f = read(&mut r).await.unwrap().unwrap();
            assert_eq!((f.channel, f.kind, f.payload), (3, CREDIT, 512u32.to_le_bytes().to_vec()));
            assert!(read(&mut r).await.unwrap().is_none());
        });
        // Cut inside a frame: an error, not a clean end.
        let cut = encode(1, DATA, b"abcdef");
        let mut r = &cut[..12];
        assert!(futures_lite::future::block_on(read(&mut r)).is_err());
    }
}
