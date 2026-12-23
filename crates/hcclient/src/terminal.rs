//! An attached terminal: its bytes, input, size, and what happens to its
//! stream across drops.

use std::sync::{Arc, Mutex};

use async_channel::{Receiver, Sender};
use serde_json::{Value, json};

use crate::conn::{Core, Hook, Route, State};
use crate::{Addr, Error, Exit, Link, TerminalInfo, frame};

/// What an attached terminal's stream delivers, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    /// Bytes for the terminal emulator. The first ones after an attach are
    /// hc's first paint: the screen as it is (screen restore).
    Data(Vec<u8>),
    /// The client reconnected to the local core and attached again. A fresh
    /// first paint follows: reset the emulator before applying it.
    Restored,
    /// The local core lost its line to this terminal's machine. hc keeps the
    /// stream open (and writes `[line to NAME lost; reconnecting...]` into
    /// it); [`Terminal::input`] fails with [`Error::MachineUnreachable`]
    /// until [`Output::LinkBack`]. `maybe_lost`: bytes sent since the client
    /// last saw the line up. They may not have reached the program; see the
    /// crate docs for the window.
    LinkLost { maybe_lost: usize },
    /// The line is back: the same stream repaints and takes input again.
    LinkBack,
    /// The stream ended: the program exited or was killed (`exit` says
    /// how), or hc dropped the stream (the terminal was lost; a kept one
    /// comes back as `Change::Restarted`, attach it again). Nothing follows.
    Ended(Exit),
}

pub(crate) enum Item {
    /// `epoch`/`channel`: where its credit goes back to.
    Data { epoch: u64, channel: u32, bytes: Vec<u8> },
    Out(Output),
}

pub(crate) struct TermShared {
    pub key: u64,
    pub addr: Addr,
    pub tx: Sender<Item>,
    rx: Receiver<Item>,
    pub st: Mutex<TermSt>,
    /// `[line to NAME lost` for a remote terminal.
    banner: Option<Vec<u8>>,
}

pub(crate) struct TermSt {
    pub epoch: u64,
    pub channel: Option<u32>,
    pub size: (u16, u16),
    pub cell: Option<(u16, u16)>,
    pub ended: bool,
    /// Bytes typed since the client last saw this machine's line up.
    pub unconfirmed: usize,
    /// The end of the last data, for a banner split across frames.
    tail: Vec<u8>,
}

impl TermShared {
    pub fn new(key: u64, addr: Addr, size: (u16, u16)) -> Arc<Self> {
        let (tx, rx) = async_channel::unbounded();
        let banner = addr.machine.on().map(|m| format!("[line to {m} lost").into_bytes());
        Arc::new(TermShared {
            key,
            addr,
            tx,
            rx,
            banner,
            st: Mutex::new(TermSt { epoch: 0, channel: None, size, cell: None, ended: false, unconfirmed: 0, tail: Vec::new() }),
        })
    }

    /// hc's link-lost banner in this data (or across the last frame's end)?
    /// Returns the machine. Only a hint: a program could print the same
    /// text, and the next `machine.list` poll corrects it.
    pub fn saw_banner(&self, bytes: &[u8]) -> Option<String> {
        let needle = self.banner.as_ref()?;
        let mut st = self.st.lock().unwrap();
        let mut hay = std::mem::take(&mut st.tail);
        hay.extend_from_slice(bytes);
        let found = hay.windows(needle.len()).any(|w| w == needle.as_slice());
        let keep = needle.len().saturating_sub(1).min(hay.len());
        st.tail = hay[hay.len() - keep..].to_vec();
        found.then(|| self.addr.machine.on().unwrap_or_default().to_string())
    }

    pub fn end(&self, exit: Exit) {
        let mut st = self.st.lock().unwrap();
        if st.ended {
            return;
        }
        st.ended = true;
        st.channel = None;
        let _ = self.tx.try_send(Item::Out(Output::Ended(exit)));
        self.tx.close();
    }

    /// The attach reply: route its channel here.
    fn attached(self: &Arc<Self>, v: &Value, st: &mut State, epoch: u64, again: bool) {
        let Some(ch) = v.get("channel").and_then(Value::as_u64).map(|c| c as u32) else { return };
        let mut s = self.st.lock().unwrap();
        if s.ended {
            // Detached meanwhile: let hc know.
            st.send(epoch, frame::encode(ch, frame::CLOSE, b""));
            return;
        }
        if let Some(old) = s.channel.replace(ch)
            && s.epoch == epoch
        {
            st.routes.remove(&old);
            st.send(epoch, frame::encode(old, frame::CLOSE, b""));
        }
        s.epoch = epoch;
        s.tail.clear();
        st.routes.insert(ch, Route::Term(self.clone()));
        st.terms.insert(self.key, self.clone());
        if again {
            let _ = self.tx.try_send(Item::Out(Output::Restored));
        }
    }

    /// `terminal.attach` at the size it has, on the live connection.
    pub async fn attach(self: &Arc<Self>, core: &Core, again: bool) -> Result<TerminalInfo, Error> {
        let (params, epoch) = {
            let st = core.lock();
            let s = self.st.lock().unwrap();
            let mut p = json!({"terminal": self.addr.to_string(), "cols": s.size.0, "rows": s.size.1});
            if let Some((w, h)) = s.cell {
                p["display"] = json!({"cell": [w, h]});
            }
            (p, st.live_epoch())
        };
        let Some(_) = epoch else { return Err(Error::NotConnected) };
        let me = self.clone();
        let hook: Hook = Box::new(move |v, st, epoch| me.attached(v, st, epoch, again));
        let what = self.addr.to_string();
        let v = core.call("terminal.attach", params, self.addr.machine.on(), Some(hook)).await.map_err(|e| match e {
            Error::NotFound { message, .. } => Error::NotFound { what, message },
            e => e,
        })?;
        TerminalInfo::from_value(&v["terminal"]).ok_or_else(|| Error::Protocol("attach: no terminal record".into()))
    }
}

/// An attached terminal. Dropping it detaches (the terminal keeps running).
///
/// Read with [`Self::recv`]: hc sends at most 256 KiB ahead, and credit goes
/// back as you take the bytes, so a reader that stops just stops the flow.
pub struct Terminal {
    pub(crate) shared: Arc<TermShared>,
    pub(crate) core: Arc<Core>,
    pub(crate) info: TerminalInfo,
    /// Keeps the client alive.
    pub(crate) _client: crate::client::Keep,
}

impl Terminal {
    pub fn addr(&self) -> &Addr {
        &self.shared.addr
    }

    /// The record hc returned when this was attached.
    pub fn info(&self) -> &TerminalInfo {
        &self.info
    }

    /// The size this client keeps for it (attached again at this size).
    pub fn size(&self) -> (u16, u16) {
        self.shared.st.lock().unwrap().size
    }

    /// The next piece of output; `None` once the stream has ended (after
    /// [`Output::Ended`]) or the client is closed.
    pub async fn recv(&self) -> Option<Output> {
        let item = self.shared.rx.recv().await.ok()?;
        Some(self.take(item))
    }

    /// Like [`Self::recv`], without waiting.
    pub fn try_recv(&self) -> Option<Output> {
        self.shared.rx.try_recv().ok().map(|i| self.take(i))
    }

    fn take(&self, item: Item) -> Output {
        match item {
            Item::Data { epoch, channel, bytes } => {
                let st = self.core.lock();
                if self.shared.st.lock().unwrap().channel == Some(channel) {
                    st.send(epoch, frame::credit(channel, bytes.len()));
                }
                Output::Data(bytes)
            }
            Item::Out(o) => o,
        }
    }

    /// Keys or pasted bytes for the program. Fails, and sends nothing, when
    /// they can't arrive: the local connection is down
    /// ([`Error::NotConnected`]), the terminal's machine is unreachable or
    /// too old, or the stream has ended.
    pub fn input(&self, bytes: &[u8]) -> Result<(), Error> {
        let st = self.core.lock();
        let Some(epoch) = st.live_epoch() else { return Err(Error::NotConnected) };
        let mut s = self.shared.st.lock().unwrap();
        if s.ended {
            return Err(Error::Ended { addr: self.shared.addr.clone() });
        }
        crate::conn::check_machine(&st, &self.shared.addr.machine, self.core.opts.min_version)?;
        if let Some(m) = self.shared.addr.machine.on()
            && let Some(mi) = st.machines.get(m)
            && !mi.link.is_connected()
        {
            let why = match &mi.link {
                Link::Unreachable { why, .. } | Link::NeedsLogin { why } => why.clone(),
                Link::Connecting => Some("connecting".into()),
                _ => None,
            };
            return Err(Error::MachineUnreachable { machine: m.into(), why });
        }
        let ch = match s.channel {
            Some(ch) if s.epoch == epoch => ch,
            // Attaching again after a reconnect.
            _ => return Err(Error::NotConnected),
        };
        if !st.send(epoch, frame::encode(ch, frame::DATA, bytes)) {
            return Err(Error::NotConnected);
        }
        s.unconfirmed += bytes.len();
        Ok(())
    }

    /// Resize it. Kept even while disconnected, and used when it's attached
    /// again.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        let st = self.core.lock();
        let mut s = self.shared.st.lock().unwrap();
        if s.ended {
            return Err(Error::Ended { addr: self.shared.addr.clone() });
        }
        s.size = (cols, rows);
        if let (Some(ch), Some(epoch)) = (s.channel, st.live_epoch())
            && s.epoch == epoch
        {
            st.send(epoch, frame::resize(ch, cols, rows));
        }
        Ok(())
    }

    /// The viewer's cell size in pixels, for programs that ask (images).
    pub fn set_cell_size(&self, width: u16, height: u16) {
        let st = self.core.lock();
        let mut s = self.shared.st.lock().unwrap();
        if s.cell == Some((width, height)) {
            return;
        }
        s.cell = Some((width, height));
        if let (Some(ch), Some(epoch)) = (s.channel, st.live_epoch())
            && s.epoch == epoch
        {
            st.send(epoch, frame::encode(ch, frame::FACTS, json!({"cell": [width, height]}).to_string().as_bytes()));
        }
    }

    /// Stop watching it. The program keeps running.
    pub fn detach(self) {}
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let mut st = self.core.lock();
        st.terms.remove(&self.shared.key);
        let mut s = self.shared.st.lock().unwrap();
        if let Some(ch) = s.channel.take() {
            st.routes.remove(&ch);
            st.send(s.epoch, frame::encode(ch, frame::CLOSE, b""));
        }
        s.ended = true;
        self.shared.tx.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Machine;

    #[test]
    fn the_banner_is_seen_across_frames() {
        let t = TermShared::new(1, Addr::on(Machine::named("box"), "t1"), (80, 24));
        assert_eq!(t.saw_banner(b"hello\x18\r\x1b[0m\x1b[2K[line to b"), None);
        assert_eq!(t.saw_banner(b"ox lost; reconnecting...]").as_deref(), Some("box"));
        assert_eq!(t.saw_banner(b"[line to other lost; reconnecting...]"), None);
        let local = TermShared::new(2, Addr::local("t1"), (80, 24));
        assert_eq!(local.saw_banner(b"[line to box lost; reconnecting...]"), None);
    }
}
