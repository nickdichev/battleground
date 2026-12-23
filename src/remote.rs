//! Connections to `battleground-daemon` on this machine or others.
//!
//! A host is reached by running a command whose stdin/stdout speak the
//! daemon protocol: locally `battleground-daemon proxy`, remotely
//! `ssh host battleground-daemon proxy`. ssh does auth and encryption; the
//! daemon never listens on a network port.

use std::io::{BufReader, BufWriter};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;

use anyhow::{Context as _, Result};
use battleground_proto::{ClientMsg, DaemonMsg, PROTOCOL_VERSION, SessionId, read_frame, write_frame};

use crate::pty::PtyBackend;

/// How to reach a host.
#[derive(Clone, Debug)]
pub struct HostSpec {
    pub name: String,
    pub command: Vec<String>,
}

impl HostSpec {
    /// The iroh id, for hosts reached with `battleground-link proxy <id>`.
    pub fn link_id(&self) -> Option<&str> {
        match self.command.as_slice() {
            [prog, sub, id, ..] if prog.ends_with("battleground-link") && sub == "proxy" => Some(id),
            _ => None,
        }
    }

    /// The ssh destination, for hosts reached with `ssh <target> ...`.
    pub fn ssh_target(&self) -> Option<&str> {
        let (prog, args) = self.command.split_first()?;
        if !prog.ends_with("ssh") {
            return None;
        }
        args.iter().map(String::as_str).find(|a| !a.starts_with('-'))
    }

    /// The daemon on this machine: the `battleground-daemon` binary next to
    /// this executable (cargo puts them side by side), else from PATH.
    /// `BG_LOCAL` replaces that command, e.g. `BG_LOCAL=battleground-hc` to
    /// keep this machine's sessions in herdr-core.
    pub fn local() -> Self {
        if let Ok(cmd) = std::env::var("BG_LOCAL")
            && !cmd.trim().is_empty()
        {
            return Self { name: "local".into(), command: cmd.split_whitespace().map(String::from).collect() };
        }
        let sibling = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("battleground-daemon")))
            .filter(|p| p.exists());
        let bin = sibling
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "battleground-daemon".into());
        Self { name: "local".into(), command: vec![bin, "proxy".into()] }
    }

    /// Hosts from `BG_HOSTS`, e.g.
    /// `BG_HOSTS="mini=ssh mini battleground-daemon proxy; nas=ssh nas ~/bin/battleground-daemon proxy"`.
    /// A bare name means `ssh <name> battleground-daemon proxy`.
    pub fn from_env() -> Vec<Self> {
        let Ok(spec) = std::env::var("BG_HOSTS") else { return Vec::new() };
        Self::parse_env(&spec)
    }

    /// `host` entries from the config file, then `BG_HOSTS` (which wins on a
    /// name both have).
    pub fn configured() -> Vec<Self> {
        let mut hosts: Vec<Self> =
            crate::settings::get().hosts.iter().map(|h| Self { name: h.name.clone(), command: h.command.clone() }).collect();
        for h in Self::from_env() {
            match hosts.iter_mut().find(|x| x.name == h.name) {
                Some(x) => *x = h,
                None => hosts.push(h),
            }
        }
        hosts
    }

    fn parse_env(spec: &str) -> Vec<Self> {
        spec.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|entry| match entry.split_once('=') {
                Some((name, cmd)) => Self {
                    name: name.trim().into(),
                    command: cmd.split_whitespace().map(String::from).collect(),
                },
                None => Self {
                    name: entry.into(),
                    command: ["ssh", entry, "battleground-daemon", "proxy"].map(String::from).to_vec(),
                },
            })
            .collect()
    }
}

/// Events from a host connection, delivered to the UI thread.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum HostEvent {
    Msg(DaemonMsg),
    Closed(String),
}

/// A live connection to one daemon.
pub struct Connection {
    tx: mpsc::Sender<ClientMsg>,
    child: Child,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Connection {
    pub fn open(spec: &HostSpec) -> Result<(Self, async_channel::Receiver<HostEvent>)> {
        let (program, args) = spec.command.split_first().context("empty host command")?;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("run {:?}", spec.command))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();

        // Writer thread: the UI never blocks on a slow pipe or network.
        let (tx, rx) = mpsc::channel::<ClientMsg>();
        std::thread::Builder::new().name(format!("bg-write-{}", spec.name)).spawn(move || {
            let mut w = BufWriter::new(stdin);
            while let Ok(msg) = rx.recv() {
                if write_frame(&mut w, &msg).is_err() {
                    break;
                }
            }
        })?;

        let (ev_tx, ev_rx) = async_channel::unbounded();
        std::thread::Builder::new().name(format!("bg-read-{}", spec.name)).spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                match read_frame::<DaemonMsg>(&mut r) {
                    Ok(msg) => {
                        if ev_tx.send_blocking(HostEvent::Msg(msg)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = ev_tx.send_blocking(HostEvent::Closed(e.to_string()));
                        break;
                    }
                }
            }
        })?;

        let conn = Self { tx, child };
        conn.send(ClientMsg::Hello { version: PROTOCOL_VERSION });
        conn.send(ClientMsg::List);
        Ok((conn, ev_rx))
    }

    pub fn send(&self, msg: ClientMsg) {
        let _ = self.tx.send(msg);
    }

    pub fn sender(&self) -> mpsc::Sender<ClientMsg> {
        self.tx.clone()
    }
}

/// A daemon session seen as a PTY.
pub struct RemotePty {
    pub tx: mpsc::Sender<ClientMsg>,
    pub id: SessionId,
}

impl PtyBackend for RemotePty {
    fn write(&self, data: &[u8]) {
        let _ = self.tx.send(ClientMsg::Input { id: self.id, data: data.to_vec() });
    }

    fn resize(&self, cols: u16, rows: u16, pixel_width: u16, pixel_height: u16) {
        let _ = self.tx.send(ClientMsg::Resize {
            id: self.id,
            cols,
            rows,
            cell_width: pixel_width / cols.max(1),
            cell_height: pixel_height / rows.max(1),
        });
    }
}

/// Node layout the app stores in the daemon as session (or card) metadata:
/// "x,y,flags". Flags: `m` minimized, `w` new workers start minimized, `l` workers
/// move with it, `-`
/// none. A bare "x,y" (written by `bgr spawn --at`) means the app hasn't
/// laid the node out yet, so defaults still apply.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Layout {
    pub x: f32,
    pub y: f32,
    pub minimized: bool,
    pub minimize_workers: bool,
    /// Its workers move with it when it is dragged.
    pub lock_workers: bool,
    /// Written by the app (has a flags field), as opposed to `bgr spawn --at`.
    pub from_app: bool,
    /// Size, for nodes the user sizes freely (cards). Terminals size by their grid.
    pub size: Option<(f32, f32)>,
}

impl Layout {
    pub fn at(x: f32, y: f32) -> Self {
        Self { x, y, ..Default::default() }
    }

    pub fn encode(&self) -> String {
        let mut flags = String::new();
        if self.minimized {
            flags.push('m');
        }
        if self.minimize_workers {
            flags.push('w');
        }
        if self.lock_workers {
            flags.push('l');
        }
        if flags.is_empty() {
            flags.push('-');
        }
        match self.size {
            Some((w, h)) => format!("{:.0},{:.0},{flags},{w:.0},{h:.0}", self.x, self.y),
            None => format!("{:.0},{:.0},{flags}", self.x, self.y),
        }
    }

    pub fn decode(meta: &str) -> Option<Self> {
        let mut parts = meta.split(',');
        let x = parts.next()?.trim().parse().ok()?;
        let y = parts.next()?.trim().parse().ok()?;
        let flags = parts.next();
        let has = |c| flags.is_some_and(|f| f.contains(c));
        let mut num = || parts.next().and_then(|p| p.trim().parse::<f32>().ok());
        let size = num().zip(num());
        Some(Self { x, y, minimized: has('m'), minimize_workers: has('w'), lock_workers: has('l'), from_app: flags.is_some(), size })
    }
}

#[cfg(test)]
mod layout_tests {
    use super::Layout;

    #[test]
    fn layout_round_trips_and_reads_bare_positions() {
        let l = Layout { x: 10., y: -20., minimized: true, minimize_workers: true, lock_workers: true, from_app: true, size: None };
        assert_eq!(l.encode(), "10,-20,mwl");
        assert_eq!(Layout::decode(&l.encode()), Some(l));
        let sized = Layout { size: Some((300., 180.)), ..l };
        assert_eq!(sized.encode(), "10,-20,mwl,300,180");
        assert_eq!(Layout::decode(&sized.encode()), Some(sized));
        assert_eq!(Layout::decode("5,6,-"), Some(Layout { from_app: true, ..Layout::at(5., 6.) }));
        // `bgr spawn --at 5,6`: a position, but the app hasn't applied defaults yet.
        assert_eq!(Layout::decode("5,6"), Some(Layout::at(5., 6.)));
        assert_eq!(Layout::decode(""), None);
    }
}
