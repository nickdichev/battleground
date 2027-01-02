//! Property tests (plan 5.3): the frame codec and addresses. The bytes come
//! from a child process (`hc connect`) and a machine we do not control, so
//! the reader must answer any bytes with a frame, an error or a clean end:
//! never a panic, never a huge allocation.

use futures_lite::future::block_on;
use proptest::prelude::*;

use crate::addr::{Addr, Machine, id_shaped};
use crate::frame::{self, Frame};

fn read_all(mut bytes: &[u8]) -> (Vec<Frame>, Option<std::io::ErrorKind>) {
    let mut frames = Vec::new();
    loop {
        match block_on(frame::read(&mut bytes)) {
            Ok(Some(f)) => frames.push(f),
            Ok(None) => return (frames, None),
            Err(e) => return (frames, Some(e.kind())),
        }
    }
}

/// A stream that hands out at most `step` bytes per read, as a pipe does.
struct Trickle<'a> {
    rest: &'a [u8],
    step: usize,
}

impl futures_lite::io::AsyncRead for Trickle<'_> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, _: &mut std::task::Context<'_>, buf: &mut [u8]) -> std::task::Poll<std::io::Result<usize>> {
        let n = self.rest.len().min(self.step).min(buf.len());
        buf[..n].copy_from_slice(&self.rest[..n]);
        self.rest = &self.rest[n..];
        std::task::Poll::Ready(Ok(n))
    }
}

fn payload() -> impl Strategy<Value = Vec<u8>> {
    proptest::collection::vec(any::<u8>(), 0..300)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Frames written are the frames read, in order, and the stream then
    /// ends cleanly.
    #[test]
    fn frames_round_trip(frames in proptest::collection::vec((any::<u32>(), any::<u8>(), payload()), 0..8)) {
        let bytes: Vec<u8> = frames.iter().flat_map(|(c, k, p)| frame::encode(*c, *k, p)).collect();
        let (got, end) = read_all(&bytes);
        prop_assert_eq!(end, None);
        let got: Vec<_> = got.into_iter().map(|f| (f.channel, f.kind, f.payload)).collect();
        prop_assert_eq!(got, frames);
    }

    /// However the bytes arrive (one at a time, or in odd pieces), the same
    /// frames are read.
    #[test]
    fn the_size_of_the_reads_does_not_matter(frames in proptest::collection::vec((any::<u32>(), any::<u8>(), payload()), 0..5), step in 1usize..20) {
        let bytes: Vec<u8> = frames.iter().flat_map(|(c, k, p)| frame::encode(*c, *k, p)).collect();
        let mut r = Trickle { rest: &bytes, step };
        let mut got = Vec::new();
        while let Some(f) = block_on(frame::read(&mut r)).unwrap() {
            got.push((f.channel, f.kind, f.payload));
        }
        prop_assert_eq!(got, frames);
    }

    /// A stream cut anywhere inside a frame is an error, at a frame's edge
    /// a clean end: a half frame is never taken for a whole one.
    #[test]
    fn a_cut_frame_is_an_error(c in any::<u32>(), k in any::<u8>(), p in payload(), cut in any::<prop::sample::Index>()) {
        let bytes = frame::encode(c, k, &p);
        let at = cut.index(bytes.len());
        let (got, end) = read_all(&bytes[..at]);
        prop_assert!(got.is_empty());
        if at == 0 {
            prop_assert_eq!(end, None);
        } else {
            prop_assert_eq!(end, Some(std::io::ErrorKind::UnexpectedEof));
        }
    }

    /// Any bytes: no panic, and every frame handed back was read in full
    /// from the input (its payload is no longer than what was there).
    #[test]
    fn any_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..400)) {
        let (frames, _end) = read_all(&bytes);
        let used: usize = frames.iter().map(|f| 9 + f.payload.len()).sum();
        prop_assert!(used <= bytes.len());
    }

    /// A header that promises more than the limit is refused before
    /// anything is allocated for it.
    #[test]
    fn oversized_length_is_refused(len in (64u32 << 20) + 1..=u32::MAX, c in any::<u32>(), k in any::<u8>()) {
        let mut bytes = c.to_le_bytes().to_vec();
        bytes.push(k);
        bytes.extend(len.to_le_bytes());
        let (frames, end) = read_all(&bytes);
        prop_assert!(frames.is_empty());
        prop_assert_eq!(end, Some(std::io::ErrorKind::InvalidData));
    }

    #[test]
    fn credit_and_resize_payloads(c in any::<u32>(), bytes in any::<usize>(), cols in any::<u16>(), rows in any::<u16>()) {
        let (f, _) = read_all(&frame::credit(c, bytes));
        prop_assert_eq!(f[0].payload.clone(), (bytes.min(u32::MAX as usize) as u32).to_le_bytes().to_vec());
        let (f, _) = read_all(&frame::resize(c, cols, rows));
        let p = &f[0].payload;
        prop_assert_eq!((u16::from_le_bytes([p[0], p[1]]), u16::from_le_bytes([p[2], p[3]])), (cols, rows));
    }

    /// `parse` then `to_string` gives the text back, for anything `parse`
    /// takes.
    #[test]
    fn addr_parse_then_display_is_identity(s in "\\PC{0,24}|[a-z0-9/._-]{0,24}") {
        if let Some(a) = Addr::parse(&s) {
            prop_assert_eq!(a.to_string(), s);
        }
    }

    /// `Display` then `parse` gives the address back when no part holds a `/`.
    #[test]
    fn addr_display_then_parse_is_identity(m in proptest::option::of("[a-z0-9._-]{1,12}"), id in "[a-z0-9._-]{1,12}") {
        let a = Addr::on(m.map_or(Machine::Local, Machine::Named), id);
        prop_assert_eq!(Addr::parse(&a.to_string()), Some(a));
    }

    /// A relayed address keeps everything before the last `/` as the machine.
    #[test]
    fn relayed_addr_splits_at_the_last_slash(hops in proptest::collection::vec("[a-z0-9]{1,6}", 1..4), id in "[a-z0-9]{1,6}") {
        let a = Addr::parse(&format!("{}/{id}", hops.join("/"))).unwrap();
        prop_assert_eq!(a.machine, Machine::Named(hops.join("/")));
        prop_assert_eq!(a.id, id);
    }

    /// Ids as herdr-core counts them (a digit 1-9, then 30 symbols) are
    /// id-shaped; anything with another character is not.
    #[test]
    fn counted_ids_are_id_shaped(first in 1u8..=9, rest in "[0-9bcdfghjkmnpqrstvwxyz]{0,12}") {
        let id = format!("t{first}{rest}");
        prop_assert!(id_shaped(&id), "{id}");
    }

    #[test]
    fn id_shaped_is_never_a_path_or_a_vowel(s in "\\PC{0,16}") {
        if id_shaped(&s) {
            prop_assert!(s.starts_with('t') && s[1..].bytes().all(|b| b.is_ascii_digit() || (b.is_ascii_lowercase() && !b"aeilou".contains(&b))), "{s}");
            prop_assert!(Addr::parse(&s).is_some_and(|a| a.machine.is_local()));
        }
    }
}
