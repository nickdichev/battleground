//! A panic, told: the hook `main` installs (`battleground_config::panics`)
//! logs every panic and counts it; this looks at the count every second and
//! adds a line to the note box for panics not yet told. A panic on a
//! background thread ends only that thread, so the app keeps running, but
//! what the thread did (the watch loop, a reader) may have stopped: the
//! note asks for a restart.

use std::path::Path;
use std::time::Duration;

use gpui::Context;

use super::CanvasView;

const LOOK: Duration = Duration::from_secs(1);

impl CanvasView {
    /// Look at the panic count every second, for as long as the view lives.
    pub(super) fn watch_panics(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK).await;
                if this.update(cx, |v, cx| v.check_panics(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn check_panics(&mut self, cx: &mut Context<Self>) {
        let now = battleground_config::panics::count();
        if let Some(line) = panic_note(&mut self.panics_told, now, &battleground_config::panics::log_path()) {
            self.add_note(line);
            cx.notify();
        }
    }
}

/// The note for the panics after the `told` first of `now`, and `told`
/// moved up to `now`; `None` when there are none new.
fn panic_note(told: &mut u64, now: u64, log: &Path) -> Option<String> {
    let new = now.checked_sub(*told).filter(|&n| n > 0)?;
    *told = now;
    let what = if new == 1 { "a panic".to_string() } else { format!("{new} panics") };
    Some(format!("Something broke inside Battleground ({what}, logged in {}). It keeps running but may misbehave: restart it when you can.", log.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_new_panic_is_told_once() {
        let log = Path::new("/s/battleground/panic.log");
        let mut told = 0;
        assert_eq!(panic_note(&mut told, 0, log), None);
        let first = panic_note(&mut told, 1, log).unwrap();
        assert!(first.starts_with("Something broke inside Battleground (a panic, logged in /s/battleground/panic.log)"), "{first}");
        assert!(first.contains("restart it"), "{first}");
        assert_eq!(told, 1);
        // Told already: nothing until the next one.
        assert_eq!(panic_note(&mut told, 1, log), None);
        assert!(panic_note(&mut told, 4, log).unwrap().contains("(3 panics,"));
        assert_eq!(told, 4);
        assert_eq!(panic_note(&mut told, 4, log), None);
    }
}
