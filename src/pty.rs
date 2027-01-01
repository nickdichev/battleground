//! Where a terminal's bytes come from and go to.
//!
//! The terminal model (libghostty-vt) only needs "write these bytes" and
//! "the grid is now this size". Output arrives on a channel. That keeps the
//! model the same whether the program runs behind herdr-core or nowhere at
//! all ([`Offline`]).

use std::cell::RefCell;

pub trait PtyBackend {
    fn write(&self, data: &[u8]);
    fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16);
}

/// No program behind the terminal: no child process, no PTY, no core.
/// What would have been sent to a program (keys, pastes, query replies) is
/// kept, so a test can read it with [`Offline::take_sent`]; resizes go nowhere.
#[derive(Default)]
pub struct Offline {
    sent: RefCell<Vec<u8>>,
}

impl Offline {
    /// The bytes written since the last call.
    pub fn take_sent(&self) -> Vec<u8> {
        std::mem::take(&mut *self.sent.borrow_mut())
    }
}

impl PtyBackend for Offline {
    fn write(&self, data: &[u8]) {
        self.sent.borrow_mut().extend_from_slice(data);
    }

    fn resize(&self, _cols: u16, _rows: u16, _pixel_width: u16, _pixel_height: u16) {}
}
