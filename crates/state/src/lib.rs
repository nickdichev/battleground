//! Battleground's state on herdr-core: regions, layout, cards, mail and
//! session status, as documents and labels on every machine's core.
//! `docs/design/state.md` is the design; this is its code.
//!
//! # API overview (for T5, `bgr`, and T6, the app)
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use battleground_state::*;
//! # use battleground_hcclient::{Client, Machine, Options as HcOptions};
//! # async fn demo(client: Arc<Client>) -> Result<(), Error> {
//! // The app: everything read, kept current, changes told.
//! let (state, events) = State::watch(client.clone(), Options::default()).await?;
//! let canvas = state.canvas(); // one entry per node, regions in draw order
//! while let Some(change) = events.recv().await {
//!     match change {
//!         Change::Resynced | Change::Region { .. } | Change::Regions { .. } => { let _ = state.canvas(); }
//!         Change::Attention { terminal, attention } if attention.needs_user => { /* badge */ }
//!         Change::ResumeOffered { terminal } => { /* a button on the node */ }
//!         Change::ResumeWithdrawn { terminal } => { /* the button goes */ }
//!         _ => {}
//!     }
//! }
//! // `bgr`: reads on demand, never cleans up or repairs.
//! let bgr = State::once(client, Options { pending_expiry: std::time::Duration::from_secs(10), ..Options::default() }).await?;
//! let r = bgr.create_region(&Machine::Local, NewRegion { name: "run 42".into(), rect: (0.0, 0.0, 1400.0, 900.0), ..Default::default() }).await?;
//! # Ok(()) }
//! ```
//!
//! - **Two kinds of client.** [`State::watch`] (the app) reads every
//!   machine's documents, follows hc's events on a thread of its own, and
//!   tells [`Change`]s on [`Events`]; it alone cleans up what is gone,
//!   repairs interrupted moves, writes debounced layout, and places a new
//!   child in its parent's region. [`State::once`] (`bgr`) reads what each
//!   call needs and writes only what it is asked to; [`State::bare`] is
//!   `once` without the first listing of every machine's terminals, for a
//!   hook or a command about one terminal (hc's listing waits ~3 s for a
//!   machine that doesn't answer).
//! - **No runtime.** Every call is `async` and only awaits hcclient's
//!   channels and `async-io` timers: run it on gpui's executor, or under
//!   `futures_lite::future::block_on`.
//! - **Every write is one operation from a fixed list** ([`ops`]), applied
//!   to a fresh read and written at the version read; conflicts are
//!   retried (5 s budget, then [`Error::Busy`]), a write that may have
//!   happened is retried once the line is back (30 s; `bgr` should set 10 s
//!   and exit 75 on [`Error::MayNotHaveBeenSaved`]). [`Error::DidNotHappen`]
//!   and [`Error::did_not_happen`]: undo the change on screen.
//! - **Regions:** [`State::regions`], [`State::find_region`],
//!   [`State::create_region`], [`State::update_region`]
//!   ([`RegionChange`]), [`State::delete_region`]. **Nodes:**
//!   [`State::place`] (a move: target first, then the source),
//!   [`State::remove_entry`], [`State::set_layout`] + [`State::flush`].
//!   Node keys are [`NodeRef`]s (`t/<core id>/t7`, `c/<core id>/3`); get one
//!   with [`State::node_of`] / [`State::card_node`].
//! - **The canvas:** [`State::canvas`] → [`Canvas`]: regions in drawing
//!   order with their [`Access`] (write, dimmed, read-only), each node once
//!   ([`NodeView`]: absolute position or automatic, layout, and what it is:
//!   a terminal, a card, or a placeholder with the entry's `label`),
//!   unplaced nodes, and pinned cards. [`Canvas::drop_target`] says where a
//!   drop lands.
//! - **Cards:** [`State::cards`], [`State::add_card`] (pinned, or into a
//!   region), [`State::update_card`] ([`CardChange`]; tick by text and
//!   occurrence: [`ops::item_ref`] turns "item 3" into that),
//!   [`State::remove_card`].
//! - **Mail:** [`State::send_mail`] (one mailbox per recipient, then the
//!   nudge or injection its harness and attention ask for; reading never
//!   types), [`State::read_mail`] (returns the messages also when marking
//!   them read fails: [`MailRead::marked`]), [`State::mark_read`] (a hook:
//!   read without marking, hand over, then mark exactly those),
//!   [`State::unread`].
//! - **Status:** [`State::attention`] (a pure function, [`attention`]),
//!   [`State::report_hook`], [`State::declare`] ([`Declaration`]),
//!   [`State::mark_seen`], [`State::wait`]. Count only
//!   [`Attention::needs_user`].
//! - **Resume fallback:** [`State::set_restore`] (the hook),
//!   [`State::resume_offered`], [`State::resume`] (a click: type, or
//!   dismiss), [`State::resume_all`]. Nothing types by itself.
//!
//! # Where callers start
//!
//! **T5 (`bgr`):** `State::once` with `pending_expiry` 10 s; exit 75 on
//! [`Error::MayNotHaveBeenSaved`]. `bgr region create|list|set|move` →
//! [`State::create_region`] / [`State::regions`] (members it can't reach
//! are [`NodeWhat::Placeholder`]s with their `label`) / [`State::update_region`]
//! / [`State::place`] with `None` (or [`State::remove_entry`]). `bgr spawn
//! --region R [--at X,Y]` → create the terminal (hcclient `Spec::parent =
//! Parent::Caller($HC_TERMINAL_ID)`, `outlive_parent` unless
//! `--die-with-parent`), then [`State::place`]. `bgr hook` →
//! [`State::report_hook`] (`new_turn` on `UserPromptSubmit` and a `Stop`
//! that hands over mail) and [`State::set_restore`]; `bgr need-user` /
//! `bgr waiting [--for]` / `--clear` → [`State::declare`]; `bgr seen` →
//! [`State::mark_seen`]; `bgr wait` → [`State::wait`]; `bgr mail` →
//! [`State::send_mail`] / [`State::read_mail`]; `bgr card` →
//! [`State::add_card`] / [`State::update_card`] / [`State::remove_card`].
//! Never [`State::resume`].
//!
//! **T6 (the app):** `State::watch`; draw [`State::canvas`] and redraw on
//! [`Change`]s; count only [`Attention::needs_user`]; draw `waiting`
//! ([`Attention::waiting_on`]) and `done · t3 has it`
//! ([`Attention::reports_to`]) apart from `done`; [`State::mark_seen`] on
//! focus; a resume button on [`Change::ResumeOffered`] (until
//! [`Change::ResumeWithdrawn`]) → [`State::resume`],
//! "resume all" → [`State::resume_all`]; drags → [`Canvas::drop_target`] then
//! [`State::place`] (on [`Error::did_not_happen`], move it back); nudges and
//! resizes → [`State::set_layout`], and [`State::flush`] on quit; camera and
//! panels → [`State::set_view`] at most once a second. Draw attention from the
//! latest [`Change::Attention`] per terminal, not by calling
//! [`State::attention`] per node per frame (each call clones every record).
//!
//! Strings from documents and labels are untrusted: `bgr` strips control
//! characters before printing them ([`clean`]); the app draws them as text
//! only.

pub mod attention;
pub mod canvas;
pub mod doc;
mod engine;
mod error;
mod import;
pub mod keys;
pub mod labels;
pub mod launch;
pub mod ops;
pub mod rank;
pub mod resume;

#[cfg(test)]
mod proptests;
mod relay;
mod state;
pub mod syncmodel;
pub mod syncstore;
mod trim;
mod watch;

pub use attention::{Attention, Shown, TurnEnd, Until, WaitingOn};
pub use canvas::{Access, Canvas, CardView, KIND_PROJECT, Layout, META_KIND, META_PROJECT, NodeView, NodeWhat, RegionView, Why, project_meta};
pub use error::Error;
pub use keys::{CardRef, NodeRef, RegionKey};
pub use labels::Declaration;
/// The sync library, at the exact release `bg-sync` is written with
/// ([`syncstore::LIB`]): use this one, never a pin of your own.
pub use loro;
pub use ops::{CardChange, RegionChange};
pub use state::{Address, Change, Delivery, Events, LayoutChange, Mail, MailRead, NewCard, NewRegion, Options, Sent, State, clean, invisible, typing_if};
