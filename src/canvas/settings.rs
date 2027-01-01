//! Settings (⌘,, ⌘K → Settings, the gear in the sidebar): the configured
//! sources, each on or off with its connection, where its fleet is and
//! "Place on this canvas"; the fleet HUD on this canvas and collapsed; the
//! color scheme (Appearance, `appearance.rs`); the config's settings
//! (`prefs.rs`). All of it is saved in `bg-view`, never in the config file
//! (Nix writes that).
//! Also the sidebar's WIDGETS list and ⌘K's "Go to widget".

use battleground_source::{NodeAddr, Status};
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{AnyElement, ClickEvent, Context, Hsla, MouseButton, MouseDownEvent, div, point, prelude::*, px, rgb, size};

use super::CanvasView;
use super::sidemenu::SideItem;
use super::sideorder::{Shown, SideDrag};
use super::fleetviz::{MONO, pal};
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

/// A widget the sidebar lists and ⌘K finds.
struct Widget {
    source: String,
    /// `None`: the source's block.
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
            .on_mouse_down(MouseButton::Left, cx.listener(|v, _: &MouseDownEvent, _, cx| {
                v.toggle_settings();
                cx.stop_propagation();
                cx.notify();
            }))
            .child("⚙\u{fe0e}")
            .into_any_element()
    }

    /// Each source's block, then its agents placed on their own; with
    /// `all`, every agent (⌘K).
    fn widgets(&self, all: bool) -> Vec<Widget> {
        let mut out = Vec::new();
        for src in &self.fleet.sources {
            let name = src.name().to_string();
            out.push(Widget { source: name.clone(), agent: None, name: format!("{name} fleet"), color: c(pal::accent()), node: self.block_index(&name).map(|i| self.nodes[i].id) });
            let Some(v) = self.fleet.viz.get(&name) else { continue };
            let mut agents: Vec<_> = v.agents.iter().filter(|a| all || self.fleet.placed.contains(&battleground_state::NodeRef::source(name.as_str(), a.path.as_str()))).collect();
            agents.sort_by(|a, b| a.name.cmp(&b.name));
            for a in agents {
                let addr = NodeAddr::new(name.as_str(), a.path.as_str());
                let node = self.fleet.nodes.get(&addr).copied();
                out.push(Widget { source: name.clone(), agent: Some(addr), name: a.name.clone(), color: super::fleetviz::state_color(a.state), node });
            }
        }
        out
    }

    fn go_to(&mut self, w: &Widget, cx: &mut Context<Self>) {
        match &w.agent {
            Some(a) => self.fly_to_agent(a, cx),
            None => self.go_to_block(&w.source, cx),
        }
    }

    /// ⌘K → Go to widget: a fleet or an agent by name (exact, then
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
                let w = Widget { source: w.source.clone(), agent: w.agent.clone(), name: w.name.clone(), color: w.color, node: w.node };
                self.go_to(&w, cx);
            }
            None if ws.is_empty() => self.status = "No widgets: no source is on (⌘, Settings)".into(),
            None => self.status = format!("No widget called {:?}", crate::remote::clean(text.trim())),
        }
    }

    /// The sidebar's WIDGETS: each source's fleet and the agents placed on
    /// their own, with the canvas they are on when it isn't this one.
    pub(super) fn render_widgets(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.fleet.makers.is_empty() {
            return Vec::new();
        }
        let dim = theme::c(theme::t().text_faint);
        let text = theme::c(theme::t().text);
        // Under the WIDGETS section's header (`render_sidebar`).
        let mut out = Vec::new();
        let row =|| div().flex().items_center().gap_2().mx_2().px_2().py_1().rounded(px(4.)).cursor_pointer().hover(|d| d.bg(rgb(theme::t().surface_hi)));
        // Fleets in the order dragged, each with its agents in theirs.
        let key = |w: &Widget| w.agent.as_ref().map(|a| a.to_string()).unwrap_or_else(|| w.source.clone());
        let mut ws = self.widgets(false);
        let natural = |s: &str| self.fleet.sources.iter().position(|x| x.name() == s);
        ws.sort_by_cached_key(|w| {
            let o = &self.side_order;
            (o.rank("widgets", &w.source), natural(&w.source), w.agent.is_some(), w.agent.as_ref().map(|_| o.rank("widgets", &key(w))))
        });
        // Scope: the fleets (`None`), or one fleet's agents.
        let scope_of = |w: &Widget| w.agent.as_ref().map(|_| w.source.clone());
        let mut shown: HashMap<Option<String>, Shown> = HashMap::new();
        for w in &ws {
            let s = scope_of(w);
            if !shown.contains_key(&s) {
                shown.insert(s.clone(), Rc::new(ws.iter().filter(|x| scope_of(x) == s).map(key).collect()));
            }
        }
        for w in ws.iter() {
            // A fleet folds its agents away.
            let fold = super::sidefold::fleet_fold(&w.source);
            if w.agent.is_some() && self.is_folded(&fold) {
                continue;
            }
            let has_agents = w.agent.is_none() && ws.iter().any(|x| x.agent.is_some() && x.source == w.source);
            let project = w.node.and_then(|id| self.node_index(id)).map(|i| self.nodes[i].project.clone());
            let elsewhere = project.filter(|p| *p != self.project).map(|p| self.project_name(p.as_ref()));
            let block = w.agent.is_none();
            let desk = self.desk.regions.iter().find(|r| w.agent.is_none() && r.source == w.source);
            let (needs, count) = if let Some(r) = desk { (r.to_answer, r.open) } else { match (&w.agent, self.fleet.viz.get(&w.source)) {
                (None, Some(v)) => (v.kpis.needs, v.agents.iter().filter(|a| !self.fleet.placed.contains(&battleground_state::NodeRef::source(w.source.as_str(), a.path.as_str()))).count()),
                (Some(a), Some(v)) => (usize::from(v.agent(&a.path).is_some_and(|x| x.needs.is_some())), 0),
                _ => (0, 0),
            } };
            let focused = w.node.is_some_and(|id| self.focused_node == Some(id));
            let go = Widget { source: w.source.clone(), agent: w.agent.clone(), name: w.name.clone(), color: w.color, node: w.node };
            let scope = scope_of(w);
            let scope_name = scope.as_ref().map_or_else(|| "widgets".to_string(), |s| format!("widgets:{s}"));
            let mut place = SideDrag::new("widgets", scope_name, key(w), &w.name);
            place.shown = shown[&scope].clone();
            let group: gpui::SharedString = format!("side-widget-{}", key(w)).into();
            let el = row()
                .group(group.clone())
                .when(!block, |d| d.pl(px(24.)))
                .when(block, |d| d.pl(px(2.)))
                .when(focused, |d| d.bg(rgb(theme::t().surface_hi)))
                .when(block, |d| {
                    // ▸ when it has agents of its own to fold; a gap keeps the rows lined up.
                    if has_agents { d.child(self.fold_chevron(fold.clone(), cx)) } else { d.child(div().flex_none().w(px(12.))) }
                })
                .when(block, |d| {
                    let (item, p) = (SideItem::Fleet(w.source.clone()), place.clone());
                    d.on_mouse_down(MouseButton::Right, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        v.toggle_side_menu(item.clone(), v.side_menu_at(ev), Some(p.clone()));
                        cx.stop_propagation();
                        cx.notify();
                    }))
                })
                .child(div().size(px(8.)).flex_none().when(block, |d| d.rounded(px(2.))).when(!block, |d| d.rounded_full()).bg(w.color))
                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(text).child(w.name.clone()))
                .children(elsewhere.map(|p| div().flex_none().max_w(px(90.)).overflow_hidden().whitespace_nowrap().text_size(px(10.)).text_color(dim).child(p)))
                .when(needs > 0, |d| d.child(div().text_color(c(pal::fail())).child(format!("● {needs}"))))
                .when(block, |d| d.child(div().text_color(dim).child(format!("{count}"))))
                .when(block, |d| d.child(self.side_row_actions(SideItem::Fleet(w.source.clone()), group.clone(), Some(place.clone()), cx)));
            out.push(
                self.sortable(el, place, &shown[&scope], cx)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.go_to(&go, cx);
                        cx.notify();
                    }))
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
                    .on_mouse_down(MouseButton::Left, cx.listener(|v, _: &MouseDownEvent, _, cx| {
                        v.fleet.settings_open = true;
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(div().size(px(8.)).flex_none().rounded(px(2.)).border_1().border_color(dim))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(dim).child(format!("{} fleet", crate::remote::clean(name))))
                    .child(div().text_color(dim).child(state))
                    .into_any_element(),
            );
        }
        out
    }

    /// The Settings overlay.
    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.fleet.settings_rect = None;
        if !self.fleet.settings_open {
            return None;
        }
        let (vw, _) = self.last_viewport;
        let left = ((vw - PANEL_W) / 2.).max(8.);
        let here = self.project_name(self.project.as_ref());
        let section = |t: String| div().pt(px(10.)).pb(px(4.)).text_size(px(10.5)).text_color(c(pal::faint())).font_family(MONO).child(t);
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
                    .child(div().flex_none().font_family(MONO).text_color(c(pal::text())).child(crate::remote::clean(&name)))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(c(if color == pal::ok() { pal::dim() } else { color })).child(word))
                    .child(switch(on).on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.set_source_enabled(&toggle_name, !on, cx);
                        cx.stop_propagation();
                        cx.notify();
                    })))
                    .into_any_element(),
            );
            if on {
                let block = self.block_index(&name).map(|i| self.nodes[i].project.clone());
                let (line, act) = match &block {
                    Some(p) if *p == self.project => (format!("fleet on {here} (this canvas)"), "Go to it"),
                    Some(p) => (format!("fleet on {}", self.project_name(p.as_ref())), "Place on this canvas"),
                    None => ("no fleet yet".to_string(), ""),
                };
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
                            d.child(button(act).text_size(px(11.)).on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                v.place_fleet_here(&place_name, cx);
                                cx.stop_propagation();
                                cx.notify();
                            })))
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
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.set_hud_here(!hud, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .into_any_element(),
        );
        body.push(
            pref_row("Collapsed to a bar".into(), "everywhere", collapsed)
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.set_hud_collapsed(!collapsed, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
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
