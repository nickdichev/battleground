//! The app's colors: the color scheme on screen, read by every render.
//!
//! A scheme's tokens (`battleground_config::Colors`, listed with what each
//! colors in `docs/design/themes.md`) are plain `0xRRGGBB` values for
//! `gpui::rgb`; [`c`] makes an `Hsla` when an opacity is wanted. [`t`] is the
//! scheme now: a load of one pointer, cheap enough for every element of every
//! frame. [`set`] swaps it at runtime (⌘K → Color scheme…); the old one is
//! leaked, so a `&'static` handed out before stays valid (a few hundred
//! bytes per switch). Terminals notice through [`generation`].
//!
//! Which scheme: the one picked in the app (`bg-view` `theme`), else the
//! config's `theme`, else `battleground-dark`; the config's `colors { }`
//! go on top of whichever it is.

use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use battleground_config::theme::DEFAULT_SCHEME;
use gpui::{Hsla, rgb};

pub use battleground_config::Colors as Theme;

static CURRENT: AtomicPtr<Theme> = AtomicPtr::new(std::ptr::null_mut());
static GENERATION: AtomicU64 = AtomicU64::new(0);
static NAME: Mutex<String> = Mutex::new(String::new());

#[cfg(test)]
thread_local! {
    /// Tests only: the scheme this thread sees instead of the one on screen
    /// (see [`pin_default_for_test`]).
    static PINNED: std::cell::Cell<Option<&'static Theme>> = const { std::cell::Cell::new(None) };
}

/// Tests only: from now on this thread sees the built-in default scheme,
/// without the config's `colors { }`, whatever the owner's config says and
/// whichever scheme another test switches to meanwhile. The frame goldens
/// (`src/terminal/golden.rs`) use it; each test runs on a thread of its own.
#[cfg(test)]
pub fn pin_default_for_test() {
    static DEFAULT: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
    PINNED.set(Some(DEFAULT.get_or_init(battleground_config::theme::default_colors)));
}

/// Tests only: keeps tests that switch the scheme, or read it and need it to
/// stay put, apart. The scheme on screen is the process's (`set` and
/// `refresh` change it for every thread), so a test that calls `set` or
/// `refresh`, or compares something with the scheme it sees, holds the guard
/// for its whole body; tests run at once otherwise. A test that only pins the
/// default ([`pin_default_for_test`]) needs no guard. Taken without
/// poisoning: one failed test does not fail the rest.
#[cfg(test)]
pub fn switching_lock() -> std::sync::MutexGuard<'static, ()> {
    static SWITCHING: Mutex<()> = Mutex::new(());
    SWITCHING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The scheme on screen.
pub fn t() -> &'static Theme {
    #[cfg(test)]
    if let Some(pinned) = PINNED.get() {
        return pinned;
    }
    let p = CURRENT.load(Ordering::Acquire);
    if !p.is_null() {
        // SAFETY: only ever set from `Box::leak`, never freed.
        return unsafe { &*p };
    }
    let name = crate::settings::get().theme.clone().unwrap_or_else(|| DEFAULT_SCHEME.into());
    let fresh = Box::into_raw(Box::new(build(&name)));
    match CURRENT.compare_exchange(std::ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => {
            *NAME.lock().unwrap() = name;
            // SAFETY: just leaked.
            unsafe { &*fresh }
        }
        Err(other) => {
            // SAFETY: `fresh` was never shared; `other` is leaked like any other.
            drop(unsafe { Box::from_raw(fresh) });
            // SAFETY: `other` was leaked by the winning call and is never freed.
            unsafe { &*other }
        }
    }
}

/// `name`'s colors with the config's `colors { }` on top (an unknown name:
/// the default scheme's).
fn build(name: &str) -> Theme {
    let loaded = crate::settings::loaded();
    let mut colors = loaded
        .schemes
        .iter()
        .find(|s| s.name == name)
        .or_else(|| loaded.schemes.iter().find(|s| s.name == DEFAULT_SCHEME))
        .map(|s| s.colors.clone())
        .unwrap_or_else(battleground_config::theme::default_colors);
    colors.apply(&loaded.config.colors);
    colors
}

/// Show scheme `name`. False (and nothing changes) if there is none.
pub fn set(name: &str) -> bool {
    if !names().iter().any(|n| n == name) {
        return false;
    }
    show(name);
    true
}

fn show(name: &str) {
    t();
    let fresh: &'static mut Theme = Box::leak(Box::new(build(name)));
    CURRENT.store(fresh, Ordering::Release);
    *NAME.lock().unwrap() = name.to_string();
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// After the config is read again: the scheme on screen is built again (the
/// file's `colors { }` may have changed); one that is gone gives way to the
/// file's `theme`, else the default.
pub fn refresh() {
    // A test thread with the default pinned leaves the process-wide scheme
    // alone (another test may be looking at it).
    #[cfg(test)]
    if PINNED.get().is_some() {
        return;
    }
    let names = names();
    let mut name = current();
    if !names.contains(&name) {
        name = crate::settings::get().theme.clone().filter(|t| names.contains(t)).unwrap_or_else(|| DEFAULT_SCHEME.into());
    }
    show(&name);
}

/// The scheme on screen's name.
pub fn current() -> String {
    t();
    NAME.lock().unwrap().clone()
}

/// The schemes to choose from: built-ins, then the user's.
pub fn names() -> Vec<String> {
    crate::settings::loaded().schemes.iter().map(|s| s.name.clone()).collect()
}

/// Goes up by one each time the scheme changes.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// A token as `Hsla`, for `.opacity()`.
pub fn c(token: u32) -> Hsla {
    rgb(token).into()
}

/// A color by its role, for things that keep a color (a node's accent) and
/// must follow a change of scheme.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Ok,
    Warn,
    Err,
    Info,
    TextDim,
    TextFaint,
    CardYellow,
    CardBlue,
    CardRed,
    CardGreen,
}

impl Tone {
    pub fn token(self) -> u32 {
        let t = t();
        match self {
            Tone::Ok => t.ok,
            Tone::Warn => t.warn,
            Tone::Err => t.err,
            Tone::Info => t.info,
            Tone::TextDim => t.text_dim,
            Tone::TextFaint => t.text_faint,
            Tone::CardYellow => t.card_yellow,
            Tone::CardBlue => t.card_blue,
            Tone::CardRed => t.card_red,
            Tone::CardGreen => t.card_green,
        }
    }

    pub fn hsla(self) -> Hsla {
        c(self.token())
    }
}

/// A card's color by the name its document gives (`yellow` for any other).
pub fn card_tone(name: &str) -> Tone {
    match name {
        "red" => Tone::CardRed,
        "green" => Tone::CardGreen,
        "blue" => Tone::CardBlue,
        _ => Tone::CardYellow,
    }
}

/// A workspace's saved color (`#rrggbb`) as shown: one of any built-in
/// scheme's workspace colors is that slot of this scheme's (so workspaces
/// follow a change of scheme); any other is itself.
pub fn workspace_color(saved: u32) -> u32 {
    let t = t();
    if t.workspaces.is_empty() {
        return saved;
    }
    crate::settings::loaded().schemes.iter().find_map(|s| s.colors.workspaces.iter().position(|&w| w == saved)).map(|i| t.workspaces[i % t.workspaces.len()]).unwrap_or(saved)
}
