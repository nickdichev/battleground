//! Color schemes in the app: ⌘K → Color scheme… and Settings → Appearance
//! pick one live; the choice is `bg-view`'s `theme` (this computer's, never
//! the config file, which Nix writes) and wins over the config's `theme`.
//! The config's `colors { }` still go on top (`theme.rs`).

use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, div, prelude::*, px};
use serde_json::Value;

use super::{CanvasView, writes};
use crate::theme;

/// A row of a scheme's colors, to tell schemes apart at a glance.
pub fn swatch(name: &str) -> AnyElement {
    let Some(s) = crate::settings::loaded().schemes.iter().find(|s| s.name == name) else {
        return div().into_any_element();
    };
    let k = &s.colors;
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(3.))
        .px(px(4.))
        .py(px(3.))
        .rounded(px(4.))
        .bg(theme::c(k.bg))
        .border_1()
        .border_color(theme::c(theme::t().border))
        .child(div().text_size(px(10.)).text_color(theme::c(k.text)).pr(px(2.)).child("Aa"))
        .children([k.accent, k.ok, k.warn, k.err, k.info].map(|v| div().size(px(8.)).rounded_full().bg(theme::c(v))))
        .into_any_element()
}

impl CanvasView {
    /// `bg-view`'s `theme`, when the app starts.
    pub(super) fn apply_theme_view(&mut self, view: &Value, cx: &mut Context<Self>) {
        if let Some(name) = view.get("theme").and_then(Value::as_str)
            && name != theme::current()
        {
            if theme::set(name) {
                self.theme_changed(cx);
            } else {
                self.status = format!("Color scheme {:?} (saved here) isn't there any more; showing {}", crate::remote::clean(name), theme::current());
            }
        }
    }

    /// Show scheme `name` everywhere; `save` remembers it in `bg-view`.
    pub(super) fn set_scheme(&mut self, name: &str, save: bool, cx: &mut Context<Self>) {
        if name != theme::current() {
            if !theme::set(name) {
                self.status = format!("No color scheme called {:?}", crate::remote::clean(name));
                return;
            }
            self.theme_changed(cx);
        }
        if !save {
            return;
        }
        self.status = format!("Color scheme: {name}");
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::View { key: "theme", value: Value::from(name) });
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let v = Value::from(name);
        self.run_write(cx, "the view", &[writes::VIEW_LANE.to_string()], async move { s.set_view("theme", v).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("Color scheme not saved: {}", crate::remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    /// Everything that keeps a color from the scheme picks up the new one:
    /// workspaces (rebuilt from the documents), terminals (on their next
    /// frame, `theme::generation`), the rest on the next render.
    fn theme_changed(&mut self, cx: &mut Context<Self>) {
        self.canvas_dirty = true;
        self.sync_if_dirty(cx);
        cx.notify();
    }

    /// Settings → Appearance: every scheme, the one shown marked.
    pub(super) fn appearance_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let now = theme::current();
        let t = theme::t();
        theme::names()
            .into_iter()
            .map(|name| {
                let on = name == now;
                let pick = name.clone();
                let user = crate::settings::loaded().schemes.iter().any(|s| s.name == name && s.path.is_some());
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme::c(t.surface_hi)))
                    .hover(|d| d.bg(theme::c(t.surface_hi)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.set_scheme(&pick, true, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(div().w(px(12.)).flex_none().text_color(theme::c(t.accent)).child(if on { "✓" } else { "" }))
                    .child(div().flex_1().min_w_0().truncate().text_color(theme::c(t.text)).child(name.clone()))
                    .when(user, |d| d.child(div().flex_none().text_size(px(10.5)).text_color(theme::c(t.text_faint)).child("yours")))
                    .child(swatch(&name))
                    .into_any_element()
            })
            .collect()
    }
}
