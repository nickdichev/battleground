//! The infinite canvas: camera, nodes, dragging, camera hotkeys, and routing
//! mouse/keyboard/IME input into terminal nodes.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Entity, FocusHandle, Focusable, Hsla, InputHandler, KeyDownEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, Size, UTF16Selection, Window, canvas, div, fill, point, prelude::*, px, rgb,
    size,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use battleground_hcclient::{Addr, Client, TerminalInfo};
use battleground_state::{Access, Attention, CardRef, CardView, NodeRef, RegionKey, State};

use crate::camera::{Camera, CameraFlight};
use crate::terminal::{self, TerminalSession};
use crate::theme;
use crate::ui::chip::{Chip, Look};
use crate::ui::icon_button::IconButton;
use crate::ui::text::{TextSize, TextStyle as _};

use input_keys::TerminalInput;
pub use model::*;
use render::grip;

mod appearance;
mod arrange;
mod ask;
mod attention;
mod cardedit;
mod cards;
mod choose;
mod deploys;
mod deploys_act;
mod desk;
mod fleet;
mod fleetviz;
#[cfg(test)]
mod harness;
mod hosts;
mod hosts_attach;
mod hosts_create;
mod hosts_keys;
mod input_keys;
mod input_mouse;
mod links;
mod machines;
mod model;
mod nav;
mod nodemenu;
mod palette;
mod panels;
mod panics;
mod prefs;
mod projects;
mod render;
#[cfg(feature = "screenshot")]
mod scenes;
mod sessions;
mod settings;
mod sidefold;
mod sidemenu;
mod sideorder;
mod sizes;
mod splits;
mod sync;
#[cfg(test)]
mod tests;
mod transfer;
mod wfilter;
mod widgets;
mod windows;
mod workspaces;
mod writes;
