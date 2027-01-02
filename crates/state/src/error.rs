//! What a state call can fail with.

use std::fmt;

use battleground_hcclient::Machine;

/// Strings in errors can come from other machines: strip control
/// characters before printing them to a terminal.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Refused before anything was sent: the machine isn't connected
    /// (`silent`: hc calls it connected but it doesn't answer; word it "not
    /// answering"), or hc refused the call before it went. The app undoes the
    /// change on screen.
    DidNotHappen {
        machine: Machine,
        silent: bool,
    },
    /// The write's outcome stayed unknown after retries (the line went
    /// while it was out and didn't come back in time). `bgr` exits 75.
    MayNotHaveBeenSaved {
        what: String,
    },
    /// The region was deleted (its document is `null`).
    RegionDeleted,
    /// A newer schema (`v`): read what can be read, write nothing.
    ReadOnly {
        doc: String,
        v: u64,
    },
    /// Not a document of ours (another `bg`, not an object, no `v`), or on
    /// a machine whose core id isn't unique. Shown, never written.
    Unreadable {
        doc: String,
    },
    /// `bg-sync` was written by another release of the sync library (its
    /// `lib`, cleaned): not decoded, never written. Every machine is
    /// updated together (decision 4 of docs/plans/sync-engine.md).
    OtherLib {
        doc: String,
        lib: String,
    },
    /// `bg-sync`'s snapshot can't be decoded (bad base64, bytes the library
    /// refuses, or a panic inside it, contained): never written over.
    Corrupt {
        doc: String,
        why: String,
    },
    /// The relay can't merge this `bg-sync` with the other machines'
    /// copies: its core's peer id is another core's too, or the sync
    /// library refuses its history (ids already used for other changes), or
    /// it is behind a trim and its own history no longer shows what it
    /// changed. Left out of the merge, never written over.
    Unmergeable {
        doc: String,
        why: String,
    },
    NotFound {
        what: String,
    },
    /// `create_region`/`update_region`: another region on that core has
    /// that name.
    NameTaken,
    /// More than one region on that core has that name (two racing
    /// creates can both win).
    Ambiguous {
        ids: Vec<String>,
    },
    /// `card.tick`: no such line any more (edited or removed).
    ItemGone,
    /// A send would take the mailbox past 768 KiB.
    MailboxFull {
        to: String,
    },
    /// Version conflicts for longer than the conflict budget.
    Busy,
    /// A request this client refuses: `home`'s name or rect, a body past
    /// 64 KiB, an id that isn't one. Mostly refused before anything is
    /// sent, but not always (`type_resume` returns it after its claim
    /// write), so it is not `did_not_happen()`.
    Invalid(String),
    /// A `bg-sync` edit refused before anything was sent: it would take the
    /// document past 1 MiB, or the caller's closure panicked. Always
    /// `did_not_happen()`.
    Refused(String),
    Client(battleground_hcclient::Error),
    /// hc's listing left this connected machine's terminals out (it
    /// answered after hc's ~3 s wait): nothing can be said about who is
    /// there, so nothing was done. Its terminals by id still work.
    Unlisted {
        machine: Machine,
    },
    /// Test hook: an operation stopped where `Options::halt_after_writes`
    /// said, as if the process had died there.
    #[doc(hidden)]
    Halted,
}

impl Error {
    /// The change didn't happen (refused before anything was sent, or a
    /// document it may not write): the caller can undo it on screen.
    pub fn did_not_happen(&self) -> bool {
        matches!(
            self,
            Error::DidNotHappen { .. }
                | Error::Refused(_)
                | Error::ReadOnly { .. }
                | Error::Unreadable { .. }
                | Error::OtherLib { .. }
                | Error::Corrupt { .. }
                | Error::Unmergeable { .. }
                | Error::Client(battleground_hcclient::Error::MachineTooOld { .. })
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::DidNotHappen { machine, silent: true } => write!(f, "{machine} is not answering; nothing was changed"),
            Error::DidNotHappen { machine, silent: false } => write!(f, "{machine} is unreachable; nothing was changed"),
            Error::MayNotHaveBeenSaved { what } => write!(f, "{what} may not have been saved (the line went while it was out)"),
            Error::RegionDeleted => f.write_str("the region was deleted"),
            Error::ReadOnly { doc, v } => write!(f, "{doc} is version {v}, newer than this client; it is read-only here"),
            Error::Unreadable { doc } => write!(f, "{doc} can't be read; it is left as it is"),
            Error::OtherLib { doc, lib } => write!(f, "{doc} was written with {lib}, not {}; it is left as it is (update every machine together)", crate::syncstore::LIB),
            Error::Corrupt { doc, why } => write!(f, "{doc} can't be decoded ({why}); it is left as it is"),
            Error::Unmergeable { doc, why } => write!(f, "{doc} can't be merged with the other copies ({why}); it is left as it is"),
            Error::NotFound { what } => write!(f, "{what} not found"),
            Error::NameTaken => f.write_str("a region by that name is already there"),
            Error::Ambiguous { ids } => write!(f, "more than one region has that name: {}", ids.join(", ")),
            Error::ItemGone => f.write_str("that item isn't on the card any more"),
            Error::MailboxFull { to } => write!(f, "mailbox full: {to}"),
            Error::Busy => f.write_str("too many writers at once; try again"),
            Error::Invalid(m) | Error::Refused(m) => f.write_str(m),
            Error::Client(e) => write!(f, "{e}"),
            Error::Unlisted { machine } => write!(f, "{machine} answered too slowly to be listed (hc waits about 3 s for each machine); nothing was done"),
            Error::Halted => f.write_str("halted (test)"),
        }
    }
}

impl std::error::Error for Error {}

impl From<battleground_hcclient::Error> for Error {
    fn from(e: battleground_hcclient::Error) -> Self {
        Error::Client(e)
    }
}
