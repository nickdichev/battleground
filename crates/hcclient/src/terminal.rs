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
    /// first paint follows: reset the emulator before applying it. Input
    /// sent shortly before the drop may not have arrived; nothing counts it
    /// (see the crate docs).
    Restored,
    /// The local core lost its line to this terminal's machine, or the
    /// client's probe found the machine silent. hc keeps the stream open
    /// (and writes `[line to NAME lost; reconnecting...]` into it on a real
    /// drop); [`Terminal::input`] fails with [`Error::MachineUnreachable`]
    /// (or [`Error::MachineSilent`]) until [`Output::LinkBack`]. `maybe_lost`:
    /// bytes sent that the machine hasn't been seen to take (since its last
    /// probe answer, or the last poll that saw the line up when probes are
    /// off). They may not have reached the program; see the crate docs for
    /// the window.
    LinkLost { maybe_lost: usize },
    /// The line is back: the same stream repaints and takes input again.
    LinkBack,
    /// hc's RESIZE to a viewer: the terminal is now this size (another
    /// viewer resized it), and the paint that follows is at this size. Sent
    /// only when [`Terminal::resize_notifications`] is true; otherwise watch
    /// `Change::Size` on a subscription.
    Resize { cols: u16, rows: u16 },
    /// The stream ended: the program exited or was killed (`exit` says
    /// how), or hc dropped the stream (the terminal was lost; a kept one
    /// comes back as `Change::Restarted`, attach it again). Nothing follows.
    Ended(Exit),
}

pub(crate) enum Item {
    /// `epoch`/`channel`: where its credit goes back to.
    Data {
        epoch: u64,
        channel: u32,
        bytes: Vec<u8>,
    },
    Out(Output),
}

/// How to attach ([`crate::Client::attach_with`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttachOptions {
    /// Watch only: hc never takes input or a size from this viewer, so it
    /// doesn't resize the terminal for anyone else. [`Terminal::input`]
    /// fails with [`Error::ObserveOnly`]; [`Terminal::resize`] is only kept.
    pub observe: bool,
    /// Scrollback lines to paint above the screen first (main screen only).
    /// Asked for again on every reattach.
    pub history: usize,
}

pub(crate) struct TermShared {
    pub key: u64,
    pub addr: Addr,
    pub opts: AttachOptions,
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
    /// hc sends RESIZE before replacement paints on this stream.
    pub resize_notifications: bool,
    /// Bytes typed, ever.
    pub sent: usize,
    /// Of those, the bytes the machine was seen to take.
    pub confirmed: usize,
    /// `sent` when the machine's probe in flight was sent: confirmed when it
    /// answers.
    pub probe_mark: usize,
    /// The end of the last data, for a banner split across frames.
    tail: Vec<u8>,
}

impl TermSt {
    /// Everything sent so far reached the machine (it answered after).
    pub fn confirm(&mut self, upto: usize) {
        self.confirmed = self.confirmed.max(upto);
    }

    pub fn unconfirmed(&self) -> usize {
        self.sent - self.confirmed
    }
}

impl TermShared {
    pub fn new(key: u64, addr: Addr, size: (u16, u16), opts: AttachOptions) -> Arc<Self> {
        let (tx, rx) = async_channel::unbounded();
        let banner = addr.machine.on().map(|m| format!("[line to {m} lost").into_bytes());
        Arc::new(TermShared {
            key,
            addr,
            opts,
            tx,
            rx,
            banner,
            st: Mutex::new(TermSt {
                epoch: 0,
                channel: None,
                size,
                cell: None,
                ended: false,
                resize_notifications: false,
                sent: 0,
                confirmed: 0,
                probe_mark: 0,
                tail: Vec::new(),
            }),
        })
    }

    /// hc's link-lost banner in this data (or across the last frame's end)?
    /// Returns the machine. Only a reason to poll now: a program can print
    /// the same text, so it never changes any state by itself.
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

    /// The terminal is dropped, or its attach was cancelled: forget it, close
    /// hc's stream, end ours. Under the state lock. A reply still on its way
    /// then finds it ended and closes the stream it opened.
    pub fn detach(&self, st: &mut State) {
        st.terms.remove(&self.key);
        let mut s = self.st.lock().unwrap();
        if let Some(ch) = s.channel.take()
            && st.live_epoch() == Some(s.epoch)
        {
            st.routes.remove(&ch);
            st.send(s.epoch, frame::encode(ch, frame::CLOSE, b""));
        }
        s.ended = true;
        self.tx.close();
    }

    /// The attach reply: route its channel here.
    fn attached(self: &Arc<Self>, v: &Value, st: &mut State, epoch: u64, again: bool) {
        let Some(ch) = v.get("channel").and_then(Value::as_u64).map(|c| c as u32) else {
            return;
        };
        let mut s = self.st.lock().unwrap();
        if s.ended {
            // Detached or cancelled meanwhile: let hc know.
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
        s.resize_notifications = v.get("resize_notifications").and_then(Value::as_bool).unwrap_or(false);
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
            let mut p = json!({"terminal": self.addr.to_string(), "cols": s.size.0, "rows": s.size.1, "resize_notifications": true});
            if self.opts.observe {
                p["observe"] = true.into();
            }
            if self.opts.history > 0 {
                p["history"] = self.opts.history.into();
            }
            if let Some((w, h)) = s.cell {
                p["display"] = json!({"cell": [w, h]});
            }
            (p, st.live_epoch())
        };
        let Some(_) = epoch else {
            return Err(Error::NotConnected);
        };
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

    /// Whether hc sends [`Output::Resize`] on this stream (true when every
    /// core on the way supports it).
    pub fn resize_notifications(&self) -> bool {
        self.shared.st.lock().unwrap().resize_notifications
    }

    pub fn options(&self) -> AttachOptions {
        self.shared.opts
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
    /// ([`Error::NotConnected`]), the terminal's machine is unreachable, silent
    /// or too old, the stream has ended, or it is attached to watch only.
    pub fn input(&self, bytes: &[u8]) -> Result<(), Error> {
        if self.shared.opts.observe {
            return Err(Error::ObserveOnly { addr: self.shared.addr.clone() });
        }
        let st = self.core.lock();
        let Some(epoch) = st.live_epoch() else {
            return Err(Error::NotConnected);
        };
        let mut s = self.shared.st.lock().unwrap();
        if s.ended {
            return Err(Error::Ended { addr: self.shared.addr.clone() });
        }
        crate::conn::check_machine(&st, &self.shared.addr.machine, self.core.opts.min_version)?;
        if let Some(m) = self.shared.addr.machine.on()
            && let Some(mi) = st.machines.get(m)
            && !mi.link.is_connected()
        {
            if let Link::Silent { for_ms } = mi.link {
                return Err(Error::MachineSilent { machine: m.into(), for_ms });
            }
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
        s.sent += bytes.len();
        if self.shared.addr.machine.is_local() {
            // No line in between: nothing to wait for.
            s.confirmed = s.sent;
        }
        Ok(())
    }

    /// Resize it. Kept even while disconnected, and used when it's attached
    /// again. Watching only ([`AttachOptions::observe`]), it's only kept.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        let st = self.core.lock();
        let mut s = self.shared.st.lock().unwrap();
        if s.ended {
            return Err(Error::Ended { addr: self.shared.addr.clone() });
        }
        s.size = (cols, rows);
        if let (Some(ch), Some(epoch)) = (s.channel, st.live_epoch())
            && s.epoch == epoch
            && !self.shared.opts.observe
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
        self.shared.detach(&mut self.core.lock());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Machine;

    #[test]
    fn the_banner_is_seen_across_frames() {
        let t = TermShared::new(1, Addr::on(Machine::named("box"), "t1"), (80, 24), AttachOptions::default());
        assert_eq!(t.saw_banner(b"hello\x18\r\x1b[0m\x1b[2K[line to b"), None);
        assert_eq!(t.saw_banner(b"ox lost; reconnecting...]").as_deref(), Some("box"));
        assert_eq!(t.saw_banner(b"[line to other lost; reconnecting...]"), None);
        let local = TermShared::new(2, Addr::local("t1"), (80, 24), AttachOptions::default());
        assert_eq!(local.saw_banner(b"[line to box lost; reconnecting...]"), None);
    }
}
