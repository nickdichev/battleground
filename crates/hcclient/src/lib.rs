//! A typed async client for herdr-core (`hc`, verified against 0.1.23), over
//! one `crates/transport` connection.
//!
//! Battleground connects to **this machine's core only**, and that core
//! reaches the other machines (`hc machine add`, terminals as `box/t7`,
//! `on: "box"` for documents): option B in `docs/design/transport.md`.
//! [`Options::new`] takes another command in place of `hc connect` (the
//! tests reach an isolated core that way).
//!
//! # For T4 (and anyone else on top)
//!
//! ```no_run
//! # use battleground_hcclient::*;
//! # use battleground_transport::Transports;
//! # async fn demo() -> Result<(), Error> {
//! let client = Client::connect(Options::local(Transports::new())).await?;
//! let box_ = Machine::named("box");
//!
//! // Documents: every call names the machine; versions guard writes.
//! let doc = client.doc_get(&box_, "bg-cards").await?;
//! match client.doc_set(&box_, "bg-cards", &doc.value, doc.version).await {
//!     Ok(_new_version) => {}
//!     Err(Error::Conflict { .. }) => { /* read again, merge, retry */ }
//!     Err(e) => return Err(e),
//! }
//!
//! // Changes: one stream per subscription, all on the same connection.
//! let events = client.subscribe(Filter::docs(["bg-*"])).await?;
//! while let Some(e) = events.recv().await {
//!     match e {
//!         Event::Resync { .. } => { /* re-read every document on every machine */ }
//!         Event::Doc { machine, name, .. } => { let _ = client.doc_get(&machine, &name).await?; }
//!         Event::Machine { name, after } => { /* line up/down, too old, removed */ }
//!         _ => {}
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! - **One connection, multiplexed.** Calls, [`Subscription`]s (each its own
//!   `events.subscribe` channel) and attached [`Terminal`]s share hc's framed
//!   channels on one `hc connect`. The API is `async` but needs no runtime:
//!   two threads (a reader/writer per connection and a supervisor) do the
//!   I/O, and callers only await channels. Use it on gpui's executor, or
//!   from `bgr` with `futures_lite::future::block_on`.
//! - **Addresses carry the machine.** [`Addr`] is `t7` or `box/t7`;
//!   [`Machine`] is `Local` or `Named("box")`. Every document call takes a
//!   `Machine`; every [`Event`] says which machine it is about. The same
//!   document name exists separately on each machine: **key state by
//!   (machine, name).**
//! - **Sessions:** [`Client::list`], [`Client::create`] (with a parent:
//!   [`Spec::parent`], [`Spec::outlive_parent`]; records carry `parent`,
//!   `turn` and `reported`), [`Client::attach`]
//!   (first paint is the restored screen; [`Client::attach_with`] to watch
//!   only or paint scrollback first), [`Terminal::input`],
//!   [`Terminal::resize`], [`Client::kill`], [`Client::label`],
//!   [`Client::remove`]. Exits arrive as [`Output::Ended`] on the stream and
//!   [`Change::Finished`] on subscriptions. Another viewer's resize arrives
//!   as [`Output::Resize`] where hc supports it.
//! - **Documents:** [`Client::doc_get`], [`Client::doc_set`] (typed
//!   [`Error::Conflict`]; see its docs for a write whose outcome is
//!   unknown), [`Event::Doc`] (name and version only; read it). A
//!   `doc_get` after an `Event::Doc { version }` returns at least that
//!   version. A document holds at most 1 MiB of JSON (hc refuses more).
//!   A subscriber also gets `Event::Doc` for its own writes (seen on
//!   0.1.23): compare the version with the one `doc_set` returned to tell
//!   them apart. The name `hcclient-probe` is taken on every machine (the
//!   probe reads it; see below): don't use it.
//! - **Anything else** hc has: [`Client::call_raw`] (`terminal.wait`,
//!   `terminal.keys`, `file.*`, `machine.rm`, `server.status`, …).
//! - **Machines:** [`Client::machines`], [`Client::ensure_machine`]
//!   (idempotent add), [`MachineInfo::link`] (connected, unreachable, …),
//!   [`MachineInfo::compat`] against [`MIN_VERSION`]. A too-old machine is
//!   refused locally with [`Error::MachineTooOld`]; hc itself accepts any
//!   version. [`Client::host_name`] is the machine's own name.
//!
//! **Strings from other machines are untrusted.** [`MachineInfo::host`],
//! labels, titles, status messages and the text of errors
//! ([`RpcError::message`], `why`) come from other cores or from programs in
//! terminals, unfiltered. Strip control characters before printing them to
//! a terminal (`bgr`), or a remote can send escape sequences.
//!
//! # Re-read everything: [`Event::Resync`]
//!
//! It comes first on every subscription ([`Resync::Start`], with the
//! terminal snapshot), when hc says `missed` ([`Resync::Missed`]: this
//! subscriber fell behind, **or a machine's line came back**), and after the
//! client reconnected to the local core ([`Resync::Reconnected`]). In all
//! three, changes in between were not delivered. In particular hc does not
//! replay document writes a machine took while its line was down. So on a
//! `Resync`, take the snapshot's terminals and re-read every document you
//! keep, on every machine.
//!
//! # A machine's line drops
//!
//! hc emits no event for it. The client polls `machine.list` every
//! [`Options::poll_interval`] (500 ms) and turns changes into
//! [`Event::Machine`]. Two things make it look sooner:
//! - hc's banner `[line to box lost; reconnecting...]` in one of that
//!   machine's attached streams. It only makes the client poll now; it
//!   never changes any state by itself, because a program in the terminal
//!   can print the same text (`cat` of this file). hc already says
//!   `connecting` when the banner arrives, so the poll gates input about one
//!   local round trip after the banner. Extra polls come at most every
//!   100 ms, however often the text is printed.
//! - a call about that machine failing `unavailable`: hc's own word, so the
//!   machine is shown unreachable at once, until the next poll.
//!
//! While a machine is not connected, [`Terminal::input`] to its terminals
//! fails with [`Error::MachineUnreachable`] and sends nothing (hc would
//! accept the bytes and drop them silently), and the stream gets
//! [`Output::LinkLost`]. When the line returns, hc repaints the same
//! stream (no reattach), the stream gets [`Output::LinkBack`], and
//! subscriptions get `Resync { Missed }`.
//!
//! ## A silent line: probes
//!
//! When the link command exits, hc notices at once. When the network just
//! goes quiet (a laptop asleep, wifi changing, a frozen `--via` command),
//! hc notices when the link does (ssh's keepalive, if one is set), or by
//! itself: measured with hc 0.1.23, a frozen `--via` link without keepalive
//! (its process stopped), idle or typed into, was dropped by hc and dialled
//! again about 45 s after it froze. So the client probes: every
//! `poll_interval`, one `doc.get` of `hcclient-probe` (`on` that machine)
//! per machine hc calls connected. A machine whose probe is
//! unanswered for [`Options::probe_timeout`] (5 s), with nothing else heard
//! from it either, is shown [`Link::Silent`] and gated like a dropped line
//! (input fails with [`Error::MachineSilent`]), until a probe answers. That
//! is the client's verdict, not hc's: hc still calls the machine connected,
//! so word it as "not answering". hc's own "down" stays
//! [`Link::Unreachable`] and [`Error::MachineUnreachable`].
//!
//! "Heard" is anything from or about that machine on this connection: a
//! reply to any call hc forwards to it (other than hc's `unavailable` and
//! `invalid_params`, which the local core answers itself; not the calls hc
//! answers itself either, see [`Client::call_raw`]), any frame of one
//! of its attached terminals, an event about one of its terminals or
//! documents, and hc newly calling it connected (after a drop and redial,
//! the time counts from hc's report). And while a call of this client's
//! that hc forwards to the machine is out (other than calls that wait on
//! purpose: `terminal.wait`, `.send`, `.keys`, `.interrupt`, `.run`,
//! `machine.exec`), a late probe is put down to the reply ahead of it (a
//! big `doc_get` on a slow line), until 20 s after the machine was last
//! heard, however calls come and go, so a hung core is still caught. 20 s
//! is below hc's own 30 s call timeout, so the verdict comes before hc
//! answers the calls out `unavailable`.
//!
//! How the numbers were chosen: a healthy line answers a `doc.get` in one
//! round trip, well under a second even on a bad mobile link, and the
//! worst latency spikes of a busy wifi or a bufferbloated uplink are a
//! couple of seconds; 5 s is several times that. A silent line is caught
//! in about `probe_timeout + poll_interval` (5.5 s) when only keystrokes
//! are out, against hc's own ~45 s (measured on a `--via` line). A machine
//! is shown silent only after a whole `probe_timeout` with nothing from it,
//! and back on its first answer. Only one probe per machine is ever in
//! flight, and a new one goes only after the last one answered, so probes
//! never pile up behind a stuck one. Cost: ~100 bytes each way per machine
//! every 500 ms. Set `probe_timeout: None` to turn them off.
//!
//! What it can't tell, because hc reports no per-line "last heard":
//! - **Another connection's traffic** on a very slow line (`bgr`, or a
//!   second app, reading a busy terminal there: hc lets each viewer have
//!   ~256 KiB in flight) can hold the probe's answer for over 5 s while
//!   this client hears nothing. The machine is then shown silent, and may
//!   flap, though it is alive. Seen at 16 KB/s, not at 48 KB/s.
//! - **Any forwarded call out holds the verdict off,** not only a big one:
//!   even a small `doc_get` sent after the line froze delays noticing it to
//!   20 s after the machine was last heard (the cap counts from then, not
//!   from when the call went). And a reply taking over 20 s to arrive with
//!   nothing else heard meanwhile (a large document or `file.read` on a
//!   slow line: 1 MiB at under ~50 KB/s) gets a live machine shown silent
//!   until it lands.
//! - **`machine.exec` holds nothing off** (it waits for its program, so it
//!   is with the calls that wait on purpose), though its reply carries all
//!   of the program's output: a large output on a slow line can get a live
//!   machine shown silent, as a big `doc_get` would without the hold-off.
//!
//! ## What can still be lost
//!
//! Keys sent after the line died and before the client knows. That window
//! is hc's own detection (at once when the link command exits) or the
//! probe's (about 5.5 s for a silent line; while a call is out, up to
//! about 20.5 s after the machine was last heard), plus the client's (the
//! poll is at most `poll_interval` after the banner, and no sooner than
//! 100 ms after the last poll). [`Output::LinkLost::maybe_lost`] counts
//! the bytes the machine wasn't seen to take (sent after its last answered
//! probe), so the UI can say "the last keys may not have arrived".
//!
//! Calls to a machine whose line goes while they are out fail with
//! [`Error::LineLost`]: like [`Error::ConnectionLost`], they may have
//! happened. [`Error::MachineUnreachable`] means hc refused the call before
//! it went. **The client puts no timeout on calls;** hc has its own: a
//! forwarded call the machine doesn't answer within 30 s fails
//! `unavailable` ([`Error::LineLost`]; measured with hc 0.1.23 on a
//! `doc_get` to a frozen line). So a call to a machine that is alive but
//! stuck (its core hung) waits about 30 s. Wrap one in your own timer for
//! less; dropping a call's future is safe (nothing is left behind), but
//! the call may still happen.
//!
//! # The local connection drops
//!
//! The client dials again with `crates/transport`'s [`Backoff`] (no retry
//! when the transport says it's pointless, [`Event::Failed`]). Meanwhile
//! calls and input fail with [`Error::NotConnected`]; calls in flight fail
//! with [`Error::ConnectionLost`] (they may have happened). Subscriptions
//! get [`Event::Disconnected`], then `Resync { Reconnected }`; one that
//! can't be made again (its filter names a terminal that is gone) gets
//! [`Event::Failed`] and ends. Attached terminals are attached again at the
//! size they had ([`Terminal::resize`] is remembered), and their stream
//! gets [`Output::Restored`] followed by a fresh first paint. The hello has
//! its own timeout ([`Options::hello_timeout`]), and a poll unanswered for
//! [`Options::ping_timeout`] counts as a dead connection (on the first
//! connect, [`Client::connect`] fails with [`Error::HelloTimeout`]).
//!
//! **Input lost in a local drop is not counted.** Keys still queued in the
//! client, or written to `hc connect` and not yet taken by the core, when
//! the connection dies are gone, and `Restored` doesn't say how many (the
//! local connection has no acknowledgement to count by). The window is the
//! time `hc connect` takes to die and the client to notice, normally well
//! under a second; the core itself, and the programs, keep running.
//!
//! # Memory
//!
//! A [`Subscription`] holds at most hc's 256 KiB window of events plus a
//! few the client makes (the latest [`Event::Machine`] per machine, one
//! `Disconnected`, one `Resync`), and up to one large `missed` snapshot: a
//! line over 64 KiB gets its credit before it is whole, so it sits outside
//! the window (hc needs window to send one, and a stalled reader leaves
//! none, so a second doesn't follow). Credit goes back as you take events,
//! so a reader that stops makes hc hold the rest, and one that falls far
//! behind gets `Resync { Missed }`. A [`Terminal`] likewise holds at most 256 KiB
//! of output. Neither grows because a reader is slow.

mod addr;
mod client;
mod conn;
mod error;
mod events;
#[cfg(feature = "failpoints")]
pub mod fail;
mod fetch;
mod frame;
#[cfg(test)]
mod proptests;
mod sub;
mod terminal;
mod types;

pub use addr::{Addr, Machine, id_shaped};
pub use battleground_transport::Backoff;
#[doc(hidden)]
pub use client::Stats;
pub use client::{Client, Dialer, MIN_VERSION, Options};
pub use error::{Error, RpcError};
pub use events::{Change, Event, Filter, Resync};
pub use fetch::{Cksum, PIECE};
pub use sub::Subscription;
pub use terminal::{AttachOptions, Output, Terminal};
pub use types::{
    Compat, CoreInfo, Doc, Ensured, ExecOutput, Exit, Foreground, Link, Listing, MachineInfo, PUT_MAX, Parent, Put, Reach, Screen, Spec, Status, TerminalInfo, Version,
};
