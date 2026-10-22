//! One session = one PTY + one libghostty-vt terminal, driven by its own
//! thread (libghostty objects are !Send, so the terminal never leaves it).

use std::io::{Read, Write};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result};
use battleground_proto::{DaemonMsg, SessionId, SessionInfo};
use libghostty_vt::{
    Terminal, TerminalOptions,
    fmt::{Format, Formatter, FormatterOptions},
    render::{CursorVisualStyle, RenderState},
    terminal::{
        ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType,
        PrimaryDeviceAttributes, SecondaryDeviceAttributes, SizeReportSize,
    },
};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::Shared;

pub enum SessionCmd {
    Output(Vec<u8>),
    Eof,
    Attach { client: u64, tx: mpsc::Sender<DaemonMsg> },
    Detach { client: u64 },
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16, cell_width: u16, cell_height: u16 },
    Kill,
}

pub struct SessionHandle {
    pub tx: mpsc::Sender<SessionCmd>,
    pub info: Arc<Mutex<SessionInfo>>,
}

pub fn spawn(
    id: SessionId,
    program: &str,
    args: &[String],
    cols: u16,
    rows: u16,
    meta: String,
    shared: Shared,
) -> Result<SessionHandle> {
    let pair = native_pty_system()
        .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .context("openpty")?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    if let Some(home) = std::env::var_os("HOME") {
        cmd.cwd(home);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "battleground");
    let child = pair.slave.spawn_command(cmd).context("spawn")?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;

    let (tx, rx) = mpsc::channel::<SessionCmd>();
    let out_tx = tx.clone();
    std::thread::Builder::new().name(format!("pty-read-{id}")).spawn(move || {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let _ = out_tx.send(SessionCmd::Eof);
                    break;
                }
                Ok(n) => {
                    if out_tx.send(SessionCmd::Output(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    })?;

    let command = std::iter::once(program.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
    let info = Arc::new(Mutex::new(SessionInfo {
        id,
        command,
        title: String::new(),
        cols,
        rows,
        alive: true,
        meta,
    }));
    let thread_info = info.clone();
    std::thread::Builder::new().name(format!("session-{id}")).spawn(move || {
        if let Err(e) = run(id, rx, writer, pair.master, child, cols, rows, thread_info, shared) {
            eprintln!("session {id}: {e:#}");
        }
    })?;
    Ok(SessionHandle { tx, info })
}

#[allow(clippy::too_many_arguments)]
fn run(
    id: SessionId,
    rx: mpsc::Receiver<SessionCmd>,
    writer: Box<dyn Write + Send>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    cols: u16,
    rows: u16,
    info: Arc<Mutex<SessionInfo>>,
    shared: Shared,
) -> Result<()> {
    let writer = Arc::new(Mutex::new(writer));
    let cell = Arc::new(Mutex::new((8u16, 17u16)));
    let mut term = Terminal::new(TerminalOptions { cols, rows, max_scrollback: 10_000 })?;
    {
        // The daemon answers VT queries itself, so programs get replies even
        // while no app is attached. (Attached apps don't answer for remote sessions.)
        let w = writer.clone();
        let c = cell.clone();
        term.on_pty_write(move |_t, data| {
            let _ = w.lock().unwrap().write_all(data);
        })?
        .on_size(move |t| {
            let (cw, ch) = *c.lock().unwrap();
            Some(SizeReportSize {
                rows: t.rows().unwrap_or(0),
                columns: t.cols().unwrap_or(0),
                cell_width: cw as u32,
                cell_height: ch as u32,
            })
        })?
        .on_device_attributes(|_t| {
            Some(DeviceAttributes {
                primary: PrimaryDeviceAttributes::new(
                    ConformanceLevel::VT220,
                    &[
                        DeviceAttributeFeature::COLUMNS_132,
                        DeviceAttributeFeature::SELECTIVE_ERASE,
                        DeviceAttributeFeature::ANSI_COLOR,
                    ],
                ),
                secondary: SecondaryDeviceAttributes {
                    device_type: DeviceType::VT220,
                    firmware_version: 1,
                    rom_cartridge: 0,
                },
                tertiary: Default::default(),
            })
        })?
        .on_xtversion(|_t| Some("battleground"))?;
    }

    let mut clients: Vec<(u64, mpsc::Sender<DaemonMsg>)> = Vec::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            SessionCmd::Output(data) => {
                term.vt_write(&data);
                if let Ok(t) = term.title() {
                    let mut i = info.lock().unwrap();
                    if i.title != t {
                        i.title = t.to_string();
                    }
                }
                clients.retain(|(_, tx)| tx.send(DaemonMsg::Output { id, data: data.clone() }).is_ok());
            }
            SessionCmd::Eof => {
                info.lock().unwrap().alive = false;
                let _ = child.wait();
                clients.retain(|(_, tx)| tx.send(DaemonMsg::Exited { id }).is_ok());
            }
            SessionCmd::Attach { client, tx } => {
                // Snapshot and subsequent output are sent from this thread, in order,
                // so the client never misses or duplicates bytes.
                let data = snapshot(&term).unwrap_or_default();
                let (cols, rows) = (term.cols().unwrap_or(cols), term.rows().unwrap_or(rows));
                let alive = info.lock().unwrap().alive;
                if tx.send(DaemonMsg::Snapshot { id, cols, rows, data }).is_ok() {
                    if !alive {
                        let _ = tx.send(DaemonMsg::Exited { id });
                    }
                    clients.retain(|(c, _)| *c != client);
                    clients.push((client, tx));
                }
            }
            SessionCmd::Detach { client } => clients.retain(|(c, _)| *c != client),
            SessionCmd::Input(data) => {
                let _ = writer.lock().unwrap().write_all(&data);
            }
            SessionCmd::Resize { cols, rows, cell_width, cell_height } => {
                *cell.lock().unwrap() = (cell_width.max(1), cell_height.max(1));
                let _ = term.resize(cols, rows, cell_width as u32, cell_height as u32);
                let _ = master.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: cols.saturating_mul(cell_width),
                    pixel_height: rows.saturating_mul(cell_height),
                });
                let mut i = info.lock().unwrap();
                i.cols = cols;
                i.rows = rows;
            }
            SessionCmd::Kill => {
                let _ = child.kill();
                break;
            }
        }
    }
    shared.lock().unwrap().sessions.remove(&id);
    Ok(())
}

/// VT bytes that rebuild this terminal's screen, cursor, modes and colors.
pub fn snapshot(term: &Terminal<'_, '_>) -> Result<Vec<u8>> {
    let opts = FormatterOptions::new()
        .with_format(Format::Vt)
        .with_unwrap(false)
        .with_trim(false)
        .with_palette(true)
        .with_modes(true)
        .with_scrolling_region(true)
        // Tabstops are emitted after the cursor position and moving to each
        // stop leaves the cursor at the last one. Default 8-column stops are
        // almost always what's in use, so skip them.
        .with_tabstops(false)
        .with_pwd(true)
        .with_keyboard(true)
        .with_cursor(true)
        .with_style(true)
        .with_hyperlink(true)
        .with_protection(true)
        .with_kitty_keyboard(true)
        .with_charsets(true);
    let mut f = Formatter::new(term, opts)?;
    let mut out = f.format_alloc(None)?.to_vec();

    // State the formatter doesn't carry.
    if let Ok(title) = term.title()
        && !title.is_empty()
    {
        out.extend_from_slice(format!("\x1b]2;{title}\x1b\\").as_bytes());
    }
    let mut rs = RenderState::new()?;
    let snap = rs.update(term)?;
    let shape = match snap.cursor_visual_style()? {
        CursorVisualStyle::Underline => 4,
        CursorVisualStyle::Bar => 6,
        _ => 2,
    } - u8::from(snap.cursor_blinking()?);
    out.extend_from_slice(format!("\x1b[{shape} q").as_bytes());
    // Cursor position last, so nothing above can move it.
    out.extend_from_slice(format!("\x1b[{};{}H", term.cursor_y()? + 1, term.cursor_x()? + 1).as_bytes());
    Ok(out)
}

