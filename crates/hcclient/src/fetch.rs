//! Reading a file from a machine. hc has no call for a binary read, so it
//! goes through `machine.exec`: `dd` gives one piece at a time (a whole
//! file could be over what one reply holds), and `cksum` (POSIX, so the
//! same on Linux and macOS) says at the end whether the pieces add up to
//! the file as it is now.

use crate::{Client, Error, Machine};

/// The bytes one [`Client::file_piece`] asks for.
pub const PIECE: usize = 4 << 20;

/// Seconds one piece or checksum may take.
const TIMEOUT_S: u64 = 120;

/// The POSIX `cksum` of bytes fed in pieces: a CRC and the length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cksum {
    crc: u32,
    len: u64,
}

fn step(crc: u32, byte: u8) -> u32 {
    let mut c = crc ^ (u32::from(byte) << 24);
    for _ in 0..8 {
        c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04c1_1db7 } else { c << 1 };
    }
    c
}

impl Cksum {
    pub fn update(&mut self, data: &[u8]) {
        static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
        let table = TABLE.get_or_init(|| std::array::from_fn(|i| step(0, i as u8)));
        for &b in data {
            let i = ((self.crc >> 24) as u8 ^ b) as usize;
            self.crc = (self.crc << 8) ^ table.get(i).copied().unwrap_or(0);
        }
        self.len = self.len.saturating_add(data.len() as u64);
    }

    /// (crc, length), as `cksum` prints them.
    pub fn finish(&self) -> (u32, u64) {
        let (mut crc, mut n) = (self.crc, self.len);
        while n != 0 {
            crc = step(crc, n as u8);
            n >>= 8;
        }
        (!crc, self.len)
    }
}

impl Client {
    /// Piece `n` of the file at `path` on `machine`: [`PIECE`] bytes from
    /// `n * PIECE`, fewer at the file's end, none past it. `path` is passed
    /// to `dd` as one argument, never through a shell. A `dd` that fails
    /// (no such file, no permission) is [`Error::NotFound`] with what it said.
    pub async fn file_piece(&self, machine: &Machine, path: &str, n: u64) -> Result<Vec<u8>, Error> {
        let (from, bs, skip) = (format!("if={path}"), format!("bs={PIECE}"), format!("skip={n}"));
        let out = self.exec(machine, &["dd", &from, &bs, &skip, "count=1"], TIMEOUT_S).await?;
        if out.timed_out {
            return Err(Error::Protocol(format!("reading {path} took over {TIMEOUT_S} s")));
        }
        if out.code != Some(0) {
            return Err(Error::NotFound { what: path.into(), message: said(&out.stderr) });
        }
        if out.stdout.len() > PIECE {
            return Err(Error::Protocol(format!("dd gave {} bytes for a piece of {PIECE}", out.stdout.len())));
        }
        Ok(out.stdout)
    }

    /// `cksum` of the file at `path` on `machine`: (crc, length).
    pub async fn file_cksum(&self, machine: &Machine, path: &str) -> Result<(u32, u64), Error> {
        // From stdin, so a path that starts with `-` is never an option.
        let script = r#"cksum < "$1""#;
        let out = self.exec(machine, &["sh", "-c", script, "sh", path], TIMEOUT_S).await?;
        if out.timed_out {
            return Err(Error::Protocol(format!("the checksum of {path} took over {TIMEOUT_S} s")));
        }
        if out.code != Some(0) {
            return Err(Error::NotFound { what: path.into(), message: said(&out.stderr) });
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        match (words.next().and_then(|w| w.parse().ok()), words.next().and_then(|w| w.parse().ok())) {
            (Some(crc), Some(len)) => Ok((crc, len)),
            _ => Err(Error::Protocol(format!("cksum said {:?}", text.trim()))),
        }
    }
}

/// The last line a failed program wrote (dd and sh name the file and the reason there).
fn said(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr).lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it failed").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cksum_is_the_posix_one() {
        let of = |pieces: &[&[u8]]| {
            let mut c = Cksum::default();
            for p in pieces {
                c.update(p);
            }
            c.finish()
        };
        // What `cksum` prints for nothing and for "123456789".
        assert_eq!(of(&[]), (4294967295, 0));
        assert_eq!(of(&[b"123456789"]), (930766865, 9));
        assert_eq!(of(&[b"1234", b"", b"56789"]), (930766865, 9), "pieces add up");
        assert_ne!(of(&[b"123456780"]).0, 930766865);
    }

    #[test]
    fn the_last_line_is_what_failed() {
        assert_eq!(said(b"dd: /x: No such file or directory\n\n"), "dd: /x: No such file or directory");
        assert_eq!(said(b""), "it failed");
    }
}
