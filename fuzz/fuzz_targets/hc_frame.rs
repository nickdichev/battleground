//! The reader of `hc connect`'s framed stdout (`crates/hcclient/src/frame.rs`,
//! included by path because the module is private to its crate).
//!
//! Any bytes must end in frames, an error or a clean end, never a panic;
//! and the frames read must be the bytes' own prefix.
#![no_main]

use libfuzzer_sys::fuzz_target;

#[allow(dead_code, reason = "the file is included whole; the target uses `read` and `encode`")]
#[path = "../../crates/hcclient/src/frame.rs"]
mod frame;

fuzz_target!(|data: &[u8]| {
    let mut r = data;
    let mut echoed = Vec::new();
    while let Ok(Some(f)) = futures_lite::future::block_on(frame::read(&mut r)) {
        echoed.extend(frame::encode(f.channel, f.kind, &f.payload));
    }
    assert!(data.starts_with(&echoed), "frames read are not the bytes' prefix");
});
