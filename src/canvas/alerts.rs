//! A SigNoz source's alerts on the canvas (`docs/design/signoz.md`, step
//! 1b): one card per alert rule that is on, in alerts widgets
//! (`widgets.rs`), laid out by `lay_alerts`. Read-only: silencing stays in
//! SigNoz, reached with **Open in SigNoz ↗**.
//!
//! - **Firing first**, then pending and recovering, each by severity, then
//!   the oldest. A rule SigNoz stopped listing (`inactive`) stays, faint,
//!   for [`RECOVERED_SHOWN`] after it ended, then leaves the widget.
//! - **A card says only what the record says**: the severity and state as
//!   sent, how long it has been on (or when it ended), its labels and the
//!   rule's description. Every string is the rule author's: cleaned, shown
//!   as text, never acted on.
//! - **The filter** (`wfilter.rs`): the name, `state:`, `severity:` and
//!   `label:<key>=<value>` for any of the rule's labels.
//! - **An alert dragged out of its widget is placed on its own**, as a
//!   decision or a deploy target is.

use battleground_source::signoz::Alert;
use battleground_source::{NodeAddr, text};
use gpui::{AnyElement, Context, Hsla, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};

use super::fleetviz::pal;
use super::{CanvasView, Node};
use crate::terminal::Mono as _;
use crate::theme::Tone;
use crate::ui::chip::{Chip, Look};
use crate::ui::text::{TextSize, TextStyle as _};

/// A card, in world units.
pub const CARD_W: f32 = 420.;
pub const CARD_H: f32 = 230.;
pub const GAP: f32 = 24.;
/// Columns with no width set.
pub const COLS: usize = 2;
/// How long a recovered alert stays in its widget, faint (seconds).
pub const RECOVERED_SHOWN: f64 = 600.;
/// Labels listed on a card (the rest are counted).
const LABELS_SHOWN: usize = 4;

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// A card's accent: firing by severity (critical and error red, the rest
/// amber), pending blue, recovering green, ended faint.
pub(super) fn alert_tone(a: &Alert) -> Tone {
    match a.state.as_str() {
        "firing" => match a.rank().1 {
            0 | 1 => Tone::Err,
            _ => Tone::Warn,
        },
        "pending" => Tone::Info,
        "recovering" => Tone::Ok,
        _ => Tone::TextFaint,
    }
}

fn severity_color(a: &Alert) -> u32 {
    match a.rank().1 {
        0 | 1 => pal::fail(),
        2 => pal::timeout(),
        3 => pal::accent(),
        _ => pal::faint(),
    }
}

fn state_color(a: &Alert) -> u32 {
    match a.state.as_str() {
        "firing" => pal::fail(),
        "pending" => pal::run(),
        "recovering" => pal::ok(),
        _ => pal::faint(),
    }
}

/// Whether an alert is drawn in a widget at `now`: on, or ended less than
/// [`RECOVERED_SHOWN`] ago. An ended one with no end time is not.
pub fn shown_at(a: &Alert, now: f64) -> bool {
    a.is_active() || a.ended().is_some_and(|e| now - e < RECOVERED_SHOWN)
}

/// The order of a widget's alerts: what is on (firing, pending,
/// recovering, each by severity, then the oldest), then the recovered, the
/// latest first.
pub fn order(a: &Alert, b: &Alert) -> std::cmp::Ordering {
    b.is_active()
        .cmp(&a.is_active())
        .then_with(|| a.rank().cmp(&b.rank()))
        .then_with(|| if a.is_active() { a.since().unwrap_or(0.).total_cmp(&b.since().unwrap_or(0.)) } else { b.ended().unwrap_or(0.).total_cmp(&a.ended().unwrap_or(0.)) })
        .then_with(|| a.id.cmp(&b.id))
}

/// An alert's labels as filter words and card lines: `key=value`, the
/// severity left out (it has its own chip).
pub fn label_words(a: &Alert) -> Vec<String> {
    a.labels.iter().filter(|(k, _)| k.as_str() != "severity").map(|(k, v)| format!("{k}={v}")).collect()
}

/// The link into SigNoz's UI, if it is a web one (the adapter builds it,
/// but the rule id in it is SigNoz's).
fn web_link(a: &Alert) -> Option<String> {
    Some(a.url.clone()).filter(|u| u.starts_with("https://"))
}

impl CanvasView {
    /// The alert behind a canvas node.
    fn alert_of(&self, n: &Node) -> Option<(NodeAddr, Alert)> {
        let a = self.source_node_of(n).filter(|a| a.kind() == "alert")?.clone();
        let al = self.fleet_model(&a.source)?.alerts.get(&a.path)?.clone();
        Some((a, al))
    }

    /// `bgr open signoz:alert/<rule id>`: fly to its card.
    pub(super) fn fly_to_alert(&mut self, alert: &NodeAddr, cx: &mut Context<Self>) {
        match self.source_node_index(alert).map(|i| self.nodes[i].id) {
            Some(id) => {
                self.fly_to_node(id, cx);
                self.status = format!("{alert}");
            }
            None => self.status = format!("{alert}: not on the canvas (recovered, not listed, or its widgets' filters leave it out)"),
        }
    }

    /// An alert card's body: chips, how long, labels, the description, the
    /// link into SigNoz.
    pub(super) fn alert_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
        let clean = |s: &str| crate::remote::clean(s);
        let Some((_, a)) = self.alert_of(&self.nodes[i]) else {
            return div().flex_1().p(u(14.)).child(mono(TextSize::Body, pal::dim()).child("no longer in the source's snapshot")).into_any_element();
        };
        let now = super::fleet::now_secs();
        let on = a.is_active();

        let mut chips = Vec::new();
        if !a.severity.is_empty() {
            chips.push(Chip::new(clean(&a.severity), c(severity_color(&a)), Look::Outline).zoom(z).build());
        }
        let state = if a.state.is_empty() { "unknown".to_string() } else { clean(&a.state) };
        chips.push(Chip::new(state, c(state_color(&a)), Look::Outline).zoom(z).build());
        let when = match (on, a.since(), a.ended()) {
            (true, Some(t), _) => format!("for {}", text::duration(now - t)),
            (false, _, Some(e)) => format!("ended {} ago", text::duration(now - e)),
            _ => String::new(),
        };

        let labels = label_words(&a);
        let more = labels.len().saturating_sub(LABELS_SHOWN);
        let mut lines: Vec<AnyElement> = labels.iter().take(LABELS_SHOWN).map(|l| mono(TextSize::Meta, pal::dim()).truncate().child(clean(l)).into_any_element()).collect();
        if more > 0 {
            lines.push(mono(TextSize::Small, pal::faint()).child(format!("+{more} more labels")).into_any_element());
        }
        let description = a.description.trim();
        let link = web_link(&a).map(|url| {
            div()
                .flex_none()
                .px(u(9.))
                .py(u(4.))
                .rounded(u(6.))
                .border_1()
                .border_color(c(pal::line()))
                .bg(c(pal::panel2()))
                .text_size(px(11.5 * z))
                .text_color(c(pal::text()))
                .mono()
                .whitespace_nowrap()
                .cursor_pointer()
                .child("Open in SigNoz ↗")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        cx.open_url(&url);
                        v.status = crate::remote::clean(&format!("opened {url}"));
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
        });

        div()
            .flex_1()
            .w_full()
            .min_h_0()
            .bg(c(pal::panel()))
            .p(u(12.))
            .flex()
            .flex_col()
            .gap(u(8.))
            .overflow_hidden()
            .when(!on, |d| d.opacity(0.55))
            .child(div().flex_none().flex().items_center().gap(u(6.)).children(chips).when(!when.is_empty(), |d| d.child(mono(TextSize::Meta, pal::dim()).flex_none().child(when))))
            .when(!lines.is_empty(), |d| d.child(div().flex_none().flex().flex_col().gap(u(3.)).children(lines)))
            .child(mono(TextSize::Meta, pal::text()).flex_1().min_h_0().overflow_hidden().when(!description.is_empty(), |d| d.child(clean(description))))
            .when_some(link, |d, l| d.child(div().flex_none().flex().child(l)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_source::fakesignoz::alert;

    fn ended(mut a: Alert, at: u64) -> Alert {
        a.state = "inactive".into();
        a.ended_at = Some(at.into());
        a
    }

    #[test]
    fn a_recovered_alert_stays_ten_minutes() {
        let a = ended(alert("1", "x", "firing", "critical", 100, &[]), 1000);
        assert!(shown_at(&a, 1000.));
        assert!(shown_at(&a, 1599.));
        assert!(!shown_at(&a, 1600.));
        // Ended, but no end time: not shown.
        let mut b = alert("2", "y", "inactive", "critical", 100, &[]);
        b.ended_at = None;
        assert!(!shown_at(&b, 1000.));
        assert!(shown_at(&alert("3", "z", "pending", "", 100, &[]), 1e9));
    }

    #[test]
    fn firing_first_then_severity_then_oldest_then_the_recovered() {
        let mut v = [
            ended(alert("r-old", "", "firing", "critical", 0, &[]), 100),
            alert("pend", "", "pending", "critical", 50, &[]),
            alert("warn", "", "firing", "warning", 10, &[]),
            ended(alert("r-new", "", "firing", "critical", 0, &[]), 200),
            alert("crit-new", "", "firing", "critical", 90, &[]),
            alert("crit-old", "", "firing", "critical", 20, &[]),
        ];
        v.sort_by(order);
        let got: Vec<&str> = v.iter().map(|a| a.rule_id.as_str()).collect();
        assert_eq!(got, ["crit-old", "crit-new", "warn", "pend", "r-new", "r-old"]);
    }

    #[test]
    fn tones_and_labels() {
        assert_eq!(alert_tone(&alert("1", "", "firing", "critical", 0, &[])), Tone::Err);
        assert_eq!(alert_tone(&alert("1", "", "firing", "warning", 0, &[])), Tone::Warn);
        assert_eq!(alert_tone(&alert("1", "", "firing", "p9", 0, &[])), Tone::Warn);
        assert_eq!(alert_tone(&alert("1", "", "pending", "critical", 0, &[])), Tone::Info);
        assert_eq!(alert_tone(&alert("1", "", "recovering", "critical", 0, &[])), Tone::Ok);
        assert_eq!(alert_tone(&ended(alert("1", "", "firing", "critical", 0, &[]), 5)), Tone::TextFaint);
        // The fake adds the severity label; it is left out.
        let a = alert("1", "", "firing", "critical", 0, &[("service.name", "cms"), ("env", "prod")]);
        assert_eq!(label_words(&a), ["env=prod", "service.name=cms"]);
    }

    #[test]
    fn only_a_web_link_opens() {
        let mut a = alert("1", "", "firing", "critical", 0, &[]);
        assert!(web_link(&a).is_some());
        for bad in ["javascript:alert(1)", "file:///Applications/Calculator.app", "http://x", ""] {
            a.url = bad.into();
            assert_eq!(web_link(&a), None, "{bad}");
        }
    }
}
