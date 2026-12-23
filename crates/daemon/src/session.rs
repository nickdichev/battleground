//! One session = one PTY + one libghostty-vt terminal, driven by its own
//! thread (libghostty objects are !Send, so the terminal never leaves it).

use std::io::{Read, Write};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use battleground_proto::{AgentState, CreateSpec, DaemonMsg, ENV_SESSION_ID, ENV_SOCKET, SessionId, SessionInfo, socket_path};
use libghostty_vt::{
    Terminal,
    effect::{
        ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType, OnDeviceAttributes, OnPtyWrite, OnSize,
        OnXtversion, PrimaryDeviceAttributes, SecondaryDeviceAttributes,
    },
    fmt::{Extras, Format, Formatter},
    mode::{Kind, Mode},
    render::{CellIterator, RenderState, RowIterator},
    report::SizeReportSize,
    terminal::CursorStyle,
};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::Shared;
use crate::attention::{self, ScanEvent, Scanner, Tracker};

pub enum SessionCmd {
    Output(Vec<u8>),
    Eof,
    Attach { client: u64, tx: mpsc::Sender<DaemonMsg> },
    Detach { client: u64 },
    Input(Vec<u8>),
    Resize { cols: u16, rows: u16, cell_width: u16, cell_height: u16 },
    Kill,
    ReadScreen { scrollback: bool, reply: mpsc::Sender<DaemonMsg> },
    SetStatus { state: AgentState, kind: Option<String>, message: Option<String> },
    MarkSeen,
    /// Type a message in as if the user had (mail delivery).
    Inject { mail: Option<u64>, text: String },
}

pub struct SessionHandle {
    pub tx: mpsc::Sender<SessionCmd>,
    pub info: Arc<Mutex<SessionInfo>>,
}

pub fn spawn(id: SessionId, spec: CreateSpec, shared: Shared) -> Result<SessionHandle> {
    let CreateSpec { program, args, cols, rows, meta, name, role, tags, parent, cwd, env } = spec;
    let pair = native_pty_system()
        .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .context("openpty")?;
    let mut cmd = CommandBuilder::new(&program);
    cmd.args(&args);
    match cwd {
        Some(dir) => cmd.cwd(dir),
        None => {
            if let Some(home) = std::env::var_os("HOME") {
                cmd.cwd(home);
            }
        }
    }
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(battleground_proto::is_outer_terminal_var) {
            cmd.env_remove(k);
        }
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "battleground");
    // So agents (and their hooks) can run `bgr` against this daemon, as themselves.
    cmd.env(ENV_SESSION_ID, id.to_string());
    let sock = socket_path();
    let sock = std::fs::canonicalize(&sock).unwrap_or(sock);
    cmd.env(ENV_SOCKET, sock);
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        // `bgr` is built next to battleground-daemon.
        let path = std::env::var("PATH").unwrap_or_default();
        cmd.env("PATH", format!("{}:{path}", dir.display()));
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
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

    let command = std::iter::once(program.clone()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
    let info = Arc::new(Mutex::new(SessionInfo {
        id,
        name,
        role: role.filter(|r| !r.is_empty()),
        tags,
        parent,
        command,
        title: String::new(),
        pwd: String::new(),
        cols,
        rows,
        alive: true,
        meta,
        attention: Default::default(),
        unread: 0,
    }));
    let thread_info = info.clone();
    std::thread::Builder::new().name(format!("session-{id}")).spawn(move || {
        if let Err(e) = run(id, rx, writer, pair.master, child, cols, rows, thread_info, shared) {
            eprintln!("session {id}: {e:#}");
        }
    })?;
    Ok(SessionHandle { tx, info })
}

/// Bytes of Kitty images a session may hold.
const KITTY_STORAGE: u64 = 128 * 1024 * 1024;

/// Answers the VT queries a program sends (see `run`).
struct QueryReplies {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    cell: Arc<Mutex<(u16, u16)>>,
}

impl OnPtyWrite for QueryReplies {
    fn on_pty_write<'t>(&mut self, _t: &'t Terminal<'_>, data: &'t [u8]) {
        let _ = self.writer.lock().unwrap().write_all(data);
    }
}

impl OnSize for QueryReplies {
    fn on_size(&mut self, t: &Terminal<'_>) -> Option<SizeReportSize> {
        let (cw, ch) = *self.cell.lock().unwrap();
        Some(SizeReportSize {
            rows: t.rows().unwrap_or(0),
            columns: t.cols().unwrap_or(0),
            cell_width: cw as u32,
            cell_height: ch as u32,
        })
    }
}

impl OnDeviceAttributes for QueryReplies {
    fn on_device_attributes(&mut self, _t: &Terminal<'_>) -> Option<DeviceAttributes> {
        Some(DeviceAttributes {
            primary: PrimaryDeviceAttributes::new(
                ConformanceLevel::VT220,
                &[DeviceAttributeFeature::COLUMNS_132, DeviceAttributeFeature::SELECTIVE_ERASE, DeviceAttributeFeature::ANSI_COLOR],
            ),
            secondary: SecondaryDeviceAttributes { device_type: DeviceType::VT220, firmware_version: 1, rom_cartridge: 0 },
            tertiary: Default::default(),
        })
    }
}

impl OnXtversion for QueryReplies {
    fn on_xtversion<'t>(&mut self, _t: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(b"battleground")
    }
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
    let mut term = Terminal::new(cols, rows)?;
    term.set_scrollback_max_lines(battleground_config::load().config.scrollback)?;
    {
        // The daemon answers VT queries itself, so programs get replies even
        // while no app is attached. (Attached apps don't answer for remote sessions.)
        term.register_effects(QueryReplies { writer: writer.clone(), cell: cell.clone() })?
            .with_on_pty_write()?
            .with_on_size()?
            .with_on_device_attributes()?
            .with_on_xtversion()?;
    }
    // Kitty graphics: on, so image queries (`a=q`) get "OK" and programs like
    // terminal-browser draw. The app keeps its own copy of the images to render.
    let _ = term.resize(cols, rows, 8, 17);
    let _ = term.set_kitty_image_storage_limit(KITTY_STORAGE);
    if std::env::var_os("BG_KITTY_DEBUG").is_some() {
        eprintln!(
            "session {id}: kitty limit {:?} file {:?} temp {:?} shm {:?}",
            term.kitty_image_storage_limit(),
            term.is_kitty_image_from_file_allowed(),
            term.kitty_image_temp_file_dir(),
            term.is_kitty_image_from_shared_mem_allowed()
        );
    }

    // BG_RECORD_DIR=dir: append each session's raw output to dir/session-<id>.raw (debugging).
    let mut record = std::env::var_os("BG_RECORD_DIR").and_then(|d| {
        std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&d).join(format!("session-{id}.raw"))).ok()
    });
    let mut clients: Vec<(u64, mpsc::Sender<DaemonMsg>)> = Vec::new();
    let mut scanner = Scanner::default();
    let mut tracker = Tracker::default();
    tracker.log = std::env::var_os("BG_RECORD_DIR").and_then(|d| {
        std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&d).join(format!("session-{id}.attn"))).ok()
    });
    // Publish attention changes.
    let publish = |tracker: &Tracker| {
        info.lock().unwrap().attention = tracker.attention().clone();
        shared.lock().unwrap().session_changed(id);
    };
    // Mail waiting to be typed in, and when to press Enter for the last one.
    let mut inject_queue: std::collections::VecDeque<(Option<u64>, String)> = Default::default();
    let mut enter_at: Option<std::time::Instant> = None;
    loop {
        if enter_at.is_some_and(|t| t <= std::time::Instant::now()) {
            enter_at = None;
            let _ = writer.lock().unwrap().write_all(b"\r");
        }
        // One message at a time, never into a permission prompt.
        if enter_at.is_none()
            && tracker.attention().state != AgentState::Blocked
            && let Some((mail, text)) = inject_queue.pop_front()
        {
            let paste = term.mode(Mode::new(2004, Kind::Dec)).unwrap_or(false);
            let mut w = writer.lock().unwrap();
            if paste {
                let _ = w.write_all(b"\x1b[200~");
                let _ = w.write_all(text.as_bytes());
                let _ = w.write_all(b"\x1b[201~");
            } else {
                let _ = w.write_all(text.replace(['\r', '\n'], " ").as_bytes());
            }
            drop(w);
            // Enter separately: agent TUIs treat a burst ending in CR as part of a paste.
            enter_at = Some(std::time::Instant::now() + Duration::from_millis(250));
            if let Some(mail) = mail {
                shared.lock().unwrap().mark_read(mail);
            }
        }
        let wait = enter_at.map(|t| t.saturating_duration_since(std::time::Instant::now())).unwrap_or(Duration::from_millis(500));
        let cmd = match rx.recv_timeout(wait.min(Duration::from_millis(500))) {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if tracker.tick() {
                    publish(&tracker);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd {
            SessionCmd::Output(data) => {
                if let Some(f) = &mut record {
                    let _ = f.write_all(&data);
                }
                tracker.output_heuristic = info.lock().unwrap().role.is_some();
                let mut attention_changed = tracker.on_output(data.len());
                // Feed libghostty up to each event, so replies keep their order
                // (Claude Code expects the OSC 7501 reply before the DA1 reply).
                let mut fed = 0;
                for (end, ev) in scanner.feed(&data) {
                    if let ScanEvent::Osc { code: attention::PROGRAM_STATUS, data: q } = &ev
                        && q.starts_with('?')
                        && std::env::var_os("BG_NO_PROGRAM_STATUS").is_none()
                    {
                        term.vt_write(&data[fed..end]);
                        fed = end;
                        let _ = writer.lock().unwrap().write_all(attention::PROGRAM_STATUS_REPLY);
                    }
                    attention_changed |= tracker.on_event(&ev);
                }
                term.vt_write(&data[fed..]);
                if tracker.wants_screen()
                    && let Ok(text) = screen_text(&term, false)
                {
                    let lines: Vec<&str> = text.lines().collect();
                    attention_changed |= tracker.on_screen(&lines[lines.len().saturating_sub(20)..].join("\n"));
                }
                let changed = {
                    let mut i = info.lock().unwrap();
                    let mut changed = false;
                    if let Ok(t) = term.title().map(std::str::from_utf8)
                        && let Ok(t) = t
                        && i.title != t
                    {
                        i.title = t.to_string();
                        attention_changed |= tracker.on_title(t);
                        changed = true;
                    }
                    if let Ok(p) = term.pwd().map(std::str::from_utf8)
                        && let Ok(p) = p
                        && i.pwd != p
                    {
                        i.pwd = p.to_string();
                        changed = true;
                    }
                    changed
                };
                if attention_changed {
                    publish(&tracker);
                } else if changed {
                    shared.lock().unwrap().session_changed(id);
                }
                clients.retain(|(_, tx)| tx.send(DaemonMsg::Output { id, data: data.clone() }).is_ok());
            }
            SessionCmd::Eof => {
                info.lock().unwrap().alive = false;
                let _ = child.wait();
                let mut reg = shared.lock().unwrap();
                reg.session_exited(id);
                reg.session_changed(id);
                drop(reg);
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
                    // The snapshot is text only. If the program is showing images
                    // (terminal-browser), ask it to redraw so the new client gets them.
                    if alive
                        && has_images(&term)
                        && let Some(pgid) = master.process_group_leader()
                    {
                        unsafe { libc::kill(-pgid, libc::SIGWINCH) };
                    }
                    clients.retain(|(c, _)| *c != client);
                    clients.push((client, tx));
                }
            }
            SessionCmd::Detach { client } => clients.retain(|(c, _)| *c != client),
            SessionCmd::Input(data) => {
                let _ = writer.lock().unwrap().write_all(&data);
                if tracker.on_user_input() {
                    publish(&tracker);
                }
            }
            SessionCmd::SetStatus { state, kind, message } => {
                if tracker.on_hook(state, kind, message) {
                    publish(&tracker);
                }
            }
            SessionCmd::Inject { mail, text } => inject_queue.push_back((mail, text)),
            SessionCmd::MarkSeen => {
                if tracker.mark_seen() {
                    publish(&tracker);
                }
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
            SessionCmd::ReadScreen { scrollback, reply } => {
                let text = screen_text(&term, scrollback).unwrap_or_default();
                let _ = reply.send(DaemonMsg::Screen { id, text });
            }
        }
    }
    shared.lock().unwrap().session_removed(id);
    Ok(())
}

/// VT bytes that rebuild this terminal's screen, cursor, modes and colors.
pub fn snapshot(term: &Terminal<'_>) -> Result<Vec<u8>> {
    // Every extra but tab stops: they are emitted after the cursor position and moving to
    // each stop leaves the cursor at the last one. Default 8-column stops are almost
    // always what's in use, so skip them.
    let mut f = Formatter::new(term)?;
    f.set_format(Format::Vt)?
        .set_unwrap(false)?
        .set_trim(false)?
        .set_extras(Extras::ALL - Extras::TABSTOPS)?;
    let mut out = f.format_alloc(None)?.to_vec();

    // State the formatter doesn't carry.
    if let Ok(title) = term.title()
        && !title.is_empty()
    {
        out.extend_from_slice(b"\x1b]2;");
        out.extend_from_slice(title);
        out.extend_from_slice(b"\x1b\\");
    }
    let mut rs = RenderState::new()?;
    let snap = rs.update(term)?;
    let shape = match snap.cursor_visual_style()? {
        CursorStyle::Underline => 4,
        CursorStyle::Bar => 6,
        _ => 2,
    } - u8::from(snap.cursor_blinking()?);
    out.extend_from_slice(format!("\x1b[{shape} q").as_bytes());
    // Cursor position last, so nothing above can move it.
    out.extend_from_slice(format!("\x1b[{};{}H", term.cursor_y()? + 1, term.cursor_x()? + 1).as_bytes());
    Ok(out)
}


/// The screen as plain text: the visible rows (trailing blank lines dropped),
/// or with `scrollback`, all history plus the screen.
pub fn screen_text(term: &Terminal<'_>, scrollback: bool) -> Result<String> {
    if scrollback {
        let mut f = Formatter::new(term)?;
        f.set_format(Format::Plain)?.set_unwrap(true)?.set_trim(true)?;
        let out = String::from_utf8_lossy(&f.format_alloc(None)?).trim_end().to_string();
        return Ok(out + "\n");
    }
    let mut rs = RenderState::new()?;
    let mut ri = RowIterator::new()?;
    let mut ci = CellIterator::new()?;
    let snap = rs.update(term)?;
    let mut rows = ri.update(&snap)?;
    let mut lines = Vec::new();
    while let Some(row) = rows.next() {
        let mut cells = ci.update(row)?;
        let mut line = String::new();
        while let Some(cell) = cells.next() {
            let g = cell.graphemes()?;
            if g.is_empty() {
                line.push(' ');
            } else {
                line.extend(g);
            }
        }
        lines.push(line.trim_end().to_string());
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    Ok(lines.join("\n") + "\n")
}

/// Whether any Kitty graphics image is placed on the active screen.
fn has_images(term: &Terminal<'_>) -> bool {
    use libghostty_vt::kitty::graphics::PlacementIterator;
    let Ok(storage) = term.kitty_graphics() else { return false };
    let Ok(mut it) = PlacementIterator::new() else { return false };
    let Ok(mut iter) = it.update(&storage) else { return false };
    iter.next().is_some()
}
