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
    /// The daemon on this machine: the `battleground-daemon` binary next to
    /// this executable (cargo puts them side by side), else from PATH.
    pub fn local() -> Self {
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

/// Node layout stored in the daemon as session metadata: "x,y".
pub fn encode_meta(x: f32, y: f32) -> String {
    format!("{x:.0},{y:.0}")
}

pub fn decode_meta(meta: &str) -> Option<(f32, f32)> {
    let (x, y) = meta.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}
