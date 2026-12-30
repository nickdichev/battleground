//! ⌘K command palette. Type to filter, ↑↓ and Enter to run, or 1–9 to run
//! one of the numbered rows straight away. Commands that need text (a card's
//! text, a workspace's name, an agent's first prompt) ask for it inline.

use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};

use super::CanvasView;
use super::arrange::Arrangement;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cmd {
    StartAgent,
    StartOrchestrator,
    NewTerminal,
    OpenBrowser,
    TodoCard,
    BlockedCard,
    NoteCard,
    NewWorkspace,
    DeleteWorkspace,
    RemoveExited,
    ToggleSidebar,
    ToggleMinimap,
    NextNeedsYou,
    FitAll,
    LockWorkers,
    MinimizeWorkers,
    ArrangeTidy,
    AddTodoItem,
    ArchiveCards,
    DeleteCards,
    ShowKeys,
    RenameNode,
    MoveNode,
    SwitchProject,
    NewProject,
    RenameProject,
    MoveToProject,
    GoToWidget,
    Settings,
}

pub struct Entry {
    pub cmd: Cmd,
    pub title: &'static str,
    /// Shortcut shown on the right, if the command has one.
    pub keys: &'static str,
    /// Asks for text first, with this prompt.
    pub ask: Option<&'static str>,
}

const fn e(cmd: Cmd, title: &'static str, keys: &'static str, ask: Option<&'static str>) -> Entry {
    Entry { cmd, title, keys, ask }
}

/// In this order, so the tools you use most are 1–9 when nothing's typed.
pub const ENTRIES: &[Entry] = &[
    e(Cmd::StartAgent, "Start agent", "", Some("First prompt for the agent (Enter to skip)")),
    e(Cmd::StartOrchestrator, "Start orchestrator", "", Some("First prompt for the orchestrator (Enter to skip)")),
    e(Cmd::NewTerminal, "New terminal", "⌘T", None),
    e(Cmd::OpenBrowser, "Open browser", "", Some("URL or port (through the focused remote host, if any)")),
    e(Cmd::TodoCard, "Create todo card", "", Some("Items, separated by ;")),
    e(Cmd::BlockedCard, "Create blocked card on focused node", "⌘B", Some("Blocked because")),
    e(Cmd::NewWorkspace, "Create workspace (background area)", "", Some("Workspace name")),
    e(Cmd::ToggleSidebar, "Show / hide agents panel", "⌘\\", None),
    e(Cmd::ToggleMinimap, "Show / hide minimap", "", None),
    e(Cmd::NextNeedsYou, "Go to next node that needs you", "⌘J", None),
    e(Cmd::NoteCard, "Create note card", "", Some("Note")),
    e(Cmd::AddTodoItem, "Add item to focused todo card", "", Some("New item")),
    e(Cmd::FitAll, "Zoom to fit everything", "", None),
    e(Cmd::LockWorkers, "Lock / unlock workers to focused node", "", None),
    e(Cmd::MinimizeWorkers, "Minimize / show focused node's workers", "⌘⇧M", None),
    e(Cmd::ArrangeTidy, "Arrange selection or workers in a grid", "⌘L G", None),
    e(Cmd::RenameNode, "Rename focused terminal", "", Some("New name (empty clears it)")),
    e(Cmd::MoveNode, "Move focused node to workspace", "", None),
    e(Cmd::ArchiveCards, "Archive selected or focused cards", "⌘W", None),
    e(Cmd::DeleteCards, "Delete selected or focused cards for good", "", None),
    e(Cmd::DeleteWorkspace, "Delete workspace in the middle of the view", "", None),
    e(Cmd::SwitchProject, "Switch project", "⌘1–⌘9", Some("Project (empty: Inbox)")),
    e(Cmd::NewProject, "New project", "", Some("Project name")),
    e(Cmd::RenameProject, "Rename project", "", Some("New name for this project")),
    e(Cmd::MoveToProject, "Move focused node to project", "", Some("Project (empty: Inbox)")),
    e(Cmd::GoToWidget, "Go to widget (a source's agent or fleet)", "", Some("Widget name")),
    e(Cmd::Settings, "Settings: sources and the fleet HUD", "⌘,", None),
    e(Cmd::RemoveExited, "Remove exited terminals", "", None),
    e(Cmd::ShowKeys, "Show all keys", "⌘/", None),
];

/// Every query character appears in the title, in order (case-insensitive).
pub fn fuzzy(query: &str, title: &str) -> bool {
    let mut t = title.chars().flat_map(char::to_lowercase);
    query.chars().flat_map(char::to_lowercase).filter(|c| !c.is_whitespace()).all(|q| t.any(|c| c == q))
}

#[derive(Default)]
pub struct Palette {
    query: String,
    cursor: usize,
    /// Waiting for text for this command.
    asking: Option<(Cmd, &'static str)>,
    text: String,
    /// Keeps the cursor's row in view when the list scrolls.
    scroll: gpui::ScrollHandle,
}

impl Palette {
    fn matches(&self) -> Vec<&'static Entry> {
        ENTRIES.iter().filter(|e| fuzzy(&self.query, e.title)).collect()
    }
}

impl CanvasView {
    pub(super) fn toggle_palette(&mut self) {
        self.palette = if self.palette.is_some() { None } else { Some(Palette::default()) };
    }

    /// Keys while the palette is open. It takes them all.
    pub(super) fn handle_palette_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        let m = &ks.modifiers;
        if m.platform && ks.key == "k" {
            self.palette = None;
            return;
        }
        match ks.key.as_str() {
            "escape" if p.asking.is_some() => {
                p.asking = None;
                p.text.clear();
            }
            "escape" => self.palette = None,
            "up" => {
                p.cursor = p.cursor.saturating_sub(1);
                p.scroll.scroll_to_item(p.cursor);
            }
            "down" => {
                p.cursor = (p.cursor + 1).min(p.matches().len().saturating_sub(1));
                p.scroll.scroll_to_item(p.cursor);
            }
            "backspace" if p.asking.is_some() => {
                p.text.pop();
            }
            "backspace" => {
                p.query.pop();
                p.cursor = 0;
            }
            "enter" => {
                if let Some((cmd, _)) = p.asking {
                    let text = std::mem::take(&mut p.text);
                    self.palette = None;
                    self.run_command(cmd, text, cx);
                } else if let Some(entry) = p.matches().get(p.cursor).copied() {
                    self.choose(entry, cx);
                }
            }
            _ if m.platform || m.control => {}
            _ => {
                let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) else { return };
                if p.asking.is_some() {
                    p.text.push_str(ch);
                } else if let Some(d) = ch.parse::<usize>().ok().filter(|d| (1..=9).contains(d)) {
                    // Command names have no digits, so 1–9 always picks a row.
                    if let Some(entry) = p.matches().get(d - 1).copied() {
                        self.choose(entry, cx);
                    }
                } else {
                    p.query.push_str(ch);
                    p.cursor = 0;
                    p.scroll.scroll_to_item(0);
                }
            }
        }
    }

    fn choose(&mut self, entry: &'static Entry, cx: &mut Context<Self>) {
        match (entry.ask, &mut self.palette) {
            (Some(prompt), Some(p)) => {
                p.asking = Some((entry.cmd, prompt));
                p.text.clear();
            }
            _ => {
                self.palette = None;
                self.run_command(entry.cmd, String::new(), cx);
            }
        }
    }

    pub(super) fn run_command(&mut self, cmd: Cmd, text: String, cx: &mut Context<Self>) {
        let focused = self.focused_node;
        match cmd {
            Cmd::StartAgent => self.start_agent(false, text, cx),
            Cmd::StartOrchestrator => self.start_agent(true, text, cx),
            Cmd::OpenBrowser => self.start_browser(text, cx),
            Cmd::NewTerminal => {
                if self.hc.is_some() {
                    let (w, h) = self.last_viewport;
                    let c = self.camera.screen_to_world(gpui::point(w / 2., h / 2.));
                    let m = self.current_machine();
                    self.create_session(m, Some(gpui::point(c.x - 300., c.y - 200.)), cx);
                }
            }
            Cmd::TodoCard => self.add_card("blue", super::cards::todo_from_input(&or(text, "first item")), false, cx),
            Cmd::NoteCard => self.add_card("yellow", or(text, "note"), false, cx),
            Cmd::BlockedCard => self.add_card("red", or(text, "Blocked: don't touch"), true, cx),
            Cmd::NewWorkspace => self.create_workspace(text, cx),
            Cmd::DeleteWorkspace => self.delete_workspace_at_center(cx),
            Cmd::RemoveExited => self.remove_exited(cx),
            Cmd::ToggleSidebar => {
                self.show_sidebar = !self.show_sidebar;
                self.save_prefs(cx);
            }
            Cmd::ToggleMinimap => {
                self.show_minimap = !self.show_minimap;
                self.save_prefs(cx);
            }
            Cmd::NextNeedsYou => self.jump_to_next_attention_now(cx),
            Cmd::FitAll => self.fly_to_fit_all(),
            Cmd::LockWorkers => match focused {
                Some(id) => self.toggle_lock_workers(id),
                None => self.status = "Focus an orchestrator first".into(),
            },
            Cmd::MinimizeWorkers => match focused {
                Some(id) => self.toggle_minimize_workers(id),
                None => self.status = "Focus an orchestrator first".into(),
            },
            Cmd::ArrangeTidy => self.apply_arrangement(Arrangement::Tidy),
            Cmd::AddTodoItem => self.add_todo_item(text, cx),
            Cmd::ArchiveCards => self.archive_cards(self.card_targets(), cx),
            Cmd::DeleteCards => self.delete_cards(self.card_targets(), cx),
            Cmd::ShowKeys => self.show_help = true,
            Cmd::RenameNode => match focused {
                Some(id) => self.rename_terminal(id, text, cx),
                None => self.status = "Focus a terminal first".into(),
            },
            Cmd::MoveNode => match focused {
                Some(id) => self.open_move_menu(id),
                None => self.status = "Focus a node first".into(),
            },
            Cmd::SwitchProject => match self.find_project(&text) {
                Ok(p) => self.switch_project(p, cx),
                Err(e) => self.status = e,
            },
            Cmd::NewProject => self.create_project(text, cx),
            Cmd::RenameProject => self.rename_project(text, cx),
            Cmd::MoveToProject => match (focused, self.find_project(&text)) {
                (None, _) => self.status = "Focus a node first".into(),
                (_, Err(e)) => self.status = e,
                (Some(id), Ok(p)) => self.move_node_to_project(id, p, cx),
            },
            Cmd::GoToWidget => self.go_to_widget(&text, cx),
            Cmd::Settings => self.toggle_settings(),
        }
    }

    pub(super) fn render_palette(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.palette.as_ref()?;
        let accent = theme::c(theme::ACCENT);
        let dim = theme::c(theme::TEXT_FAINT);
        let input = match p.asking {
            Some((_, prompt)) => div()
                .flex()
                .gap_2()
                .child(div().text_color(accent).child(format!("{prompt}:")))
                .child(format!("{}▏", p.text)),
            None if p.query.is_empty() => div().text_color(dim).child("Type a command, or press 1–9▏"),
            None => div().child(format!("{}▏", p.query)),
        };
        let rows = if p.asking.is_some() {
            vec![div().text_color(dim).child("Enter to run · Esc to go back").into_any_element()]
        } else {
            let matches = p.matches();
            if matches.is_empty() {
                vec![div().text_color(dim).child("No matching command").into_any_element()]
            } else {
                matches
                    .into_iter()
                    .enumerate()
                    .map(|(k, entry)| {
                        let selected = k == p.cursor;
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_2()
                            .py_1()
                            .rounded(px(5.))
                            .when(selected, |d| d.bg(rgb(theme::SURFACE_HI)))
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(theme::SURFACE_HI)))
                            .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                v.choose(entry, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .w(px(18.))
                                    .flex_none()
                                    .text_color(if k < 9 { accent } else { dim })
                                    .child(if k < 9 { format!("{}", k + 1) } else { String::new() }),
                            )
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(entry.title))
                            .child(div().flex_none().flex().gap_1().children(entry.keys.split_whitespace().map(super::windows::key_chip)))
                            .into_any_element()
                    })
                    .collect()
            }
        };
        Some(
            div()
                .absolute()
                .top(px(70.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .w(px(520.))
                        .max_w(px((self.last_viewport.0 - 32.).max(240.)))
                        .p_2()
                        .rounded(px(8.))
                        .bg(rgb(theme::PANEL))
                        .border_1()
                        .border_color(rgb(theme::BORDER))
                        .text_size(px(13.))
                        .text_color(rgb(theme::TEXT))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().px_2().py_2().border_b_1().border_color(rgb(theme::BORDER)).overflow_hidden().whitespace_nowrap().child(input))
                        .child(
                            div()
                                .id("palette-rows")
                                .flex()
                                .flex_col()
                                .max_h(px((self.last_viewport.1 - 70. - super::STATUS_H - 80.).max(120.)))
                                .overflow_y_scroll()
                                .track_scroll(&p.scroll)
                                .children(rows),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn or(text: String, default: &str) -> String {
    if text.trim().is_empty() { default.to_string() } else { text.trim().to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_matches_in_order() {
        assert!(fuzzy("", "Start agent"));
        assert!(fuzzy("sta ag", "Start agent"));
        assert!(fuzzy("todo", "Create todo card"));
        assert!(fuzzy("ws", "Create workspace (background area)"));
        assert!(!fuzzy("agent start", "Start agent"));
        // 1–9 always pick rows, so no command may have a digit in its name.
        assert!(ENTRIES.iter().all(|e| !e.title.chars().any(|c| c.is_ascii_digit())));
    }
}
