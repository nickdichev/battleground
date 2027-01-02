//! A source's frame: one line of text, a Phoenix v2 array. Any text is a
//! frame or a reason; a frame read encodes to text that reads the same.
#![no_main]

use battleground_source::frame::Frame;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    for line in text.lines() {
        if let Ok(f) = Frame::decode(line) {
            let _ = f.reply();
            assert_eq!(Frame::decode(&f.encode()), Ok(f));
        }
    }
});
