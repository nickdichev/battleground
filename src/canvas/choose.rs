//! Lists to choose from, opened from ⌘K or a menu: Add widget… (a
//! source, then a filter) and Start agent… (a machine, then the first
//! prompt). One list shows at a time, over the ones it came from: Esc
//! goes back a list, and from the first one closes it. Where the last
//! choice needs text (a filter of your own, a prompt), the palette's ask
//! line takes it and hands it back to [`CanvasView::chosen_with_text`].
//!
//! The rows and keys are [`crate::ui::pick::List`]'s; what a row leads to
//! is [`Pick`], decided here.

use battleground_hcclient::Machine;
use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, Point, div, point, prelude::*, px};

use super::palette::Cmd;
use super::widgets::WKind;
use super::{CanvasView, STATUS_H};
use crate::ui::menu;
use crate::ui::pick::{List, Outcome, Row};
use crate::{remote, theme};

/// The most filters offered from the widgets already on the canvases.
const MAX_FILTERS: usize = 8;

/// What a row stands for.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    /// A source: its filters next.
    Source(String),
    /// Add a widget of `source` showing `filter` (empty: everything).
    Widget { source: String, filter: String },
    /// Type the filter for a new widget of this source.
    TypeFilter(String),
    /// Start an agent (or an orchestrator) on `machine`: its prompt next.
    Agent { orchestrator: bool, machine: Machine },
    /// A row that can't be used now; choosing it says why.
    Off(String),
}

pub struct Chooser {
    /// The lists opened, the one shown last.
    levels: Vec<List<Pick>>,
    /// Where it opens, in window points; `None`: where ⌘K opens.
    at: Option<Point<f32>>,
}

const AGENT_PROMPT: &str = "First prompt for the agent (Enter to skip)";
const ORCH_PROMPT: &str = "First prompt for the orchestrator (Enter to skip)";
const FILTER_PROMPT: &str = "Filter for the new widget (empty: everything)";

/// The filters the widgets of `source` show, each once, in order, at most
/// [`MAX_FILTERS`]; `widgets` is each widget's source and filter.
pub fn filters_in_use<'a>(widgets: impl IntoIterator<Item = (&'a str, &'a str)>, source: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (s, f) in widgets {
        let f = f.trim();
        if s == source && !f.is_empty() && !out.iter().any(|o| o == f) && out.len() < MAX_FILTERS {
            out.push(f.to_string());
        }
    }
    out
}

impl CanvasView {
    /// The open chooser's list (the last one opened): its title and the
    /// rows it shows (the headless tests).
    #[cfg(test)]
    pub(super) fn chooser_rows(&self) -> Option<(String, Vec<String>)> {
        let list = self.chooser.as_ref()?.levels.last()?;
        Some((list.title.clone(), list.shown().iter().map(|r| r.label.clone()).collect()))
    }
}

impl CanvasView {
    /// Add widget…: the sources, then a filter. With one source its
    /// filters open straight away. `at`: where (a menu's spot), else
    /// where ⌘K opens.
    pub(super) fn open_add_widget(&mut self, at: Option<Point<f32>>) {
        self.palette = None;
        self.side_menu = None;
        self.node_menu = None;
        let rows = self.source_rows();
        let first = match rows.as_slice() {
            [] => {
                self.status = "No sources configured (source \"portal\" url=… in config.kdl)".into();
                return;
            }
            [only] => match &only.value {
                Pick::Source(s) => self.filter_list(s),
                Pick::Off(why) => {
                    self.status = why.clone();
                    return;
                }
                _ => return,
            },
            _ => List::new("Add widget: which source", rows),
        };
        self.chooser = Some(Chooser { levels: vec![first], at });
    }

    /// Start agent… (or orchestrator): the machines, then the first
    /// prompt. With no other machine configured, straight to the prompt.
    pub(super) fn open_start_agent(&mut self, orchestrator: bool, at: Option<Point<f32>>) {
        self.side_menu = None;
        self.node_menu = None;
        if self.machines.is_empty() {
            let machine = self.current_machine();
            self.chosen_agent(orchestrator, machine);
            return;
        }
        let title = if orchestrator { "Start orchestrator on" } else { "Start agent on" };
        let rows = self.machine_rows(orchestrator);
        self.palette = None;
        self.chooser = Some(Chooser { levels: vec![List::new(title, rows)], at });
    }

    /// Start agent here (a machine's menu): its prompt line.
    pub(super) fn chosen_agent(&mut self, orchestrator: bool, machine: Machine) {
        let (cmd, prompt) = if orchestrator { (Cmd::StartOrchestrator, ORCH_PROMPT) } else { (Cmd::StartAgent, AGENT_PROMPT) };
        self.open_palette_then(cmd, prompt, Pick::Agent { orchestrator, machine });
    }

    /// Why `m` can't take a new terminal now, if it can't.
    pub(super) fn machine_problem(&self, m: &Machine) -> Option<String> {
        if self.hc.is_none() {
            return Some("not connected yet".into());
        }
        match m {
            Machine::Local => None,
            Machine::Named(n) => match self.machines.get(n.as_str()) {
                Some(row) => remote::link_word(row.info.as_ref()).map(str::to_string),
                None => Some("not added here".into()),
            },
        }
    }

    /// The configured sources: usable ones lead to their filters.
    fn source_rows(&self) -> Vec<Row<Pick>> {
        self.fleet
            .makers
            .iter()
            .map(|(name, _)| {
                let shown = remote::clean(name);
                match self.fleet_source(name) {
                    None => Row::new(shown.clone(), Pick::Off(format!("{shown}: off or not connected yet (⌘, Settings)"))).right("off").off(true),
                    Some(src) => match WKind::of_topic(src.topic()) {
                        Some(kind) => Row::new(shown, Pick::Source(name.clone())).right(kind.title()).more(),
                        None => Row::new(shown.clone(), Pick::Off(format!("{shown}: no widget for topic {:?}", remote::clean(src.topic())))).right("no widget").off(true),
                    },
                }
            })
            .collect()
    }

    /// A source's filters: everything, the ones its widgets show, or one
    /// typed.
    fn filter_list(&self, source: &str) -> List<Pick> {
        let widget = |filter: &str| Pick::Widget { source: source.to_string(), filter: filter.to_string() };
        let mut rows = vec![Row::new("Everything", widget(""))];
        let used = filters_in_use(self.fleet.widgets.iter().map(|w| (w.addr.source.as_str(), w.filter.as_str())), source);
        rows.extend(used.iter().map(|f| Row::new(remote::clean(f), widget(f)).right("in use")));
        rows.push(Row::new("Type a filter…", Pick::TypeFilter(source.to_string())));
        List::new(format!("Add {} widget showing", remote::clean(source)), rows)
    }

    /// This machine and the others, in the sidebar's order; the one new
    /// things go to now is current.
    fn machine_rows(&self, orchestrator: bool) -> Vec<Row<Pick>> {
        let mut ms: Vec<Machine> = std::iter::once(Machine::Local).chain(self.machines.keys().map(|n| Machine::Named(n.clone()))).collect();
        self.side_order.sort("machines", &mut ms, |m| match m {
            Machine::Local => "@local".to_string(),
            Machine::Named(n) => n.to_string(),
        });
        let now = self.current_machine();
        ms.into_iter()
            .map(|m| {
                let name = self.machine_label(&m);
                let current = m == now;
                match self.machine_problem(&m) {
                    Some(why) => Row::new(name.clone(), Pick::Off(format!("{name}: {why}"))).right(why).off(true),
                    None => Row::new(name, Pick::Agent { orchestrator, machine: m }).current(current),
                }
            })
            .collect()
    }

    /// A row was chosen.
    fn chosen(&mut self, pick: Pick, cx: &mut Context<Self>) {
        match pick {
            Pick::Source(s) => {
                let next = self.filter_list(&s);
                if let Some(c) = &mut self.chooser {
                    c.levels.push(next);
                }
            }
            Pick::Widget { source, filter } => {
                self.chooser = None;
                self.add_widget(&source, &filter, cx);
            }
            Pick::TypeFilter(source) => {
                let kind = self.fleet_source(&source).and_then(|s| WKind::of_topic(s.topic())).map_or("", WKind::word);
                self.open_palette_then(Cmd::AddWidget, FILTER_PROMPT, Pick::TypeFilter(source));
                self.status = format!("Filter: {}  ·  * wildcards, a|b, -to exclude", super::wfilter::keys(kind));
            }
            Pick::Agent { orchestrator, machine } => {
                self.chooser = None;
                self.chosen_agent(orchestrator, machine);
            }
            // The list stays open: choose another.
            Pick::Off(why) => self.status = why,
        }
    }

    /// The ask line after a list came back with its text.
    pub(super) fn chosen_with_text(&mut self, pick: Pick, text: String, cx: &mut Context<Self>) {
        match pick {
            Pick::TypeFilter(source) => self.add_widget(&source, &text, cx),
            Pick::Agent { orchestrator, machine } => self.start_agent_on(orchestrator, text, machine, cx),
            // These never open an ask line.
            Pick::Source(_) | Pick::Widget { .. } | Pick::Off(_) => {}
        }
    }

    /// Keys while a list is open. It takes them all.
    pub(super) fn handle_chooser_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(c) = &mut self.chooser else { return };
        let m = &ks.modifiers;
        if m.platform && ks.key == "k" {
            self.chooser = None;
            return;
        }
        let Some(top) = c.levels.last_mut() else {
            self.chooser = None;
            return;
        };
        if m.platform && ks.key == "v" {
            if let Some(t) = cx.read_from_clipboard().and_then(|c| c.text()) {
                top.paste(&t);
            }
            return;
        }
        match top.key(&ks.key, m, ks.key_char.as_deref()) {
            Outcome::Stay => {}
            Outcome::Back => {
                c.levels.pop();
                if c.levels.is_empty() {
                    self.chooser = None;
                }
            }
            Outcome::Chose(p) => self.chosen(p, cx),
        }
    }

    /// The open list: at its spot, else where ⌘K opens.
    pub(super) fn render_chooser(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = self.chooser.as_ref()?;
        let list = c.levels.last()?;
        let t = theme::t();
        let faint = theme::c(t.text_faint);
        let shown = list.shown();
        let (vw, _) = self.last_viewport;
        let at = c.at.unwrap_or(point((vw - menu::WIDTH) / 2., 70.));
        // The filter line is about a row's height.
        let (x, y) = menu::place(at.x, at.y, shown.len() + 1, 0., self.last_viewport, STATUS_H);
        let hint = if c.levels.len() > 1 { "← Esc" } else { "Esc" };
        let mut body = vec![menu::heading(list.title.clone(), hint)];
        body.push(
            div()
                .px(px(8.))
                .py(px(3.))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(if list.query().is_empty() { div().text_color(faint).child("Type to filter▏") } else { div().child(format!("{}▏", list.query())) })
                .into_any_element(),
        );
        if shown.is_empty() {
            body.push(div().px(px(8.)).py(px(3.)).text_color(faint).child("Nothing matches").into_any_element());
        }
        for (k, r) in shown.into_iter().enumerate() {
            let right = match (r.current, r.more) {
                (true, _) => "✓".to_string(),
                (false, true) if r.right.is_empty() => "▸".to_string(),
                (false, true) => format!("{} ▸", r.right),
                (false, false) => r.right.clone(),
            };
            body.push(
                menu::row(r.label.clone(), right, k == list.cursor(), false)
                    .when(r.off, |d| d.text_color(faint))
                    .on_mouse_move(cx.listener(move |v, _: &MouseMoveEvent, _, cx| {
                        if let Some(top) = v.chooser.as_mut().and_then(|c| c.levels.last_mut())
                            && top.cursor() != k
                        {
                            top.set_cursor(k);
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            if let Some(p) = v.chooser.as_ref().and_then(|c| c.levels.last()).and_then(|l| l.pick(k)) {
                                v.chosen(p, cx);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
        Some(menu::frame(x, y, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_in_use_are_the_sources_own_once_each() {
        let ws = [("portal", "host:a"), ("desk", "urgency:high"), ("portal", ""), ("portal", " host:a "), ("portal", "state:failed")];
        assert_eq!(filters_in_use(ws, "portal"), ["host:a", "state:failed"]);
        assert!(filters_in_use(ws, "deploy").is_empty());
    }

    #[test]
    fn filters_in_use_are_capped() {
        let fs: Vec<String> = (0..20).map(|i| format!("host:h{i}")).collect();
        let ws: Vec<(&str, &str)> = fs.iter().map(|f| ("portal", f.as_str())).collect();
        assert_eq!(filters_in_use(ws, "portal").len(), MAX_FILTERS);
    }
}
