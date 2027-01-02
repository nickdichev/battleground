//! `bg-signoz`: SigNoz as a Battleground source (`docs/design/signoz.md`).
//!
//! SigNoz has a REST API and no way to push, and it is someone else's
//! product, so it can't speak Battleground's source protocol. This program
//! speaks for it: Battleground starts it with `command=` and trades Phoenix
//! frames with it, one per line, on stdin and stdout. Meanwhile it polls
//! SigNoz's rule list and sends one `alert` record per rule that is firing,
//! pending or recovering, and one more when a rule stops being listed.
//!
//! ```kdl
//! source "signoz" topic="signoz" command="bg-signoz --url https://<tenant>.us2.signoz.cloud --key-env SIGNOZ_API_KEY"
//! ```
//!
//! - [`rules`] reads SigNoz's answer; [`track`] turns successive polls into
//!   the records to send. Both are pure, so they are tested on their own.
//! - [`api`] is the HTTP call (blocking `ureq`: no async runtime).
//! - [`adapter`] is the protocol: the join, pushes, and ending the session
//!   with a reason when SigNoz stops answering, so a connected source always
//!   means fresh data.
//!
//! It never writes to stderr after it starts: `bgr` starts it too, and its
//! stderr would land in the user's terminal.

pub mod adapter;
pub mod api;
pub mod rules;
pub mod track;

/// Unix seconds now.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
