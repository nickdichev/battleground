//! The user's config (`~/.config/battleground/config.kdl`), read once at start.

use std::sync::OnceLock;

use battleground_config::{Config, Loaded};

static LOADED: OnceLock<Loaded> = OnceLock::new();

pub fn loaded() -> &'static Loaded {
    LOADED.get_or_init(battleground_config::load)
}

pub fn get() -> &'static Config {
    &loaded().config
}
