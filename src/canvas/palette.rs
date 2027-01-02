//! ⌘K command palette. Type to filter, ↑↓ and Enter to run, or 1–9 to run
//! one of the numbered rows straight away. Commands that need text (a card's
//! text, a workspace's name, an agent's first prompt) ask for it inline.

use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};

use super::CanvasView;
use super::arrange::Arrangement;
use super::ask::{AskRow, Draft};
use super::cardedit::Editing;
use super::choose::Pick;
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
    /// The focused (or asking) decision card: answer in your words.
    DeskOwnWords,
    /// The focused (or asking) decision card: send it back with a question.
    DeskSendBack,
    /// The focused (or asking) target card: request staging of a commit.
    DeployStagingCommit,
    DeleteCards,
    ShowKeys,
    RenameNode,
    /// The focused terminal's box and its program's size put right again.
    RefitTerminal,
    MoveNode,
    SwitchProject,
    NewProject,
    RenameProject,
    MoveToProject,
    GoToWidget,
    /// A source's widget on the canvas on screen: a list of sources, then filters (`choose.rs`).
    AddWidget,
    /// Ask for the focused widget's filter (the current one filled in).
    AskWidgetFilter,
    /// The focused widget's pins taken out (or those of the widget the focused item is in).
    ResetWidgetLayout,
    /// The focused item's pin taken out: back to its slot.
    UnpinItem,
    /// The focused thing placed on its own: its entry removed, back in its widgets.
    UnplaceItem,
    /// The filter typed for a widget (only from that ask line).
    FilterWidget,
    Settings,
    SplitRow,
    SplitColumn,
    CloseSplit,
    OtherSplit,
    ColorScheme,
    /// Pick an askable agent, then ask it one question (`ask.rs`).
    AskAgent,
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
    e(Cmd::StartAgent, "Start agent…", "", None),
    e(Cmd::StartOrchestrator, "Start orchestrator…", "", None),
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
    e(Cmd::SplitRow, "Split side by side", "⌘D", None),
    e(Cmd::SplitColumn, "Split stacked", "⌘⇧D", None),
    e(Cmd::OtherSplit, "Go to the other split", "⌘[ ⌘]", None),
    e(Cmd::CloseSplit, "Close this split", "⌘⇧W", None),
    e(Cmd::LockWorkers, "Lock / unlock workers to focused node", "", None),
    e(Cmd::MinimizeWorkers, "Minimize / show focused node's workers", "⌘⇧M", None),
    e(Cmd::ArrangeTidy, "Arrange selection or workers in a grid", "⌘L G", None),
    e(Cmd::RenameNode, "Rename focused terminal", "", Some("New name (empty clears it)")),
    e(Cmd::RefitTerminal, "Refit focused terminal (redraw it at its size)", "", None),
    e(Cmd::MoveNode, "Move focused node to workspace", "", None),
    e(Cmd::ArchiveCards, "Archive selected or focused cards", "⌘W", None),
    e(Cmd::DeleteCards, "Delete selected or focused cards for good", "", None),
    e(Cmd::DeleteWorkspace, "Delete workspace in the middle of the view", "", None),
    e(Cmd::SwitchProject, "Switch project", "⌘1–⌘9", Some("Project (empty: Inbox)")),
    e(Cmd::NewProject, "New project", "", Some("Project name")),
    e(Cmd::RenameProject, "Rename project", "", Some("New name for this project")),
    e(Cmd::MoveToProject, "Move focused node to project", "", Some("Project (empty: Inbox)")),
    e(Cmd::GoToWidget, "Go to widget (a source's agent or fleet)", "", Some("Widget name")),
    e(Cmd::AddWidget, "Add widget to this canvas…", "", None),
    e(Cmd::AskWidgetFilter, "Filter focused widget", "", None),
    e(Cmd::ResetWidgetLayout, "Reset focused widget's layout (unpin its items)", "", None),
    e(Cmd::UnpinItem, "Put focused item back in its widget slot", "", None),
    e(Cmd::UnplaceItem, "Put focused item placed on its own back in its widgets", "", None),
    e(Cmd::Settings, "Settings: sources, the fleet HUD and appearance", "⌘,", None),
    e(Cmd::ColorScheme, "Color scheme…", "", None),
    e(Cmd::AskAgent, "Ask agent…", "", None),
    e(Cmd::RemoveExited, "Remove exited terminals", "", None),
    e(Cmd::ShowKeys, "Show all keys", "⌘/", None),
    e(Cmd::DeskOwnWords, "Answer focused decision in your own words", "w", Some("Your answer, in your words")),
    e(Cmd::DeskSendBack, "Send focused decision back to its agent", "r", Some("Send back: what the agent should answer first")),
    e(Cmd::DeployStagingCommit, "Request staging on focused target", "", Some("Request staging: the full commit SHA")),
];

pub use crate::ui::pick::fuzzy;
use crate::ui::pick::one_line;

#[derive(Default)]
pub struct Palette {
    query: String,
    cursor: usize,
    /// Waiting for text for this command.
    asking: Option<(Cmd, &'static str)>,
    /// What was chosen from lists before this ask line (the machine for
    /// an agent, the source for a widget): Enter hands it the text.
    then: Option<Pick>,
    text: String,
    /// Picking a color scheme (⌘K → Color scheme…): the one shown before,
    /// put back on Esc. The rows are schemes and moving over one shows it.
    schemes: Option<String>,
    /// Picking an agent to ask (⌘K → Ask agent…): the rows, when there is
    /// more than one and none is chosen yet.
    agents: Option<Vec<AskRow>>,
    /// The agent being asked: the ask line is for it.
    target: Option<AskRow>,
    /// Keeps the cursor's row in view when the list scrolls.
    scroll: gpui::ScrollHandle,
}

impl Palette {
    fn matches(&self) -> Vec<&'static Entry> {
        ENTRIES.iter().filter(|e| fuzzy(&self.query, e.title)).collect()
    }

    fn scheme_matches(&self) -> Vec<String> {
        crate::theme::names().into_iter().filter(|n| fuzzy(&self.query, n)).collect()
    }

    /// The list of agents to ask, open.
    pub(super) fn picking_agent(rows: Vec<AskRow>) -> Palette {
        Palette { agents: Some(rows), ..Palette::default() }
    }

    /// The ask line for `row`; `list` is the list Esc goes back to.
    pub(super) fn asking_agent(row: AskRow, list: Option<Vec<AskRow>>) -> Palette {
        Palette { agents: list, asking: Some((Cmd::AskAgent, "Ask")), target: Some(row), ..Palette::default() }
    }

    /// The same line with `text` typed (a refused ask's, or a scene's).
    pub(super) fn with_text(mut self, text: &str) -> Palette {
        self.text = text.into();
        self
    }

    /// Esc on an ask line: back to the list, if there was one. The user
    /// cleared this agent's question, so its kept draft goes too; another
    /// agent's draft stays.
    fn leave_ask_line(&mut self, draft: &mut Draft) {
        if let Some(t) = &self.target {
            draft.clear_for(t);
        }
        self.asking = None;
        self.target = None;
        self.then = None;
        self.text.clear();
    }

    /// ⌫ a character, ⌥⌫ a word, ⌘⌫ the whole line. Emptying an agent's ask
    /// line clears that agent's kept draft, never another's.
    fn backspace(&mut self, m: &gpui::Modifiers, draft: &mut Draft) {
        let asking = self.asking.is_some();
        let line = if asking { &mut self.text } else { &mut self.query };
        if m.platform {
            line.clear();
        } else if m.alt {
            let keep = line.trim_end().rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
            line.truncate(keep);
        } else {
            line.pop();
        }
        if !asking {
            self.move_to(0);
        } else if let Some(t) = self.target.as_ref().filter(|_| self.text.is_empty()) {
            draft.clear_for(t);
        }
    }

    /// Choosing from the agent list (no one chosen yet).
    fn picks_agent(&self) -> bool {
        self.agents.is_some() && self.target.is_none()
    }

    pub(super) fn agent_matches(&self) -> Vec<AskRow> {
        self.agents.iter().flatten().filter(|r| fuzzy(&self.query, &r.title)).cloned().collect()
    }

    fn len(&self) -> usize {
        if self.schemes.is_some() { self.scheme_matches().len() } else { self.matches().len() }
    }

    /// Put the cursor on row `k` and scroll it into view.
    fn move_to(&mut self, k: usize) {
        self.cursor = k;
        self.scroll.scroll_to_item(k);
    }

    /// The row digit `d` (1–9) picks: 1 is the cursor's row, 2–9 the ones
    /// below it, so the numbers move with the cursor.
    fn row_for(&self, d: usize) -> usize {
        self.cursor + d - 1
    }

    /// Row `k`'s digit, when it has one.
    fn digit(&self, k: usize) -> Option<usize> {
        (self.cursor..self.cursor + 9).contains(&k).then(|| k - self.cursor + 1)
    }
}

impl CanvasView {
    pub(super) fn toggle_palette(&mut self) {
        self.palette = if self.palette.is_some() { None } else { Some(Palette::default()) };
    }

    /// Open the palette straight at a command's ask line.
    pub(super) fn open_palette_asking(&mut self, cmd: Cmd, prompt: &'static str) {
        self.palette = Some(Palette { asking: Some((cmd, prompt)), ..Palette::default() });
    }

    /// Open the palette at an ask line for what was chosen from a list
    /// (`then`): Enter hands it the text (`chosen_with_text`).
    pub(super) fn open_palette_then(&mut self, cmd: Cmd, prompt: &'static str, then: Pick) {
        self.chooser = None;
        self.palette = Some(Palette { asking: Some((cmd, prompt)), then: Some(then), ..Palette::default() });
    }

    /// The same, with the line already holding `text` (a filter to edit).
    pub(super) fn open_palette_asking_with(&mut self, cmd: Cmd, prompt: &'static str, text: String) {
        self.palette = Some(Palette { asking: Some((cmd, prompt)), text, ..Palette::default() });
    }

    /// Keys while the palette is open. It takes them all.
    pub(super) fn handle_palette_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        if p.schemes.is_some() {
            self.handle_scheme_key(ks, cx);
            return;
        }
        if p.picks_agent() {
            self.handle_agent_key(ks, cx);
            return;
        }
        let m = &ks.modifiers;
        if m.platform && ks.key == "k" {
            self.palette = None;
            return;
        }
        match ks.key.as_str() {
            // From an agent's ask line: back to the list, if there was one.
            "escape" if p.asking.is_some() => p.leave_ask_line(&mut self.fleet.ask_draft),
            "escape" => self.palette = None,
            "up" => p.move_to(p.cursor.saturating_sub(1)),
            "down" => p.move_to((p.cursor + 1).min(p.len().saturating_sub(1))),
            "backspace" => p.backspace(m, &mut self.fleet.ask_draft),
            "v" if m.platform => {
                let Some(t) = cx.read_from_clipboard().and_then(|c| c.text()) else { return };
                let t = one_line(&t);
                if p.asking.is_some() {
                    p.text.push_str(&t);
                } else {
                    p.query.push_str(&t);
                    p.move_to(0);
                }
            }
            "enter" => {
                if let (Some((Cmd::AskAgent, _)), Some(row)) = (p.asking, p.target.clone()) {
                    // Not sent (source down, nothing typed): the palette and the text stay.
                    let text = p.text.clone();
                    if self.send_ask(&row, &text, cx) {
                        self.palette = None;
                    }
                } else if let (Some(_), Some(pick)) = (p.asking, p.then.clone()) {
                    let text = std::mem::take(&mut p.text);
                    self.palette = None;
                    self.chosen_with_text(pick, text, cx);
                } else if let Some((cmd, _)) = p.asking {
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
                    if let Some(entry) = p.matches().get(p.row_for(d)).copied() {
                        self.choose(entry, cx);
                    }
                } else {
                    p.query.push_str(ch);
                    p.move_to(0);
                }
            }
        }
    }

    /// Keys while picking a color scheme: ↑↓ show one, Enter (or 1–9)
    /// keeps it, Esc puts the one before back.
    fn handle_scheme_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        let m = &ks.modifiers;
        let mut show: Option<String> = None;
        let mut keep: Option<String> = None;
        match ks.key.as_str() {
            "escape" => {
                let before = p.schemes.take().unwrap_or_default();
                self.palette = None;
                self.set_scheme(&before, false, cx);
                return;
            }
            _ if m.platform && ks.key == "k" => {
                let before = p.schemes.take().unwrap_or_default();
                self.palette = None;
                self.set_scheme(&before, false, cx);
                return;
            }
            "up" | "down" => {
                let n = p.scheme_matches().len();
                p.move_to(if ks.key == "up" { p.cursor.saturating_sub(1) } else { (p.cursor + 1).min(n.saturating_sub(1)) });
                show = p.scheme_matches().get(p.cursor).cloned();
            }
            "backspace" => {
                p.query.pop();
                p.move_to(0);
                show = p.scheme_matches().first().cloned();
            }
            "enter" => keep = p.scheme_matches().get(p.cursor).cloned(),
            _ if m.platform || m.control => {}
            _ => {
                let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) else { return };
                match ch.parse::<usize>().ok().filter(|d| (1..=9).contains(d)) {
                    Some(d) => keep = p.scheme_matches().get(p.row_for(d)).cloned(),
                    None => {
                        p.query.push_str(ch);
                        p.move_to(0);
                        show = p.scheme_matches().first().cloned();
                    }
                }
            }
        }
        if let Some(name) = keep {
            self.palette = None;
            self.set_scheme(&name, true, cx);
        } else if let Some(name) = show {
            self.set_scheme(&name, false, cx);
        }
    }

    /// Keys while picking an agent to ask: type to filter (digits too, agent
    /// names have them), ↑↓, Enter, Esc back to the commands.
    fn handle_agent_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        let m = &ks.modifiers;
        match ks.key.as_str() {
            "escape" => self.palette = None,
            _ if m.platform && ks.key == "k" => self.palette = None,
            "up" => p.move_to(p.cursor.saturating_sub(1)),
            "down" => p.move_to((p.cursor + 1).min(p.agent_matches().len().saturating_sub(1))),
            "backspace" => {
                if m.platform {
                    p.query.clear();
                } else {
                    p.query.pop();
                }
                p.move_to(0);
            }
            "v" if m.platform => {
                let Some(t) = cx.read_from_clipboard().and_then(|c| c.text()) else { return };
                p.query.push_str(&one_line(&t));
                p.move_to(0);
            }
            "enter" => {
                if let Some(row) = p.agent_matches().get(p.cursor).cloned() {
                    self.pick_agent(row);
                }
            }
            _ if m.platform || m.control => {}
            _ => {
                let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) else { return };
                p.query.push_str(ch);
                p.move_to(0);
            }
        }
    }

    /// A row chosen: its ask line, with the list behind it.
    fn pick_agent(&mut self, row: AskRow) {
        let list = self.palette.as_mut().and_then(|p| p.agents.take());
        self.palette = Some(Palette::asking_agent(row, list));
    }

    fn ask_pick_rows(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme::t();
        let dim = theme::c(t.text_faint);
        let rows = p.agent_matches();
        if rows.is_empty() {
            return vec![div().text_color(dim).child("No matching agent").into_any_element()];
        }
        let mut out: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(k, row)| {
                let title = row.title.clone();
                div()
                    .flex()
                    .items_center()
                    .px_2()
                    .py_1()
                    .rounded(px(5.))
                    .when(k == p.cursor, |d| d.bg(rgb(t.surface_hi)))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(t.surface_hi)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.pick_agent(row.clone());
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(title))
                    .into_any_element()
            })
            .collect();
        out.push(div().px_2().pt_1().text_size(px(11.)).text_color(dim).child("Type to filter · Enter to choose · Esc to go back").into_any_element());
        out
    }

    /// The scheme list's rows.
    fn scheme_rows(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = theme::t();
        let (accent, dim) = (theme::c(t.accent), theme::c(t.text_faint));
        let saved = p.schemes.clone().unwrap_or_default();
        let names = p.scheme_matches();
        if names.is_empty() {
            return vec![div().text_color(dim).child("No matching color scheme").into_any_element()];
        }
        let mut rows: Vec<AnyElement> = names
            .into_iter()
            .enumerate()
            .map(|(k, name)| {
                let pick = name.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_1()
                    .rounded(px(5.))
                    .when(k == p.cursor, |d| d.bg(rgb(t.surface_hi)))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(t.surface_hi)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.palette = None;
                            v.set_scheme(&pick, true, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(div().w(px(18.)).flex_none().text_color(accent).child(p.digit(k).map(|d| d.to_string()).unwrap_or_default()))
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(name.clone()))
                    .when(name == saved, |d| d.child(div().flex_none().text_size(px(11.)).text_color(dim).child("current")))
                    .child(super::appearance::swatch(&name))
                    .into_any_element()
            })
            .collect();
        rows.push(div().px_2().pt_1().text_size(px(11.)).text_color(dim).child("↑↓ to try one · Enter to keep it · Esc to put it back").into_any_element());
        rows
    }

    fn choose(&mut self, entry: &'static Entry, cx: &mut Context<Self>) {
        // Picked from the list: a decision command acts on the focused card.
        self.desk.asking = None;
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
            Cmd::StartAgent => self.open_start_agent(false, None),
            Cmd::StartOrchestrator => self.open_start_agent(true, None),
            Cmd::OpenBrowser => self.start_browser(text, cx),
            Cmd::NewTerminal => {
                if self.hc.is_some() {
                    let (w, h) = self.last_viewport;
                    let c = self.camera.screen_to_world(gpui::point(w / 2., h / 2.));
                    let m = self.current_machine();
                    self.create_session(m, Some(gpui::point(c.x - 300., c.y - 200.)), cx);
                }
            }
            // Typed into once made: more items, or the text when none was given.
            Cmd::TodoCard => self.add_card_then("blue", super::cards::todo_from_input(&text), false, Some(Editing::NewItem), cx),
            Cmd::NoteCard if text.trim().is_empty() => self.add_card_then("yellow", "note".into(), false, Some(Editing::Body), cx),
            Cmd::NoteCard => self.add_card("yellow", text, false, cx),
            Cmd::BlockedCard if text.trim().is_empty() => self.add_card_then("red", super::hosts::BLOCKED_STAND_IN.into(), true, Some(Editing::Body), cx),
            Cmd::BlockedCard => self.add_card("red", text, true, cx),
            Cmd::NewWorkspace => self.create_workspace(text, cx),
            Cmd::DeleteWorkspace => self.ask_delete_workspace_at_center(cx),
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
            Cmd::SplitRow => self.open_split(super::splits::Dir::Row, cx),
            Cmd::SplitColumn => self.open_split(super::splits::Dir::Column, cx),
            Cmd::CloseSplit => self.close_split(cx),
            Cmd::OtherSplit => {
                let second = !self.second_active();
                self.focus_split(second, cx);
            }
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
            Cmd::DeleteCards => self.ask_delete_cards(self.card_targets()),
            Cmd::ShowKeys => self.show_help = true,
            Cmd::RenameNode => match focused {
                Some(id) => self.rename_terminal(id, text, cx),
                None => self.status = "Focus a terminal first".into(),
            },
            Cmd::RefitTerminal => match focused {
                Some(id) => self.refit_terminal(id, cx),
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
            Cmd::AddWidget => self.open_add_widget(None),
            Cmd::FilterWidget => self.widget_filter_typed(text),
            Cmd::AskWidgetFilter => match focused {
                Some(id) => self.ask_widget_filter(id),
                None => self.status = "Focus a widget (its header) or something in one first".into(),
            },
            Cmd::ResetWidgetLayout => match focused {
                Some(id) => self.reset_widget_layout(id),
                None => self.status = "Focus a widget (its header) or something in one first".into(),
            },
            Cmd::UnpinItem => match focused {
                Some(id) => self.unpin_item(id),
                None => self.status = "Focus something pinned in a widget first".into(),
            },
            Cmd::UnplaceItem => match focused {
                Some(id) => self.back_in_widgets(id),
                None => self.status = "Focus something placed on its own first".into(),
            },
            Cmd::Settings => self.toggle_settings(),
            Cmd::ColorScheme => {
                let now = crate::theme::current();
                let at = crate::theme::names().iter().position(|n| *n == now).unwrap_or(0);
                let mut p = Palette { schemes: Some(now), ..Default::default() };
                p.move_to(at);
                self.palette = Some(p);
            }
            Cmd::AskAgent => self.open_ask_picker(),
            Cmd::DeskOwnWords | Cmd::DeskSendBack => self.desk_typed(cmd, text, cx),
            Cmd::DeployStagingCommit => self.deploy_typed(text, cx),
        }
    }

    pub(super) fn render_palette(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.palette.as_ref()?;
        let accent = theme::c(theme::t().accent);
        let dim = theme::c(theme::t().text_faint);
        let input = match p.asking {
            _ if p.schemes.is_some() => div().flex().gap_2().child(div().text_color(accent).child("Color scheme:")).child(format!("{}▏", p.query)),
            _ if p.picks_agent() => div().flex().gap_2().child(div().text_color(accent).child("Ask agent:")).child(format!("{}▏", p.query)),
            // An ask line names its agent and machine: that gets a line of its
            // own and the question wraps under it.
            Some(_) if p.target.is_some() => {
                let t = p.target.as_ref().map(|t| format!("Ask {} on {}:", t.agent, t.machine)).unwrap_or_default();
                div().flex().flex_col().child(div().text_color(accent).child(t)).child(div().whitespace_normal().child(format!("{}▏", p.text)))
            }
            Some((_, prompt)) => div().flex().gap_2().child(div().text_color(accent).child(format!("{prompt}:"))).child(format!("{}▏", p.text)),
            None if p.query.is_empty() => div().text_color(dim).child("Type a command, or press 1–9▏"),
            None => div().child(format!("{}▏", p.query)),
        };
        let rows = if p.schemes.is_some() {
            self.scheme_rows(p, cx)
        } else if p.picks_agent() {
            self.ask_pick_rows(p, cx)
        } else if p.asking.is_some() {
            let verb = if p.target.is_some() { "ask" } else { "run" };
            vec![div().text_color(dim).child(format!("Enter to {verb} · Esc to go back")).into_any_element()]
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
                            .when(selected, |d| d.bg(rgb(theme::t().surface_hi)))
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(theme::t().surface_hi)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.choose(entry, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(div().w(px(18.)).flex_none().text_color(accent).child(p.digit(k).map(|d| d.to_string()).unwrap_or_default()))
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
                        .bg(rgb(theme::t().panel))
                        .border_1()
                        .border_color(rgb(theme::t().border))
                        .text_size(px(13.))
                        .text_color(rgb(theme::t().text))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().px_2().py_2().border_b_1().border_color(rgb(theme::t().border)).overflow_hidden().whitespace_nowrap().child(input))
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

/// What the headless tests read of an open palette.
#[cfg(test)]
impl Palette {
    /// The titles of the rows shown for what is typed.
    pub(super) fn titles(&self) -> Vec<&'static str> {
        self.matches().iter().map(|e| e.title).collect()
    }

    /// When it asks for text: the ask line's prompt and what is typed in it.
    pub(super) fn ask_line(&self) -> Option<(&'static str, &str)> {
        self.asking.as_ref().map(|(_, prompt)| (*prompt, self.text.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_have_no_digits() {
        assert!(fuzzy("ws", "Create workspace (background area)"));
        // 1–9 always pick rows, so no command may have a digit in its name.
        assert!(ENTRIES.iter().all(|e| !e.title.chars().any(|c| c.is_ascii_digit())));
    }

    fn agent(path: &str) -> AskRow {
        AskRow { source: "portal".into(), path: path.into(), agent: path.into(), machine: "m".into(), title: path.into() }
    }

    /// A draft kept for agent/a, and an ask line open for `on` with text.
    fn draft_and_line(on: &str) -> (Draft, Palette) {
        let mut d = Draft::default();
        d.keep(agent("agent/a"), "why?");
        (d, Palette::asking_agent(agent(on), Some(vec![agent("agent/a"), agent("agent/b")])).with_text("hm"))
    }

    #[test]
    fn only_the_drafts_own_ask_line_clears_it() {
        // Esc on another agent's line keeps the draft; on its own it goes.
        let (mut d, mut p) = draft_and_line("agent/b");
        p.leave_ask_line(&mut d);
        assert!(p.picks_agent() && p.text.is_empty());
        assert_eq!(d.text(), Some("why?"));
        let (mut d, mut p) = draft_and_line("agent/a");
        p.leave_ask_line(&mut d);
        assert!(d.text().is_none());
        // Emptying another agent's line keeps it, by ⌫ or ⌘⌫.
        let cmd = gpui::Modifiers { platform: true, ..Default::default() };
        let (mut d, mut p) = draft_and_line("agent/b");
        p.backspace(&gpui::Modifiers::default(), &mut d);
        p.backspace(&gpui::Modifiers::default(), &mut d);
        assert!(p.text.is_empty());
        assert_eq!(d.text(), Some("why?"));
        let (mut d, mut p) = draft_and_line("agent/b");
        p.backspace(&cmd, &mut d);
        assert_eq!(d.text(), Some("why?"));
        // On its own line: a line not yet empty keeps it, an empty one clears it.
        let (mut d, mut p) = draft_and_line("agent/a");
        p.backspace(&gpui::Modifiers::default(), &mut d);
        assert_eq!(d.text(), Some("why?"));
        p.backspace(&gpui::Modifiers::default(), &mut d);
        assert!(d.text().is_none());
        let (mut d, mut p) = draft_and_line("agent/a");
        p.backspace(&cmd, &mut d);
        assert!(d.text().is_none());
    }

    #[test]
    fn digits_follow_the_cursor() {
        let mut p = Palette::default();
        assert_eq!((p.digit(0), p.digit(8), p.digit(9)), (Some(1), Some(9), None));
        // The cursor's row is always 1, the eight below it 2–9.
        p.move_to(5);
        assert_eq!((p.row_for(1), p.row_for(9)), (5, 13));
        assert_eq!((p.digit(4), p.digit(5), p.digit(13), p.digit(14)), (None, Some(1), Some(9), None));
    }
}
