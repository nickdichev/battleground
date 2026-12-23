//! A typed async client for herdr-core (`hc`, verified against 0.1.23), over
//! one `crates/transport` connection.
//!
//! Battleground connects to **this machine's core only**, and that core
//! reaches the other machines (`hc machine add`, terminals as `box/t7`,
//! `on: "box"` for documents): option B in `docs/design/transport.md`.
//! [`Options::new`] takes any transport target, so a host could still get a
//! direct client of its own later.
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
//! - **Sessions:** [`Client::list`], [`Client::create`], [`Client::attach`]
//!   (first paint is the restored screen), [`Terminal::input`],
//!   [`Terminal::resize`], [`Client::kill`], [`Client::label`],
//!   [`Client::remove`]. Exits arrive as [`Output::Ended`] on the stream and
//!   [`Change::Finished`] on subscriptions.
//! - **Documents:** [`Client::doc_get`], [`Client::doc_set`] (typed
//!   [`Error::Conflict`]), [`Event::Doc`] (name and version only; read it).
//! - **Machines:** [`Client::machines`], [`Client::ensure_machine`]
//!   (idempotent add), [`MachineInfo::link`] (connected, unreachable, …),
//!   [`MachineInfo::compat`] against [`MIN_VERSION`]. A too-old machine is
//!   refused locally with [`Error::MachineTooOld`]; hc itself accepts any
//!   version. [`Client::host_name`] is the machine's own name.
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
//! [`Event::Machine`]. Two hints make it sooner: hc's banner
//! `[line to box lost; reconnecting...]` in an attached stream, and any call
//! about that machine failing `unavailable`. A hint marks the machine
//! unreachable at once; the next poll has the last word (a program printing
//! the banner text only gates input until then).
//!
//! While a machine is not connected, [`Terminal::input`] to its terminals
//! fails with [`Error::MachineUnreachable`] and sends nothing (hc would
//! accept the bytes and drop them silently), and the stream gets
//! [`Output::LinkLost`]. When the line returns, hc repaints the same
//! stream (no reattach), the stream gets [`Output::LinkBack`], and
//! subscriptions get `Resync { Missed }`.
//!
//! **What can still be lost:** keys sent after the line died and before the
//! client knows. That window is hc's own detection (at once when the link
//! command exits; for a silent network, as long as the link takes to notice,
//! e.g. ssh's keepalive, about 45 s) plus the client's (the banner arrives
//! right after hc notices; the poll is at most `poll_interval` later).
//! [`Output::LinkLost::maybe_lost`] counts the bytes sent since the last
//! poll that saw the line up, so the UI can say "the last keys may not have
//! arrived". It can't count keys hc took before it noticed a silent network.
//!
//! # The local connection drops
//!
//! The client dials again with `crates/transport`'s [`Backoff`] (no retry
//! when the transport says it's pointless, [`Event::Failed`]). Meanwhile
//! calls and input fail with [`Error::NotConnected`]; calls in flight fail
//! with [`Error::ConnectionLost`] (they may have happened). Subscriptions
//! get [`Event::Disconnected`], then `Resync { Reconnected }`. Attached
//! terminals are attached again at the size they had ([`Terminal::resize`]
//! is remembered), and their stream gets [`Output::Restored`] followed by a
//! fresh first paint. The hello has its own timeout
//! ([`Options::hello_timeout`]), and a poll unanswered for
//! [`Options::ping_timeout`] counts as a dead connection.

mod addr;
mod client;
mod conn;
mod error;
mod events;
mod frame;
mod terminal;
mod types;

pub use addr::{Addr, Machine};
pub use battleground_transport::Backoff;
pub use client::{Client, Dialer, MIN_VERSION, Options, Subscription};
pub use error::{Error, RpcError};
pub use events::{Change, Event, Filter, Resync};
pub use terminal::{Output, Terminal};
pub use types::{Compat, CoreInfo, Doc, Ensured, Exit, Foreground, Link, Listing, MachineInfo, Reach, Screen, Spec, Status, TerminalInfo, Version};
