//! Property tests (plan 5.3): `config::parse` and its helpers on random
//! text. The rule for each: a config file is typed by a person, so nothing
//! in it may panic the app, and what the app writes must read back.

use proptest::prelude::*;

use crate::settings::{self, Kind, SETTINGS, Value};
use crate::theme::{parse_hex, parse_scheme};
use crate::{Config, check_source_name, parse};

/// Text that looks like KDL: the characters the grammar uses, so the
/// parser gets past its first byte more often than with random bytes.
fn kdl_soup() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            Just("font ".to_string()),
            Just("terminal ".to_string()),
            Just("host ".to_string()),
            Just("source ".to_string()),
            Just("colors ".to_string()),
            Just("agent ".to_string()),
            Just("size=".to_string()),
            Just("padding=".to_string()),
            Just("scrollback=".to_string()),
            Just("{ ".to_string()),
            Just("} ".to_string()),
            Just("\"".to_string()),
            Just("#true ".to_string()),
            Just("\n".to_string()),
            Just("// ".to_string()),
            Just("/* ".to_string()),
            Just("\\".to_string()),
            "[ -~]{0,6}",
            "[0-9.eE+-]{1,8}",
            "\\PC{0,4}",
        ],
        0..24,
    )
    .prop_map(|parts| parts.concat())
}

/// A value for one setting, of the right kind, that its `check` accepts.
fn value_for(k: Kind) -> BoxedStrategy<Value> {
    match k {
        Kind::Number { min, max, .. } => (min as i64..=max as i64).prop_map(|n| Value::Num(n as f64)).boxed(),
        Kind::Toggle => any::<bool>().prop_map(Value::Bool).boxed(),
        Kind::Choice(words) => proptest::sample::select(words).prop_map(|w| Value::Text(w.to_string())).boxed(),
        Kind::Text => "[a-zA-Z0-9 _./\"\\\\-]{1,16}".prop_map(Value::Text).boxed(),
    }
}

fn changes() -> impl Strategy<Value = Vec<(String, Value)>> {
    let one = (0..SETTINGS.len()).prop_flat_map(|i| value_for(SETTINGS[i].kind).prop_map(move |v| (SETTINGS[i].key.to_string(), v)));
    proptest::collection::vec(one, 0..12)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Any text at all: a `Config` comes back, and what it holds is usable.
    #[test]
    fn parse_any_text_never_panics(text in "\\PC{0,200}") {
        let (c, _problems) = parse(&text);
        prop_assert!(c.font.size.is_finite() && c.font.line_height.is_finite() && c.padding.is_finite());
    }

    #[test]
    fn parse_kdl_soup_never_panics(text in kdl_soup()) {
        let (c, _problems) = parse(&text);
        prop_assert!(c.font.size.is_finite() && c.padding.is_finite());
    }

    /// The same text reads the same way twice.
    #[test]
    fn parse_is_deterministic(text in kdl_soup()) {
        prop_assert_eq!(parse(&text), parse(&text));
    }

    /// What the app saves from its Settings (`settings::kdl`) reads back as
    /// the same values, with no problems.
    #[test]
    fn saved_settings_read_back(changes in changes()) {
        let (c, applied) = settings::overlay(&Config::default(), &changes);
        let text = settings::kdl(&settings::values(&c));
        let (back, problems) = parse(&text);
        prop_assert!(problems.is_empty(), "{problems:?}\n{text}\n{applied:?}");
        let vals = |c: &Config| settings::values(c).into_iter().map(|(s, v)| (s.key, v)).collect::<Vec<_>>();
        prop_assert_eq!(vals(&back), vals(&c), "{}", text);
    }

    /// A number setting written out of range is refused or clamped, never
    /// stored as it is.
    #[test]
    fn numbers_out_of_range_do_not_get_in(far in -1e12f64..1e12, t in -0.5f64..1.5, near in any::<bool>()) {
        for s in SETTINGS {
            if let Kind::Number { min, max, .. } = s.kind {
                // Around the bounds of this setting (on both sides of each), or far away.
                let n = if near { min + t * (max - min) } else { far };
                let mut c = Config::default();
                if s.apply(&mut c, Value::Num(n)).is_ok() {
                    let Value::Num(got) = (s.get)(&c) else { panic!("{} isn't a number", s.key) };
                    prop_assert!(got >= min - 1e-3 && got <= max + 1e-3, "{}: {n} stored as {got}", s.key);
                }
            }
        }
    }

    #[test]
    fn hex_colors_round_trip(rgb in 0u32..=0xff_ffff) {
        prop_assert_eq!(parse_hex(&format!("#{rgb:06x}")), Some(rgb));
        prop_assert_eq!(parse_hex(&format!("#{rgb:06X}")), Some(rgb));
    }

    #[test]
    fn short_hex_doubles_each_digit(r in 0u32..16, g in 0u32..16, b in 0u32..16) {
        prop_assert_eq!(parse_hex(&format!("#{r:x}{g:x}{b:x}")), Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17)));
    }

    #[test]
    fn hex_parse_never_panics_and_stays_in_24_bits(s in "\\PC{0,12}") {
        if let Some(v) = parse_hex(&s) {
            prop_assert!(v <= 0xff_ffff);
        }
    }

    #[test]
    fn scheme_parse_never_panics(text in kdl_soup()) {
        let _ = parse_scheme(&text, "fallback");
    }

    /// A source name accepted is the shape `bgr` addresses need: one line
    /// of `a-z 0-9 - _`, starting with a letter, and never `:` or `/`.
    #[test]
    fn source_names_that_pass_are_address_safe(name in prop_oneof!["\\PC{0,40}", "[a-z][a-z0-9_-]{0,40}", "[a-z][a-z0-9_:/ -]{0,12}"]) {
        if check_source_name(&name).is_ok() {
            prop_assert!((1..=32).contains(&name.len()));
            prop_assert!(name.starts_with(|c: char| c.is_ascii_lowercase()));
            prop_assert!(name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_'));
        }
    }
}
