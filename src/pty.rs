//! Where a terminal's bytes come from and go to.
//!
//! The terminal model (libghostty-vt) only needs "write these bytes" and
//! "the grid is now this size". Output arrives on a channel. That keeps the
//! model the same whether the shell runs locally or behind herdr-core.

use std::cell::RefCell;
use std::io::{Read, Write};

use anyhow::{Context as _, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Environment variables that describe the terminal that launched the app.
/// Programs run inside Battleground, not inside that terminal, so these are
/// removed (or blanked): otherwise a program like terminal-browser would
/// think it's in herdr or Ghostty and try to split *their* panes.
pub fn is_outer_terminal_var(name: &str) -> bool {
    const PREFIXES: &[&str] = &["HERDR_", "GHOSTTY_", "KITTY_", "WEZTERM_", "CMUX_", "SUPACODE_", "ITERM_", "TMUX", "VSCODE_", "ZELLIJ"];
    const NAMES: &[&str] = &["TERM_PROGRAM_VERSION", "TERMINFO", "LC_TERMINAL", "LC_TERMINAL_VERSION", "STY", "WINDOWID", "TERM_SESSION_ID"];
    NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

pub trait PtyBackend {
    fn write(&self, data: &[u8]);
    fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16);
}

/// A shell running in a PTY on this machine.
pub struct LocalPty {
    writer: RefCell<Box<dyn Write + Send>>,
    master: Box<dyn MasterPty + Send>,
    _child: Box<dyn Child + Send + Sync>,
}

impl LocalPty {
    /// Spawn `program args...`. Returns the PTY and a channel of its output
    /// (an empty chunk means the child exited).
    pub fn spawn(
        program: &str,
        args: &[&str],
        cols: u16,
        rows: u16,
    ) -> Result<(Self, async_channel::Receiver<Vec<u8>>)> {
        let pair = native_pty_system()
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .context("openpty")?;

        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        for (k, _) in std::env::vars_os() {
            if k.to_str().is_some_and(is_outer_terminal_var) {
                cmd.env_remove(k);
            }
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "battleground");
        let child = pair.slave.spawn_command(cmd).context("spawn")?;
        drop(pair.slave);

        let reader = pair.master.try_clone_reader().context("pty reader")?;
        let writer = pair.master.take_writer().context("pty writer")?;
        let rx = spawn_reader(reader)?;
        Ok((Self { writer: RefCell::new(writer), master: pair.master, _child: child }, rx))
    }
}

/// Read a blocking stream on a background thread and forward chunks to a channel.
/// Sends an empty chunk on EOF or error.
pub fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
) -> Result<async_channel::Receiver<Vec<u8>>> {
    let (tx, rx) = async_channel::unbounded::<Vec<u8>>();
    std::thread::Builder::new().name("pty-reader".into()).spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = tx.send_blocking(Vec::new());
                    break;
                }
                Ok(n) => {
                    if tx.send_blocking(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    })?;
    Ok(rx)
}

impl PtyBackend for LocalPty {
    fn write(&self, data: &[u8]) {
        if std::env::var_os("BG_DEBUG_PTY").is_some() {
            eprintln!("pty write: {:?}", String::from_utf8_lossy(data));
        }
        let _ = self.writer.borrow_mut().write_all(data);
    }

    fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) {
        let _ = self.master.resize(PtySize { rows, cols, pixel_width, pixel_height });
    }
}
