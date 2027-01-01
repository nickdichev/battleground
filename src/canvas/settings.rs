//! Settings (⌘,, ⌘K → Settings, the gear in the sidebar): the configured
//! sources, each on or off with its connection, how many widgets it has
//! and "Add to this canvas"; the fleet HUD on this canvas and collapsed; the
//! color scheme (Appearance, `appearance.rs`); the config's settings
//! (`prefs.rs`). All of it is saved in `bg-view`, never in the config file
//! (Nix writes that).
//! Also the sidebar's WIDGETS list and ⌘K's "Go to widget".

use battleground_source::{NodeAddr, Status};
use std::rc::Rc;

use gpui::{AnyElement, ClickEvent, Context, Hsla, MouseButton, MouseDownEvent, div, point, prelude::*, px, rgb, size};

use super::CanvasView;
use super::fleetviz::pal;
use super::sideorder::{Shown, SideDrag};
use crate::terminal::Mono as _;
use crate::theme;

const PANEL_W: f32 = 440.;

pub(super) fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// An on/off switch, flat.
pub(super) fn switch(on: bool) -> gpui::Div {
    div()
        .flex_none()
        .w(px(28.))
        .h(px(16.))
        .px(px(2.))
        .rounded(px(8.))
        .border_1()
        .border_color(c(if on { pal::run() } else { pal::line() }))
        .bg(if on { c(pal::run()).opacity(0.25) } else { c(pal::panel2()) })
        .flex()
        .items_center()
        .when(on, |d| d.justify_end())
        .cursor_pointer()
        .child(div().size(px(10.)).rounded_full().bg(c(if on { pal::run() } else { pal::faint() })))
}

pub(super) fn button(label: impl Into<String>) -> gpui::Div {
    div()
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(4.))
        .border_1()
        .border_color(c(pal::line()))
        .bg(c(pal::panel2()))
        .text_color(c(pal::text()))
        .cursor_pointer()
        .hover(|d| d.bg(c(pal::line())))
        .child(label.into())
}

/// A widget (or an agent placed on its own) the sidebar lists and ⌘K finds.
#[derive(Clone)]
struct Widget {
    source: String,
    /// The widget (its header's address).
    inst: Option<NodeAddr>,
    /// An agent: placed on its own, or (⌘K) any agent.
    agent: Option<NodeAddr>,
    name: String,
    color: Hsla,
    node: Option<usize>,
}

impl CanvasView {
    pub(super) fn toggle_settings(&mut self) {
        self.fleet.settings_open = !self.fleet.settings_open;
        if self.fleet.settings_open {
            self.palette = None;
            self.node_menu = None;
            self.show_help = false;
        }
    }

    /// The gear in the sidebar's header.
    pub(super) fn settings_gear(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex_none()
            .px(px(3.))
            .rounded(px(3.))
            .text_size(px(12.))
            .text_color(if self.fleet.settings_open { c(pal::text()) } else { c(pal::dim()) })
            .cursor_pointer()
            .hover(|d| d.text_color(c(pal::text())).bg(c(pal::line())))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, _, cx| {
                    v.toggle_settings();
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child("⚙\u{fe0e}")
            .into_any_element()
    }

    /// The widgets on this canvas, then the agents placed on their own
    /// here; with `all`, every widget and every agent, wherever (⌘K).
    fn widgets(&self, all: bool) -> Vec<Widget> {
        let mut out = Vec::new();
        for w in &self.fleet.widgets {
            let project = self.widget_rect(w).map(|r| r.2);
            if !all && project.as_ref() != Some(&self.project) {
                continue;
            }
            out.push(Widget { source: w.addr.source.clone(), inst: Some(w.addr.clone()), agent: None, name: w.label.clone(), color: c(pal::accent()), node: Some(w.node) });
        }
        let mut seen: std::collections::HashSet<NodeAddr> = std::collections::HashSet::new();
        let state = |a: &NodeAddr| self.fleet.viz.get(&a.source).and_then(|v| v.agent(&a.path).map(|x| x.state));
        for n in &self.nodes {
            let Some(a) = self.source_node_of(n).filter(|a| a.kind() == "agent") else { continue };
            if n.in_widget.is_some() || n.key.is_none() || (!all && !self.shown(n)) || !seen.insert(a.clone()) {
                continue;
            }
            let color = state(a).map_or(c(pal::faint()), super::fleetviz::state_color);
            out.push(Widget { source: a.source.clone(), inst: None, agent: Some(a.clone()), name: n.title.clone(), color, node: Some(n.id) });
        }
        if all {
            for (name, v) in &self.fleet.viz {
                for a in &v.agents {
                    let addr = NodeAddr::new(name.as_str(), a.path.as_str());
                    if seen.insert(addr.clone()) {
                        let node = self.source_node_index(&addr).map(|i| self.nodes[i].id);
                        out.push(Widget { source: name.clone(), inst: None, agent: Some(addr), name: a.name.clone(), color: super::fleetviz::state_color(a.state), node });
                    }
                }
            }
        }
        out
    }

    fn go_to(&mut self, w: &Widget, cx: &mut Context<Self>) {
        match (&w.inst, &w.agent, w.node) {
            (Some(_), _, Some(id)) => self.go_to_widget_node(id, cx),
            (_, Some(a), _) => self.fly_to_agent(a, cx),
            _ => self.go_to_block(&w.source, cx),
        }
    }

    /// ⌘K → Go to widget: a widget or an agent by name (exact, then
    /// containing it, then its letters in order), on whichever canvas.
    pub(super) fn go_to_widget(&mut self, text: &str, cx: &mut Context<Self>) {
        let ws = self.widgets(true);
        let t = text.trim().to_lowercase();
        let found = ws
            .iter()
            .find(|w| w.name.to_lowercase() == t)
            .or_else(|| ws.iter().find(|w| !t.is_empty() && w.name.to_lowercase().contains(&t)))
            .or_else(|| ws.iter().find(|w| super::palette::fuzzy(&t, &w.name)));
        match found {
            Some(w) => {
                let w = w.clone();
                self.go_to(&w, cx);
            }
            None if ws.is_empty() => self.status = "No widgets: no source is on (⌘, Settings)".into(),
            None => self.status = format!("No widget called {:?}", crate::remote::clean(text.trim())),
        }
    }

    /// ⌘K → Add widget: `<source> [filter…]` on the canvas on screen. With
    /// one source configured, the source may be left out.
    pub(super) fn add_widget_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = text.trim();
        let (first, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let names: Vec<String> = self.fleet.makers.iter().map(|(n, _)| n.clone()).collect();
        match () {
            _ if names.iter().any(|n| n == first) => self.add_widget(first, rest, cx),
            _ if names.len() == 1 => {
                let only = names[0].clone();
                self.add_widget(&only, text, cx);
            }
            _ if names.is_empty() => self.status = "No sources configured (source \"portal\" url=… in config.kdl)".into(),
            _ => self.status = format!("Add widget: start with a source ({}), then a filter if you like", names.join(", ")),
        }
    }

    /// The palette's filter line for a widget: ⋯ → Filter…, or ⌘K with a
    /// widget (or something in one) focused.
    pub(super) fn ask_widget_filter(&mut self, node_id: usize) {
        let Some(w) = self.widget_for_node(node_id).cloned() else {
            self.status = "Focus a widget (its header) or something in one first".into();
            return;
        };
        self.fleet.asking_widget = Some(w.addr.clone());
        self.node_menu = None;
        self.open_palette_asking_with(super::palette::Cmd::FilterWidget, "Filter (empty: everything)", w.filter.clone());
        self.status = format!("{} filter: {}  ·  key:value, * wildcards, a|b, -to exclude", w.label, super::wfilter::keys(w.kind.word()));
    }

    /// The palette's filter line came back.
    pub(super) fn widget_filter_typed(&mut self, text: String) {
        let target = self.fleet.asking_widget.take().or_else(|| self.focused_node.and_then(|id| self.widget_for_node(id)).map(|w| w.addr.clone()));
        match target {
            Some(a) => self.set_widget_filter(&a, &text),
            None => self.status = "Focus a widget (its header) or something in one first".into(),
        }
    }

    /// The sidebar's WIDGETS: the widgets on this canvas (each with how
    /// many things it shows, and how many need you), then the agents placed
    /// on their own here. Right-click (or ⋯) a widget for its menu.
    pub(super) fn render_widgets(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.fleet.makers.is_empty() {
            return Vec::new();
        }
        let dim = theme::c(theme::t().text_faint);
        let text = theme::c(theme::t().text);
        let mut out = Vec::new();
        // On the sidebar's grid (`panels::side_row`): nothing to fold, the glyph, the text.
        let row = || super::panels::side_row().items_center().gap_2().child(super::panels::side_fold_gap());
        let key = |w: &Widget| w.inst.as_ref().or(w.agent.as_ref()).map(|a| a.to_string()).unwrap_or_else(|| w.source.clone());
        let mut ws = self.widgets(false);
        // In the order dragged; else widgets in source order, then agents.
        let natural = |w: &Widget| {
            (w.agent.is_some(), self.fleet.sources.iter().position(|x| x.name() == w.source), w.inst.as_ref().and_then(|a| self.fleet.widgets.iter().position(|x| &x.addr == a)))
        };
        ws.sort_by_cached_key(|w| (self.side_order.rank("widgets", &key(w)), natural(w)));
        let shown: Shown = Rc::new(ws.iter().map(key).collect());
        for w in ws.iter() {
            let inst = w.inst.as_ref().and_then(|a| self.widget_by_addr(a));
            let (needs, count) = match (inst, &w.agent) {
                (Some(i), _) => (i.needs, Some(i.count)),
                (None, Some(a)) => (usize::from(self.fleet.viz.get(&a.source).and_then(|v| v.agent(&a.path)).is_some_and(|x| x.needs.is_some())), None),
                _ => (0, None),
            };
            let block = w.inst.is_some();
            let focused = w.node.is_some_and(|id| self.focused_node == Some(id));
            let go = w.clone();
            let mut place = SideDrag::new("widgets", "widgets".to_string(), key(w), &w.name);
            place.shown = shown.clone();
            let menu_node = w.node.filter(|_| block);
            let el = row()
                .when(focused, |d| d.bg(rgb(theme::t().surface_hi)))
                .when_some(menu_node, |d, id| {
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                            let at = v.side_menu_at(ev);
                            v.toggle_node_menu_at(id, at);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                })
                .child(super::panels::side_glyph(div().size(px(if block { 7. } else { 6. })).when(block, |d| d.rounded(px(2.))).when(!block, |d| d.rounded_full()).bg(w.color)))
                // A widget: what it is, then its filter as chips.
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .overflow_hidden()
                        .child(div().flex_none().whitespace_nowrap().text_color(text).child(inst.map_or_else(|| w.name.clone(), |i| i.title.clone())))
                        .children(inst.map(|i| super::widgets::filter_chips_compact(&i.filter, 10.)).unwrap_or_default()),
                )
                .when(needs > 0, |d| d.child(div().text_color(c(pal::fail())).child(format!("● {needs}"))))
                .children(count.map(|n| div().text_color(dim).child(format!("{n}"))))
                .when_some(menu_node, |d, id| {
                    d.child(
                        div()
                            .flex_none()
                            .px(px(3.))
                            .rounded(px(3.))
                            .text_color(dim)
                            .hover(|d| d.text_color(text).bg(rgb(theme::t().surface_hi)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                                    let at = v.side_menu_at(ev);
                                    v.toggle_node_menu_at(id, at);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child("⋯"),
                    )
                });
            out.push(
                self.sortable(el, place, &shown, cx)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.go_to(&go, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if ws.iter().all(|w| w.inst.is_none()) && !self.fleet.sources.is_empty() {
            out.push(
                row()
                    .child(super::panels::side_glyph("+"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _: &MouseDownEvent, _, cx| {
                            v.open_palette_asking(super::palette::Cmd::AddWidget, "Add widget: a source, then a filter if you like");
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(dim).child("No widgets here · Add widget"))
                    .into_any_element(),
            );
        }
        for (name, _) in &self.fleet.makers {
            let state = if self.fleet.disabled.contains(name) {
                "off"
            } else if self.fleet_source(name).is_none() {
                "starting"
            } else {
                continue;
            };
            out.push(
                row()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _: &MouseDownEvent, _, cx| {
                            v.fleet.settings_open = true;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(super::panels::side_glyph(div().size(px(7.)).rounded(px(2.)).border_1().border_color(dim)))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(dim).child(crate::remote::clean(name)))
                    .child(div().text_color(dim).child(state))
                    .into_any_element(),
            );
        }
        out
    }

    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.fleet.settings_rect = None;
        if !self.fleet.settings_open {
            return None;
        }
        let (vw, _) = self.last_viewport;
        let left = ((vw - PANEL_W) / 2.).max(8.);
        let here = self.project_name(self.project.as_ref());
        let section = |t: String| div().pt(px(10.)).pb(px(4.)).text_size(px(10.5)).text_color(c(pal::faint())).mono().child(t);
        let mut body: Vec<AnyElement> = Vec::new();
        body.push(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pb(px(6.))
                .border_b_1()
                .border_color(c(pal::line()))
                .child(div().text_size(px(14.)).text_color(c(pal::text())).child("Settings"))
                .child(div().text_size(px(11.)).text_color(c(pal::faint())).child("⌘, · Esc"))
                .into_any_element(),
        );
        body.push(section("SOURCES".into()).into_any_element());
        if self.fleet.makers.is_empty() {
            body.push(div().text_color(c(pal::dim())).child("None configured. Add source \"portal\" url=… to config.kdl.").into_any_element());
        }
        let makers: Vec<String> = self.fleet.makers.iter().map(|(n, _)| n.clone()).collect();
        for name in makers {
            let on = !self.fleet.disabled.contains(&name);
            let (word, color) = match self.fleet_source(&name).map(|s| s.status()) {
                _ if !on => ("off · not connected".to_string(), pal::faint()),
                None => ("starting".to_string(), pal::dim()),
                Some(Status::Connected) => ("connected".to_string(), pal::ok()),
                Some(Status::Connecting) => ("connecting…".to_string(), pal::dim()),
                Some(Status::Down { reason }) => (format!("unreachable: {}", crate::remote::clean(&reason)), pal::fail()),
            };
            let toggle_name = name.clone();
            body.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(4.))
                    .child(div().size(px(7.)).flex_none().rounded_full().bg(c(color)))
                    .child(div().flex_none().mono().text_color(c(pal::text())).child(crate::remote::clean(&name)))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(c(if color == pal::ok() { pal::dim() } else { color })).child(word))
                    .child(switch(on).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.set_source_enabled(&toggle_name, !on, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
            if on {
                let mine: Vec<Option<battleground_state::RegionKey>> =
                    self.fleet.widgets.iter().filter(|w| w.addr.source == name).filter_map(|w| self.widget_rect(w).map(|r| r.2)).collect();
                let here_n = mine.iter().filter(|p| **p == self.project).count();
                let line = match (mine.len(), here_n) {
                    (0, _) => "no widget yet".to_string(),
                    (n, 0) => format!("{n} widget{} · none on {here}", if n == 1 { "" } else { "s" }),
                    (n, h) => format!("{n} widget{} · {h} on {here}", if n == 1 { "" } else { "s" }),
                };
                let act = if self.fleet_source(&name).is_some() { "Add to this canvas" } else { "" };
                let place_name = name.clone();
                body.push(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .pl(px(15.))
                        .pb(px(4.))
                        .text_size(px(11.5))
                        .child(div().flex_1().min_w_0().truncate().text_color(c(pal::dim())).child(line))
                        .when(!act.is_empty(), |d| {
                            d.child(button(act).text_size(px(11.)).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.add_widget(&place_name, "", cx);
                                    v.fleet.settings_open = false;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                        })
                        .into_any_element(),
                );
            }
        }
        body.push(section(format!("FLEET HUD · {}", here.to_uppercase())).into_any_element());
        let (hud, collapsed) = (self.hud_here(), self.fleet.hud_collapsed);
        let explicit = self.fleet.hud_on.contains_key(&super::projects::camera_key(self.project.as_ref()));
        let pref_row = |label: String, note: &'static str, on: bool| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(4.))
                .child(div().flex_1().min_w_0().truncate().text_color(c(pal::text())).child(label))
                .child(div().flex_none().text_size(px(11.)).text_color(c(pal::faint())).child(note))
                .child(switch(on))
        };
        body.push(
            pref_row("Show on this canvas".into(), if explicit { "⌘⇧F" } else { "auto: where widgets are · ⌘⇧F" }, hud)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.set_hud_here(!hud, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        );
        body.push(
            pref_row("Collapsed to a bar".into(), "everywhere", collapsed)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.set_hud_collapsed(!collapsed, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        );
        body.extend(self.config_rows(cx));
        body.push(section("APPEARANCE · COLOR SCHEME".into()).into_any_element());
        body.extend(self.appearance_rows(cx));
        body.push(
            div()
                .pt(px(8.))
                .mt(px(4.))
                .border_t_1()
                .border_color(c(pal::line()))
                .text_size(px(11.))
                .text_color(c(pal::faint()))
                .child("Sources, hosts and your own schemes come from config.kdl. What you change here is saved on this computer, on top of it.")
                .into_any_element(),
        );
        // It scrolls when taller than the window; the rect is the most it covers.
        let (_, vh) = self.last_viewport;
        let max_h = (vh - 70. - 16.).max(200.);
        self.fleet.settings_rect = Some((point(left, 70.), size(PANEL_W, max_h)));
        Some(
            div()
                .id("settings-panel")
                .absolute()
                .top(px(70.))
                .left(px(left))
                .w(px(PANEL_W))
                .max_w(px((vw - 16.).max(240.)))
                .max_h(px(max_h))
                .overflow_y_scroll()
                .px(px(14.))
                .py(px(12.))
                .rounded(px(8.))
                .bg(c(theme::t().panel))
                .border_1()
                .border_color(c(pal::line()))
                .text_size(px(12.5))
                .text_color(c(pal::text()))
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(body)
                .into_any_element(),
        )
    }
}
