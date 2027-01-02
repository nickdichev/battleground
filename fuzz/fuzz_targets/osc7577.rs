//! OSC 7577 frames. The first half of the input is read as a frame under a
//! fixed token (the MAC stops nearly everything, so the second half also
//! builds a frame from the input's own words, which then must read back).
#![no_main]

use battleground_harness::{Resume, osc7577};
use libfuzzer_sys::fuzz_target;

const TOKEN: &str = "fuzz-token";
const NOW: u64 = 1_700_000_000;

fuzz_target!(|data: &[u8]| {
    let (raw, words) = data.split_at(data.len() / 2);
    let _ = osc7577::decode(raw, TOKEN, NOW);

    let text = String::from_utf8_lossy(words);
    let mut it = text.split('\0').map(String::from);
    let resume = match it.next().as_deref() {
        Some("clear") => Resume::Clear,
        _ => {
            let cwd = it.next().filter(|c| !c.is_empty());
            Resume::Set { argv: it.collect(), cwd }
        }
    };
    if let Ok(frame) = osc7577::encode(&resume, 7, TOKEN, NOW) {
        assert_eq!(osc7577::decode(&frame, TOKEN, NOW).unwrap(), (7, resume));
    }
});
