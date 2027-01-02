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
/// What would have been sent to a program (keys, pastes, query replies,
/// grid sizes) is kept, so a test can read it with [`Offline::take_sent`]
/// and [`Offline::take_resizes`].
#[derive(Default)]
pub struct Offline {
    sent: RefCell<Vec<u8>>,
    resizes: RefCell<Vec<(u16, u16)>>,
}

impl Offline {
    /// The bytes written since the last call.
    pub fn take_sent(&self) -> Vec<u8> {
        std::mem::take(&mut *self.sent.borrow_mut())
    }

    /// The grid sizes sent since the last call.
    pub fn take_resizes(&self) -> Vec<(u16, u16)> {
        std::mem::take(&mut *self.resizes.borrow_mut())
    }
}

impl PtyBackend for Offline {
    fn write(&self, data: &[u8]) {
        self.sent.borrow_mut().extend_from_slice(data);
    }

    fn resize(&self, cols: u16, rows: u16, _pixel_width: u16, _pixel_height: u16) {
        let mut r = self.resizes.borrow_mut();
        // Kept short: `BG_STRESS` runs offline terminals for hours.
        if r.len() >= 64 {
            r.remove(0);
        }
        r.push((cols, rows));
    }
}
