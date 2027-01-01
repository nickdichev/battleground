//! A list to choose from: rows, a cursor, and what has been typed to
//! filter them. The ⌘K palette's lists and the menus that open further
//! lists (Add widget ▸, Start agent ▸) all keep their rows in one of
//! these, so they take the same keys everywhere:
//!
//! - ↑↓ (and ⌃P ⌃N) move; typing filters (letters in order, as ⌘K does);
//!   ⌫ takes a character back, ⌥⌫ a word, ⌘⌫ the whole filter; ⌘V pastes.
//! - Enter (or →, on a row that opens another list) chooses.
//! - Esc (or ← while nothing is typed) goes back.
//!
//! It holds no view state and draws nothing: [`List::key`] says what a key
//! did, and the caller acts on it. `T` is what a row stands for.

use gpui::Modifiers;

/// One row.
#[derive(Clone, Debug, PartialEq)]
pub struct Row<T> {
    pub label: String,
    /// Shown on the right, faint: a state, a count, why it can't be used.
    pub right: String,
    pub value: T,
    /// Choosing it opens another list (drawn with ▸; → chooses it too).
    pub more: bool,
    /// Where things are now (drawn with ✓; the cursor starts here).
    pub current: bool,
    /// Can't be used now: drawn faint. Choosing it still returns its value,
    /// so the caller can say why.
    pub off: bool,
}

impl<T> Row<T> {
    pub fn new(label: impl Into<String>, value: T) -> Row<T> {
        Row { label: label.into(), right: String::new(), value, more: false, current: false, off: false }
    }

    pub fn right(mut self, right: impl Into<String>) -> Row<T> {
        self.right = right.into();
        self
    }

    pub fn more(mut self) -> Row<T> {
        self.more = true;
        self
    }

    pub fn current(mut self, yes: bool) -> Row<T> {
        self.current = yes;
        self
    }

    pub fn off(mut self, yes: bool) -> Row<T> {
        self.off = yes;
        self
    }
}

/// What a key did to a list.
#[derive(Debug, PartialEq)]
pub enum Outcome<T> {
    /// Moved, filtered, or nothing: draw it again.
    Stay,
    /// This row was chosen.
    Chose(T),
    /// Esc: back to where the list came from.
    Back,
}

#[derive(Clone, Debug)]
pub struct List<T> {
    /// What the list is for, shown above it.
    pub title: String,
    rows: Vec<Row<T>>,
    query: String,
    /// Index into the rows shown (the ones the filter keeps).
    cursor: usize,
}

impl<T: Clone> List<T> {
    /// The cursor starts on the current row, else the first.
    pub fn new(title: impl Into<String>, rows: Vec<Row<T>>) -> List<T> {
        let cursor = rows.iter().position(|r| r.current).unwrap_or(0);
        List { title: title.into(), rows, query: String::new(), cursor }
    }

    /// The rows the filter keeps, in order.
    pub fn shown(&self) -> Vec<&Row<T>> {
        self.rows.iter().filter(|r| fuzzy(&self.query, &r.label)).collect()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Put the cursor on shown row `k` (the pointer moved over it).
    pub fn set_cursor(&mut self, k: usize) {
        self.cursor = k.min(self.shown().len().saturating_sub(1));
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Shown row `k`'s value (a click on it).
    pub fn pick(&self, k: usize) -> Option<T> {
        self.shown().get(k).map(|r| r.value.clone())
    }

    /// Text pasted into the filter.
    pub fn paste(&mut self, text: &str) {
        self.query.push_str(&one_line(text));
        self.cursor = 0;
    }

    /// A key, as `key` (gpui's name for it), its modifiers and the text it
    /// types. ⌘V is the caller's (it needs the clipboard): [`List::paste`].
    pub fn key(&mut self, key: &str, m: &Modifiers, typed: Option<&str>) -> Outcome<T> {
        let n = self.shown().len();
        match key {
            "escape" => return Outcome::Back,
            "left" if self.query.is_empty() => return Outcome::Back,
            "up" => self.cursor = self.cursor.saturating_sub(1),
            "p" if m.control => self.cursor = self.cursor.saturating_sub(1),
            "down" => self.cursor = (self.cursor + 1).min(n.saturating_sub(1)),
            "n" if m.control => self.cursor = (self.cursor + 1).min(n.saturating_sub(1)),
            "enter" => {
                if let Some(v) = self.pick(self.cursor) {
                    return Outcome::Chose(v);
                }
            }
            "right" => {
                if let Some(r) = self.shown().get(self.cursor).filter(|r| r.more) {
                    return Outcome::Chose(r.value.clone());
                }
            }
            "backspace" => {
                if m.platform {
                    self.query.clear();
                } else if m.alt {
                    let keep = self.query.trim_end().rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
                    self.query.truncate(keep);
                } else {
                    self.query.pop();
                }
                self.cursor = 0;
            }
            _ if m.platform || m.control => {}
            _ => {
                if let Some(ch) = typed.filter(|c| !c.chars().any(char::is_control)) {
                    self.query.push_str(ch);
                    self.cursor = 0;
                }
            }
        }
        Outcome::Stay
    }
}

/// Every query character appears in the title, in order (case-insensitive).
pub fn fuzzy(query: &str, title: &str) -> bool {
    let mut t = title.chars().flat_map(char::to_lowercase);
    query.chars().flat_map(char::to_lowercase).filter(|c| !c.is_whitespace()).all(|q| t.any(|c| c == q))
}

/// Pasted text as one line: control characters go, each run of spaces,
/// tabs and line breaks becomes one space, and the ends are trimmed (a
/// copied URL often carries a trailing newline).
pub fn one_line(t: &str) -> String {
    let t: String = t.chars().filter(|c| c.is_whitespace() || !c.is_control()).collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Modifiers {
        Modifiers::default()
    }

    fn list() -> List<u8> {
        List::new("Machines", vec![Row::new("local", 1), Row::new("mini", 2).current(true), Row::new("box", 3).more()])
    }

    #[test]
    fn starts_on_the_current_row() {
        assert_eq!(list().cursor(), 1);
        assert_eq!(List::new("x", vec![Row::new("a", 1), Row::new("b", 2)]).cursor(), 0);
    }

    #[test]
    fn moves_and_chooses() {
        let mut l = list();
        assert_eq!(l.key("down", &none(), None), Outcome::Stay);
        assert_eq!(l.key("down", &none(), None), Outcome::Stay);
        assert_eq!(l.cursor(), 2);
        assert_eq!(l.key("enter", &none(), None), Outcome::Chose(3));
        l.key("up", &none(), None);
        l.key("up", &none(), None);
        l.key("up", &none(), None);
        assert_eq!(l.cursor(), 0);
        let ctrl = Modifiers { control: true, ..Default::default() };
        l.key("n", &ctrl, Some("n"));
        assert_eq!(l.cursor(), 1);
        assert_eq!(l.query(), "", "⌃N moves, it doesn't type");
    }

    #[test]
    fn right_only_opens_rows_with_more() {
        let mut l = list();
        assert_eq!(l.key("right", &none(), None), Outcome::Stay);
        l.key("down", &none(), None);
        assert_eq!(l.key("right", &none(), None), Outcome::Chose(3));
    }

    #[test]
    fn typing_filters_and_resets_the_cursor() {
        let mut l = list();
        l.key("b", &none(), Some("b"));
        assert_eq!(l.shown().iter().map(|r| r.value).collect::<Vec<_>>(), [3]);
        assert_eq!(l.cursor(), 0);
        assert_eq!(l.key("enter", &none(), None), Outcome::Chose(3));
        // Nothing matches: Enter does nothing.
        l.key("z", &none(), Some("z"));
        assert!(l.shown().is_empty());
        assert_eq!(l.key("enter", &none(), None), Outcome::Stay);
        // ⌘⌫ clears the filter.
        l.key("backspace", &Modifiers { platform: true, ..Default::default() }, None);
        assert_eq!((l.query(), l.shown().len()), ("", 3));
    }

    #[test]
    fn esc_and_left_go_back() {
        let mut l = list();
        assert_eq!(l.key("escape", &none(), None), Outcome::Back);
        assert_eq!(l.key("left", &none(), None), Outcome::Back);
        // ← with something typed stays (it would only be a caret move).
        l.key("m", &none(), Some("m"));
        assert_eq!(l.key("left", &none(), None), Outcome::Stay);
        assert_eq!(l.key("escape", &none(), None), Outcome::Back);
    }

    #[test]
    fn digits_filter_and_control_text_is_dropped() {
        // Machine and agent names have digits: they filter, never pick.
        let mut l = List::new("x", vec![Row::new("agent-1", 1), Row::new("agent-2", 2)]);
        l.key("2", &none(), Some("2"));
        assert_eq!(l.pick(0), Some(2));
        l.key("x", &none(), Some("\u{1b}"));
        assert_eq!(l.query(), "2");
        l.paste("  agent\n");
        assert_eq!(l.query(), "2agent");
    }

    #[test]
    fn set_cursor_stays_inside() {
        let mut l = list();
        l.set_cursor(99);
        assert_eq!(l.cursor(), 2);
    }

    #[test]
    fn fuzzy_matches_in_order() {
        assert!(fuzzy("", "Start agent"));
        assert!(fuzzy("sta ag", "Start agent"));
        assert!(fuzzy("todo", "Create todo card"));
        assert!(!fuzzy("agent start", "Start agent"));
    }

    #[test]
    fn pasted_text_is_one_clean_line() {
        assert_eq!(one_line("https://example.com/a?b=1\n"), "https://example.com/a?b=1");
        assert_eq!(one_line("  a\r\nb\tc\u{1b}[0m "), "a b c[0m");
        assert_eq!(one_line("\n\n"), "");
    }
}
