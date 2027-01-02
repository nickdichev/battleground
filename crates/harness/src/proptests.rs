//! Property tests (plan 5.3): OSC 7577, the frame a hook writes to the
//! terminal. The core is the reader that matters; `decode` is our copy of
//! its rules, so these pin what we write and what a frame may be changed
//! to without being noticed (nothing).

use proptest::prelude::*;

use crate::Resume;
use crate::osc7577::{MAX_FRAME, decode, encode};

const TOKEN: &str = "tok-123";

/// A program the core accepts: an absolute path or a bare name.
fn program() -> impl Strategy<Value = String> {
    prop_oneof!["/[a-z0-9_./-]{1,20}", "[a-zA-Z0-9_][a-zA-Z0-9_.+-]{0,15}"]
}

/// Any text without control characters (the rule for arguments).
fn arg() -> impl Strategy<Value = String> {
    "[^\\p{Cc}]{0,24}"
}

fn resume() -> impl Strategy<Value = Resume> {
    prop_oneof![
        Just(Resume::Clear),
        (program(), proptest::collection::vec(arg(), 0..5), proptest::option::of("/[a-zA-Z0-9 _./-]{0,20}")).prop_map(|(p, rest, cwd)| {
            let mut argv = vec![p];
            argv.extend(rest);
            Resume::Set { argv, cwd }
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// What we encode, the core's rules (our `decode`) read back whole.
    #[test]
    fn encode_then_decode(r in resume(), pid in any::<u32>(), now in 100u64..u64::MAX / 2, skew in 0u64..=60, late in any::<bool>()) {
        let frame = encode(&r, pid, TOKEN, now).unwrap();
        prop_assert!(frame.len() <= MAX_FRAME);
        let at = if late { now + skew } else { now - skew };
        prop_assert_eq!(decode(&frame, TOKEN, at).unwrap(), (pid, r));
    }

    /// Another token, or a clock more than 60 s away, is refused.
    #[test]
    fn wrong_token_or_clock_is_refused(r in resume(), pid in any::<u32>(), now in 1_000u64..u64::MAX / 2, off in 61u64..1_000) {
        let frame = encode(&r, pid, TOKEN, now).unwrap();
        prop_assert!(decode(&frame, "other", now).is_err());
        prop_assert!(decode(&frame, TOKEN, now + off).is_err());
        prop_assert!(decode(&frame, TOKEN, now - off).is_err());
    }

    /// Change any one byte of a frame and it no longer reads: the MAC
    /// covers everything between the opener and itself, and the opener and
    /// terminator are checked.
    #[test]
    fn one_changed_byte_is_never_accepted(r in resume(), pid in any::<u32>(), at in any::<prop::sample::Index>(), to in any::<u8>()) {
        let now = 1_700_000_000;
        let mut frame = encode(&r, pid, TOKEN, now).unwrap();
        let i = at.index(frame.len());
        prop_assume!(frame[i] != to);
        frame[i] = to;
        prop_assert!(decode(&frame, TOKEN, now).is_err(), "byte {i} -> {to:#x}");
    }

    /// Any bytes: an error, never a panic.
    #[test]
    fn decode_any_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
        let _ = decode(&bytes, TOKEN, 1_700_000_000);
        let mut framed = b"\x1b]7577;".to_vec();
        framed.extend(&bytes);
        framed.push(7);
        let _ = decode(&framed, TOKEN, 1_700_000_000);
    }

    /// Any argv and cwd at all (control characters in them too): `encode` says yes and the core's rules
    /// read it back, or says no. It never writes a frame the core would drop.
    #[test]
    fn encode_accepts_only_what_it_can_write(argv in proptest::collection::vec(prop_oneof!["\\PC{0,30}", "[\\x00-\\x1f\\x7f a-z]{0,30}"], 0..70), cwd in proptest::option::of(prop_oneof!["\\PC{0,20}", "[\\x00-\\x1f\\x7f a-z/]{0,20}"])) {
        let r = Resume::Set { argv, cwd };
        let controls = matches!(&r, Resume::Set { argv, .. } if argv.iter().any(|a| a.chars().any(char::is_control)));
        prop_assert!(!(controls && encode(&r, 7, TOKEN, 1_700_000_000).is_ok()), "an argument with a control character was written");
        if let Ok(frame) = encode(&r, 7, TOKEN, 1_700_000_000) {
            prop_assert!(frame.len() <= MAX_FRAME);
            prop_assert_eq!(decode(&frame, TOKEN, 1_700_000_000).unwrap(), (7, r));
        }
    }
}
