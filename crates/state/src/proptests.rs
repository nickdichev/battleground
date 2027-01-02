//! Property tests (plan 5.3) for the state layer: labels, ids, document
//! parsing, the cleaners, the operations and attention.
//!
//! Everything here reads text that other programs, other machines and
//! older or newer clients write, so the common rule is "any input: an
//! answer, never a panic", and the specific rules are the ones the code
//! documents (an operation applied to its own result changes nothing; a
//! node is never lost in a move; a cleaned string is safe to print).

use battleground_harness::{State as HState, Status as HStatus};
use battleground_hcclient::{Addr, Machine};
use proptest::prelude::*;
use proptest::sample::select;
use serde_json::{Map, Value, json};

use crate::attention::{Attention, Facts, Shown, World, attention};
use crate::doc::{self, Entry, Kind, RegionData};
use crate::keys::{NodeRef, RegionKey, mailbox_doc, new_region_id, region_doc, valid_region_id};
use crate::labels::{Decl, Hook, Offer, OfferedFile, Project, Restore};
use crate::ops::{self, CardChange, Cur, Edit, RegionChange};
use crate::rank::{self, Cand};
use crate::{Error, LayoutChange, clean, invisible};

// ----- generators -----

/// JSON of every type, floats included (huge, tiny, negative), so a field
/// of the wrong type or size turns up.
fn any_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>().prop_map(|f| serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)),
        "\\PC{0,10}".prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            proptest::collection::vec(("[a-z]{1,4}", inner), 0..4).prop_map(|kv| Value::Object(kv.into_iter().collect())),
        ]
    })
}

/// An object with some of `fields`, each holding any JSON: a record as an
/// untrusted writer might send it.
fn record(fields: &'static [&'static str]) -> impl Strategy<Value = Value> {
    proptest::collection::vec((select(fields), any_json()), 0..fields.len() + 2).prop_map(|kv| Value::Object(kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect()))
}

fn finite() -> impl Strategy<Value = f64> {
    -1e5f64..1e5
}

/// A node entry that parses.
fn good_entry() -> impl Strategy<Value = Map<String, Value>> {
    (proptest::option::of((finite(), finite())), 0u64..1000, proptest::option::of("[a-z ]{0,8}"), proptest::option::of(0u8..3)).prop_map(|(pos, placed, label, extra)| {
        let mut m = Map::new();
        if let Some((x, y)) = pos {
            m.insert("x".into(), json!(x));
            m.insert("y".into(), json!(y));
        }
        m.insert("placed".into(), placed.into());
        if let Some(l) = label {
            m.insert("label".into(), l.into());
        }
        if let Some(e) = extra {
            m.insert("from_the_future".into(), e.into());
        }
        m
    })
}

const KEYS: &[&str] = &["t/a/t1", "t/a/t2", "t/b/t1", "c/a/1", "s/portal/agent/x", "odd"];

fn node_key() -> impl Strategy<Value = String> {
    select(KEYS).prop_map(String::from)
}

/// A `nodes` map: good entries, and now and then junk that must survive.
fn nodes() -> impl Strategy<Value = Value> {
    proptest::collection::btree_map(node_key(), prop_oneof![4 => good_entry().prop_map(Value::Object), 1 => any_json()], 0..5).prop_map(|m| Value::Object(m.into_iter().collect()))
}

/// A document of any of our kinds, or not ours at all.
fn any_doc() -> impl Strategy<Value = Value> {
    let card = (
        proptest::option::of(select(&["[ ] a\n[x] b\n- c", "a\na\na", "[ ] a\n[ ] a", "", "plain"])),
        any::<bool>(),
        proptest::option::of(0u64..100),
        proptest::option::of(finite()),
    )
        .prop_map(|(text, archived, ms, dx)| {
            let mut c = json!({"archived": archived});
            if let Some(t) = text {
                c["text"] = t.into();
            }
            if let Some(ms) = ms {
                c["ms"] = ms.into();
            }
            if let Some(dx) = dx {
                c["pin"] = json!({"t": "t1", "dx": dx, "dy": 0});
            }
            c
        });
    let kinds = prop_oneof![Just("regions"), Just("region"), Just("cards"), Just("mail"), Just("restore"), Just("view")];
    let body = (
        kinds,
        prop_oneof![9 => Just(json!(1)), 1 => Just(json!(2)), 1 => Just(json!("x"))],
        nodes(),
        proptest::collection::btree_map((1u8..6).prop_map(|n| n.to_string()), card, 0..4),
        proptest::collection::btree_map((1u8..6).prop_map(|n| n.to_string()), record(&["id", "body", "read", "from"]), 0..4),
        proptest::option::of(0u64..8),
        proptest::option::of(any_json()),
    )
        .prop_map(|(kind, v, nodes, cards, mail, next, extra)| {
            let mut m = json!({"bg": kind, "v": v, "nodes": nodes, "cards": cards, "mail": mail, "claims": {"t1": {"pid": 5, "by": "x", "ms": 1}}, "regions": {}});
            if let Some(n) = next {
                m["next"] = n.into();
            }
            if let Some(e) = extra {
                m["zz_unknown"] = e;
            }
            m
        });
    prop_oneof![1 => Just(Value::Null), 1 => any_json(), 8 => body]
}

// ----- parsing documents -----

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Any JSON: a view comes back, within the limits the docs give.
    #[test]
    fn documents_parse_without_panic(v in any_doc(), n in any::<u64>()) {
        for k in [Kind::Regions, Kind::Region, Kind::Cards, Kind::Mail, Kind::Restore, Kind::View] {
            let _ = doc::envelope(k, &v);
        }
        let r = RegionData::parse(&v);
        prop_assert!(r.nodes.len() <= doc::MAX_NODES);
        prop_assert!(r.color.as_deref().is_none_or(doc::valid_color));
        for (_, e) in &r.nodes {
            if let Some(e) = e {
                check_entry(e)?;
            }
        }
        prop_assert!(doc::index_entries(&v).len() <= doc::MAX_REGIONS);
        prop_assert!(doc::index_entries(&v).iter().all(|(id, _)| valid_region_id(id)));
        prop_assert!(doc::cards(&v).len() <= doc::MAX_CARDS);
        let mail = doc::mail(&v);
        prop_assert!(mail.len() <= doc::MAX_MAIL && mail.windows(2).all(|w| w[0].n < w[1].n));
        let _ = doc::claims(&v);
        let _ = doc::CardData::parse(n, &v);
        let _ = doc::MailData::parse(n, &v);
        let _ = doc::Rect::parse(&v);
    }

    /// A node entry from a record of random types: used, it is within the
    /// clamps the code promises.
    #[test]
    fn entries_are_clamped(v in record(&["x", "y", "cols", "rows", "min", "font", "placed", "label", "w", "h", "filter"])) {
        if let Some(e) = Entry::parse(&v) {
            check_entry(&e)?;
        }
    }

    #[test]
    fn a_good_entry_parses(m in good_entry()) {
        let e = Entry::parse(&Value::Object(m.clone()));
        prop_assert!(e.is_some());
        prop_assert_eq!(e.unwrap().placed, m["placed"].as_u64().unwrap());
    }

    #[test]
    fn card_numbers_are_canonical(k in "\\PC{0,6}") {
        // A key that reads as a card number is that number written the one way.
        let doc = json!({"cards": {k.clone(): {}}});
        for c in doc::cards(&doc) {
            prop_assert_eq!(c.n.to_string(), k.clone());
        }
    }
}

fn check_entry(e: &Entry) -> Result<(), TestCaseError> {
    prop_assert!(e.placed <= doc::MAX_STAMP);
    if let Some((x, y)) = e.pos {
        prop_assert!(x.abs() <= doc::MAX_POS && y.abs() <= doc::MAX_POS);
    }
    prop_assert!(e.cols.is_none_or(|c| (2..=1000).contains(&c)) && e.rows.is_none_or(|r| (2..=500).contains(&r)));
    prop_assert!(e.font.is_none_or(|f| (4.0..=72.0).contains(&f)));
    prop_assert!(e.label.as_ref().is_none_or(|l| l.chars().count() <= doc::MAX_LABEL));
    prop_assert!(e.filter.as_ref().is_none_or(|l| l.chars().count() <= doc::MAX_FILTER));
    prop_assert!([e.w, e.h].iter().flatten().all(|s| (1.0..=doc::MAX_SIZE).contains(s)));
    Ok(())
}

/// Sizes from just under each document limit to well over it, so the
/// truncation runs (the generators above make four entries at most).
fn around(max: usize) -> impl Strategy<Value = usize> {
    prop_oneof![Just(max - 2), Just(max - 1), Just(max), Just(max + 1), Just(max + 20)]
}

proptest! {
    // Big documents: a few cases each keep this fast.
    #![proptest_config(ProptestConfig::with_cases(8))]

    /// More nodes than `MAX_NODES`: the first `MAX_NODES` in key order are
    /// read and the rest are counted as ignored.
    #[test]
    fn nodes_stop_at_the_limit(count in around(doc::MAX_NODES)) {
        let nodes: Map<String, Value> = (0..count).map(|i| (format!("t/a/t{i:05}"), json!({"placed": i}))).collect();
        let r = RegionData::parse(&json!({"nodes": nodes}));
        prop_assert_eq!(r.nodes.len(), count.min(doc::MAX_NODES));
        prop_assert_eq!(r.ignored, count.saturating_sub(doc::MAX_NODES));
        prop_assert!(r.nodes.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn cards_stop_at_the_limit(count in around(doc::MAX_CARDS)) {
        let cards: Map<String, Value> = (1..=count).map(|i| (i.to_string(), json!({"text": "x"}))).collect();
        prop_assert_eq!(doc::cards(&json!({"cards": cards})).len(), count.min(doc::MAX_CARDS));
    }

    /// Past `MAX_MAIL` the newest messages are the ones kept, oldest first.
    #[test]
    fn mail_keeps_the_newest_at_the_limit(count in around(doc::MAX_MAIL)) {
        let mail: Map<String, Value> = (1..=count).map(|i| (i.to_string(), json!({"id": i.to_string(), "body": "hi"}))).collect();
        let got = doc::mail(&json!({"mail": mail}));
        prop_assert_eq!(got.len(), count.min(doc::MAX_MAIL));
        prop_assert_eq!(got.last().map(|m| m.n), Some(count as u64));
        prop_assert_eq!(got.first().map(|m| m.n), Some((count - got.len() + 1) as u64));
        prop_assert!(got.windows(2).all(|w| w[0].n + 1 == w[1].n));
    }

    /// `bg-regions` keeps the oldest `MAX_REGIONS` valid ids.
    #[test]
    fn the_region_index_stops_at_the_limit(count in around(doc::MAX_REGIONS), junk in 0usize..5) {
        let mut regions: Map<String, Value> = (0..count).map(|i| (format!("{i:08}"), json!({"ms": i}))).collect();
        for j in 0..junk {
            regions.insert(format!("BAD{j}"), json!({"ms": 0}));
        }
        let got = doc::index_entries(&json!({"regions": regions}));
        prop_assert_eq!(got.len(), count.min(doc::MAX_REGIONS));
        prop_assert!(got.iter().all(|(id, _)| valid_region_id(id)));
        prop_assert!(got.windows(2).all(|w| w[0].1 <= w[1].1), "oldest first");
        prop_assert_eq!(got.last().map(|g| g.1), Some((got.len() - 1) as u64));
    }

    /// A label or a filter of any length, across the bound: cut to the
    /// limit, in characters (never in the middle of one), and kept whole
    /// when it fits.
    #[test]
    fn labels_and_filters_are_cut_at_their_limits(
        label in prop_oneof![proptest::collection::vec(proptest::char::any(), 0..300), proptest::collection::vec(Just('é'), doc::MAX_LABEL - 1..doc::MAX_LABEL + 3)],
        filter in proptest::collection::vec(proptest::char::any(), doc::MAX_FILTER - 2..doc::MAX_FILTER + 40),
    ) {
        let (label, filter): (String, String) = (label.into_iter().collect(), filter.into_iter().collect());
        let e = Entry::parse(&json!({"placed": 1, "label": label, "filter": filter})).unwrap();
        let (l, f) = (e.label.unwrap(), e.filter.unwrap());
        prop_assert_eq!(l.chars().count(), label.chars().count().min(doc::MAX_LABEL));
        prop_assert!(label.starts_with(&l));
        prop_assert_eq!(f.chars().count(), filter.chars().count().min(doc::MAX_FILTER));
        prop_assert!(filter.starts_with(&f));
    }
}

// ----- keys, ids, labels -----

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Any key parses, and writes back as the key it was: a key this client
    /// doesn't understand is kept, never rewritten.
    #[test]
    fn node_keys_write_back_as_read(key in "\\PC{0,24}|[tcs]/[a-z0-9]{0,3}/[a-z0-9/]{0,8}") {
        prop_assert_eq!(NodeRef::parse(&key).key(), key);
    }

    #[test]
    fn node_refs_round_trip(core in "[a-z0-9-]{1,8}", id in "[a-z0-9]{1,6}", n in any::<u64>(), path in "[a-z0-9]{1,5}(/[a-z0-9]{1,5}){0,2}") {
        for r in [NodeRef::terminal(&core, &id), NodeRef::card(&core, n), NodeRef::source(&core, &path)] {
            prop_assert_eq!(NodeRef::parse(&r.key()), r.clone());
            prop_assert!(r.is_known());
        }
    }

    #[test]
    fn region_ids(id in "\\PC{0,10}|[a-z0-9]{8}") {
        prop_assert!(valid_region_id(&new_region_id()));
        if valid_region_id(&id) {
            prop_assert_eq!(Kind::of_name(&region_doc(&id)), Some(Kind::Region));
        }
        prop_assert_eq!(Kind::of_name(&mailbox_doc(&id)), Some(Kind::Mail));
        let _ = Kind::of_name(&id);
        let k = RegionKey::new(Machine::Local, id.clone());
        prop_assert_eq!(k.doc(), region_doc(&id));
    }

    /// Any label text: an answer, never a panic.
    #[test]
    fn labels_parse_any_text(s in "\\PC{0,60}", v in any_json()) {
        for s in [s, v.to_string()] {
            let _ = (Hook::parse(&s), Decl::parse(&s), Restore::parse(&s), Project::parse(&s), Offer::parse(&s), crate::labels::ms(&s));
        }
    }

    /// A label written is the label read back.
    #[test]
    fn hook_round_trips(state in select(&[HState::Working, HState::Blocked, HState::Done, HState::Idle, HState::Unknown]),
                        kind in proptest::option::of("\\PC{1,8}"), msg in proptest::option::of("\\PC{1,20}"), ms in any::<u64>(), pid in proptest::option::of(any::<u64>())) {
        let h = Hook { status: HStatus { state, kind, message: msg }, ms, pid };
        prop_assert_eq!(Hook::parse(&h.to_label()), Some(h));
    }

    #[test]
    fn decl_round_trips(want in "\\PC{0,8}", msg in "\\PC{0,20}", ms in any::<u64>(), until in proptest::option::of(any::<u64>()), pid in proptest::option::of(any::<u64>()), turn in any::<u64>()) {
        let d = Decl { want, msg, ms, until_ms: until, pid, turn };
        prop_assert_eq!(Decl::parse(&d.to_label()), Some(d));
    }

    #[test]
    fn restore_round_trips(argv in proptest::collection::vec("\\PC{0,10}", 1..5), cwd in proptest::option::of("\\PC{1,12}"), pid in proptest::option::of(any::<u64>())) {
        let r = Restore { argv, cwd, pid };
        prop_assert_eq!(Restore::parse(&r.to_label()), Some(r));
    }

    #[test]
    fn project_round_trips(id in "\\PC{1,8}", core in "\\PC{1,8}", name in "\\PC{0,12}") {
        let p = Project { id, core, name };
        prop_assert_eq!(Project::parse(&p.to_label()), Some(p));
    }

    #[test]
    fn offer_round_trips(files in proptest::collection::vec(("/[a-zA-Z0-9 _.-]{1,12}[a-z]", any::<u64>()), 1..8), ms in any::<u64>(), pid in proptest::option::of(any::<u64>())) {
        let o = Offer { files: files.into_iter().map(|(path, bytes)| OfferedFile { path, bytes }).collect(), ms, pid };
        prop_assert_eq!(Offer::parse(&o.to_label()), Some(o.clone()));
        let total = o.total_bytes();
        prop_assert!(total >= o.files.iter().map(|f| f.bytes).max().unwrap_or(0));
    }

    #[test]
    fn ms_labels(n in any::<u64>(), pad in " {0,3}") {
        prop_assert_eq!(crate::labels::ms(&format!("{pad}{n}{pad}")), Some(n));
    }
}

// ----- the cleaners -----

/// The characters that must never reach a terminal: Unicode general
/// categories Cc (controls), Cf (format: soft hyphen, zero-width, bidi
/// marks and isolates, word joiner, invisible operators, the BOM, tag
/// characters), Zl and Zp (line and paragraph separators). Written out from
/// the Unicode character database, not from `invisible`, so that a gap in
/// the cleaner shows. (The same table is in `crates/cli/src/out.rs` and
/// `src/remote.rs`: a test cannot share it across crates without a new one.)
const HOSTILE: &[std::ops::RangeInclusive<char>] = &[
    '\u{0}'..='\u{1f}',
    '\u{7f}'..='\u{9f}',
    '\u{ad}'..='\u{ad}',
    '\u{600}'..='\u{605}',
    '\u{61c}'..='\u{61c}',
    '\u{6dd}'..='\u{6dd}',
    '\u{70f}'..='\u{70f}',
    '\u{890}'..='\u{891}',
    '\u{8e2}'..='\u{8e2}',
    '\u{180e}'..='\u{180e}',
    '\u{200b}'..='\u{200f}',
    '\u{2028}'..='\u{202e}',
    '\u{2060}'..='\u{2064}',
    '\u{2066}'..='\u{206f}',
    '\u{feff}'..='\u{feff}',
    '\u{fff9}'..='\u{fffb}',
    '\u{110bd}'..='\u{110bd}',
    '\u{110cd}'..='\u{110cd}',
    '\u{13430}'..='\u{1343f}',
    '\u{1bca0}'..='\u{1bca3}',
    '\u{1d173}'..='\u{1d17a}',
    '\u{e0001}'..='\u{e0001}',
    '\u{e0020}'..='\u{e007f}',
];

fn hostile(c: char) -> bool {
    HOSTILE.iter().any(|r| r.contains(&c))
}

/// Text from the whole scalar range, with the hostile characters (and a
/// few plain ones around them) drawn as often as any other.
fn hostile_text() -> impl Strategy<Value = String> {
    let ch = prop_oneof![
        4 => proptest::char::any(),
        4 => proptest::char::ranges(std::borrow::Cow::Borrowed(HOSTILE)),
        2 => proptest::char::range('a', 'z'),
        1 => Just('\n'),
        1 => Just('\t'),
    ];
    proptest::collection::vec(ch, 0..40).prop_map(|v| v.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// `clean` removes only what is hostile, keeps everything else in
    /// order, and cleaning again changes nothing. (Whether it removes all
    /// of the hostile is the next property.)
    #[test]
    fn clean_keeps_everything_else_and_is_idempotent(s in hostile_text()) {
        let c = clean(&s);
        prop_assert_eq!(clean(&c), c.clone());
        let plain = |t: &str| t.chars().filter(|&ch| !hostile(ch)).collect::<String>();
        prop_assert_eq!(plain(&c), plain(&s), "a character that is not hostile was lost or one appeared");
    }

    /// Scan bug 20: no control, format or separator character comes out.
    /// Fails today: the tag characters (U+E0001, U+E0020-E007F: text
    /// smuggled to agents), U+2060-2064, U+00AD and U+180E pass.
    #[test]
    #[ignore = "scan bug 20: clean lets Cf characters through (tag characters, U+2060-2064, U+00AD, U+180E, ...)"]
    fn clean_leaves_nothing_hostile(s in hostile_text()) {
        prop_assert!(!clean(&s).chars().any(hostile));
    }

    /// Text with nothing hostile in it comes back as it was.
    #[test]
    fn clean_keeps_plain_text(s in proptest::collection::vec(proptest::char::any().prop_filter("not hostile", |c| !hostile(*c)), 0..40)) {
        let s: String = s.into_iter().collect();
        prop_assert_eq!(clean(&s), s);
    }

    /// The characters `clean` does know are gone (a regression guard for
    /// what already works: `invisible` and the C0 and C1 controls).
    #[test]
    fn clean_removes_what_it_knows(s in hostile_text()) {
        prop_assert!(!clean(&s).chars().any(|c| c.is_control() || invisible(c)));
    }
}

// ----- operations -----

/// `f` on a document, then on its own result: the second changes nothing
/// and returns what the first returned (a card number, a claim result: a
/// retry that answered differently would tell the caller something else).
/// An error the first time (the operation refused this document) ends the
/// check; an error the second time is a failure.
fn again<R: std::fmt::Debug + PartialEq>(version: u64, v: &Value, f: impl Fn(Cur) -> Result<Edit<R>, Error>) -> Result<(), TestCaseError> {
    let Ok(first) = f(Cur::new(version, v)) else { return Ok(()) };
    let (after, r1) = match first {
        Edit::Write(w, r) => (w, r),
        Edit::Keep(r) => (v.clone(), r),
    };
    match f(Cur::new(version + 1, &after)) {
        Ok(Edit::Keep(r2)) => {
            prop_assert_eq!(&r2, &r1, "the second application returned another value");
            Ok(())
        }
        Ok(Edit::Write(w, r2)) => {
            prop_assert_eq!(&w, &after, "the second application changed the document");
            prop_assert_eq!(&r2, &r1, "the second application returned another value");
            Ok(())
        }
        Err(e) => Err(TestCaseError::fail(format!("the second application failed: {e:?}"))),
    }
}

fn region_change() -> impl Strategy<Value = RegionChange> {
    let num = prop_oneof![finite(), any::<f64>()];
    prop_oneof![
        "[a-z ]{0,8}".prop_map(RegionChange::Name),
        prop_oneof![Just("#a1b2c3".to_string()), "\\PC{0,8}"].prop_map(RegionChange::Color),
        (num.clone(), num.clone(), num.clone(), num.clone()).prop_map(|(x, y, w, h)| RegionChange::Rect { x, y, w, h }),
        (num.clone(), num.clone(), num.clone(), num).prop_map(|(x, y, w, h)| RegionChange::Frame { x, y, w, h }),
        ("[a-z]{1,4}", proptest::option::of("[a-z]{0,4}")).prop_map(|(k, v)| RegionChange::Meta(k, v)),
    ]
}

fn card_change() -> impl Strategy<Value = CardChange> {
    let line = select(&["a", "b", "c", "zzz"]).prop_map(String::from);
    prop_oneof![
        "\\PC{0,10}".prop_map(CardChange::Text),
        "[a-z]{0,6}".prop_map(CardChange::Color),
        (finite(), finite()).prop_map(|(w, h)| CardChange::Size { w, h }),
        any::<bool>().prop_map(CardChange::Min),
        any::<bool>().prop_map(CardChange::Archived),
        (finite(), finite()).prop_map(|(dx, dy)| CardChange::PinOffset { dx, dy }),
        proptest::option::of(prop_oneof![finite(), any::<f64>()]).prop_map(CardChange::Font),
        (line.clone(), 0usize..3, any::<bool>()).prop_map(|(text, k, done)| CardChange::Tick { text, k, done }),
        (line, "[a-z]{1,6}").prop_map(|(text, token)| CardChange::AddItem { text, token }),
    ]
}

/// Widget pin edits: a few, or enough to pass `MAX_ITEMS`.
fn item_edits() -> impl Strategy<Value = Vec<LayoutChange>> {
    let one = prop_oneof![
        1 => Just(LayoutChange::ItemsCleared),
        6 => ("[a-z]{0,3}(/[a-z]{1,3}){0,2}", proptest::option::of((prop_oneof![finite(), any::<f64>()], prop_oneof![finite(), any::<f64>()]))).prop_map(|(path, at)| LayoutChange::ItemAt { path, at }),
    ];
    prop_oneof![4 => proptest::collection::vec(one, 0..6), 1 => proptest::collection::vec(("[a-z]{1,3}/[a-z]{1,3}", finite(), finite()).prop_map(|(path, x, y)| LayoutChange::ItemAt { path, at: Some((x, y)) }), 190..230)]
}

fn entries() -> impl Strategy<Value = Vec<(String, Map<String, Value>)>> {
    proptest::collection::vec((node_key(), good_entry()), 0..4)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(250))]

    /// Every operation applied to its own result changes nothing (the
    /// engine may apply one again after a write whose answer was lost).
    #[test]
    fn region_operations_are_safe_to_repeat(
        v in any_doc(), version in 0u64..5, home in any::<bool>(), key in node_key(), entry in good_entry(), stamp in 0u64..1000,
        set in record(&["x", "y", "cols", "label", "min"]), all in entries(), change in region_change(), op in "[a-z]{1,4}", ids in proptest::collection::vec("[a-z0-9]{8}", 0..3), edits in item_edits(),
    ) {
        let set = set.as_object().cloned().unwrap_or_default();
        again(version, &v, |c| ops::node_put(c, home, &key, &entry, stamp))?;
        again(version, &v, |c| Ok(ops::node_drop(c, &key, stamp)))?;
        again(version, &v, |c| Ok(ops::node_layout(c, &key, &set)))?;
        again(version, &v, |c| ops::node_put_if_absent(c, home, &key, &entry))?;
        again(version, &v, |c| Ok(ops::node_remove(c, &key)))?;
        again(version, &v, |c| Ok(ops::home_put_many(c, &all)))?;
        again(version, &v, |c| ops::region_set(c, home, &change))?;
        again(version, &v, |c| Ok(ops::node_items(c, &key, &edits, stamp)))?;
        again(version, &v, |c| Ok(ops::region_null(c)))?;
        again(version, &v, |c| Ok(ops::region_create(c, &set, &op)))?;
        again(version, &v, |c| Ok(ops::index_add(c, &op, 5, &ids)))?;
        again(version, &v, |c| Ok(ops::index_remove(c, &op, &ids)))?;
    }

    #[test]
    fn card_mail_and_restore_operations_are_safe_to_repeat(
        v in any_doc(), version in 0u64..5, n in 0u64..6, change in card_change(), token in "[a-z]{1,5}", fields in record(&["text", "color"]), now in 0u64..1000,
        pid in 0u64..4, ns in proptest::collection::vec(0u64..6, 0..4), key in "[a-z]{1,4}",
    ) {
        let fields = fields.as_object().cloned().unwrap_or_default();
        again(version, &v, |c| Ok(ops::card_add(c, &token, &fields, now)))?;
        again(version, &v, |c| ops::card_set(c, n, &change, now))?;
        again(version, &v, |c| Ok(ops::card_remove(c, n)))?;
        let msg = json!({"id": token, "body": "hi"}).as_object().cloned().unwrap();
        again(version, &v, |c| ops::mail_add(c, &msg, "t1"))?;
        again(version, &v, |c| Ok(ops::mail_mark_read(c, &ns)))?;
        again(version, &v, |c| Ok(ops::mailbox_clear(c)))?;
        again(version, &v, |c| Ok(ops::restore_claim(c, "t1", pid, &token, now)))?;
        again(version, &v, |c| Ok(ops::restore_unclaim(c, "t1")))?;
        again(version, &v, |c| Ok(ops::view_set(c, &key, &json!(pid))))?;
    }

    /// A tick is a set, so it repeats.
    #[test]
    fn ticking_an_item_is_safe_to_repeat(text in "(([ x-]\\[[ x]\\] )?[ab]\n?){0,5}", want in select(vec!["a", "b"]), k in 0usize..3, done in any::<bool>()) {
        let card = json!({"bg": "cards", "v": 1, "cards": {"1": {"text": text}}});
        again(1, &card, |c| ops::card_set(c, 1, &CardChange::Tick { text: want.into(), k, done }, 0))?;
    }

    /// Scan bug 19: an edit or a removal names a line by its words, so the
    /// second application either fails (`ItemGone`, the line is already
    /// gone) or hits another line with the same words. Minimal input: text
    /// `"b"`, remove item `"b"`, k 0.
    #[test]
    #[ignore = "scan bug 19: EditItem is not safe to apply twice (no token, unlike AddItem)"]
    fn editing_an_item_is_safe_to_repeat(text in "(([ x-]\\[[ x]\\] )?[ab]\n?){0,5}", want in select(vec!["a", "b"]), k in 0usize..3, new in proptest::option::of("[ab]{1,2}")) {
        let card = json!({"bg": "cards", "v": 1, "cards": {"1": {"text": text}}});
        again(1, &card, |c| ops::card_set(c, 1, &CardChange::EditItem { text: want.into(), k, new: new.clone() }, 0))?;
    }

    /// An operation on one node touches that node's entry and nothing else:
    /// the other entries, and fields it has never heard of, come back as
    /// they were.
    #[test]
    fn node_operations_touch_only_their_node(base in nodes(), key in node_key(), entry in good_entry(), stamp in 1u64..1000, extra in any_json()) {
        let mut doc = json!({"bg": "region", "v": 1, "nodes": base, "zz_unknown": extra});
        doc["name"] = "keep".into();
        let before = doc.clone();
        let set = json!({"x": 3.5, "label": null}).as_object().cloned().unwrap();
        let writes: Vec<Option<Value>> = vec![
            ops::node_put(Cur::new(1, &before), false, &key, &entry, stamp).ok().map(|e| match e { Edit::Write(w, _) => w, Edit::Keep(_) => before.clone() }),
            ops::node_put_if_absent(Cur::new(1, &before), false, &key, &entry).ok().map(|e| match e { Edit::Write(w, _) => w, Edit::Keep(_) => before.clone() }),
            Some(match ops::node_layout(Cur::new(1, &before), &key, &set) { Edit::Write(w, _) => w, Edit::Keep(_) => before.clone() }),
            Some(match ops::node_remove(Cur::new(1, &before), &key) { Edit::Write(w, _) => w, Edit::Keep(_) => before.clone() }),
            Some(match ops::node_drop(Cur::new(1, &before), &key, stamp) { Edit::Write(w, _) => w, Edit::Keep(_) => before.clone() }),
        ];
        for after in writes.into_iter().flatten() {
            prop_assert_eq!(&after["zz_unknown"], &before["zz_unknown"]);
            prop_assert_eq!(&after["name"], &before["name"]);
            for (k, e) in before["nodes"].as_object().unwrap() {
                if *k != key {
                    prop_assert_eq!(&after["nodes"][k], e, "entry {} changed", k);
                }
            }
            for k in after["nodes"].as_object().unwrap().keys() {
                prop_assert!(*k == key || before["nodes"].get(k).is_some(), "entry {k} appeared");
            }
        }
    }

    /// A region's edits never make a number that would not read back:
    /// whatever `RegionChange::Rect` or `Frame` gets, the document parses
    /// and its rect is within the clamps.
    #[test]
    fn region_rect_stays_readable(v in any_doc(), change in region_change()) {
        if let Ok(Edit::Write(w, _)) = ops::region_set(Cur::new(3, &v), false, &change) {
            let r = RegionData::parse(&w);
            if let Some(rect) = r.rect {
                prop_assert!(rect.x.abs() <= doc::MAX_POS && rect.y.abs() <= doc::MAX_POS);
                prop_assert!((1.0..=doc::MAX_SIZE).contains(&rect.w) && (1.0..=doc::MAX_SIZE).contains(&rect.h));
            }
            prop_assert!(serde_json::to_string(&w).is_ok());
        }
    }
}

// ----- a node is in exactly one region -----

/// Regions on one core, `0` being `home`. Entries are moved as
/// `State::move_node` does: `node.put` into the target at a new stamp, then
/// `node.drop` from the source at the stamp it had. A step may run twice,
/// or the second may be left to `repair` (`rank::repairs`), as when the
/// writer stops between them.
#[derive(Clone, Debug)]
struct Step {
    to: usize,
    gap: u64,
    put_again: bool,
    drop: Drop,
}

#[derive(Clone, Copy, Debug)]
enum Drop {
    Now,
    Twice,
    /// Left for the repair pass.
    Later,
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(
        (0usize..4, 1u64..20, any::<bool>(), prop_oneof![Just(Drop::Now), Just(Drop::Twice), Just(Drop::Later)]).prop_map(|(to, gap, put_again, drop)| Step {
            to,
            gap,
            put_again,
            drop,
        }),
        1..12,
    )
}

const NODE: &str = "t/local/t1";
const L: &str = "local";

fn name(i: usize) -> String {
    if i == 0 { "bg-r-home".into() } else { format!("bg-r-region{i:02}") }
}

fn holders(docs: &[Value]) -> Vec<usize> {
    (0..docs.len()).filter(|&i| docs[i].pointer(&format!("/nodes/{}", NODE.replace('/', "~1"))).is_some()).collect()
}

fn apply(docs: &mut [Value], i: usize, e: Edit<()>) {
    if let Edit::Write(v, ()) = e {
        docs[i] = v;
    }
}

fn repair(docs: &mut [Value]) {
    let names: Vec<String> = (0..docs.len()).map(name).collect();
    let mut cands = Vec::new();
    let mut at = Vec::new();
    for i in holders(docs) {
        let Some(e) = docs[i]["nodes"].get(NODE).and_then(Entry::parse) else { continue };
        cands.push(Cand { core: L, doc: &names[i], home: i == 0, placed: e.placed });
        at.push(i);
    }
    let drops: Vec<(usize, u64)> = rank::repairs(L, L, &cands, |_| true).into_iter().map(|c| (at[c], cands[c].placed)).collect();
    for (i, placed) in drops {
        let e = ops::node_drop(Cur::new(9, &docs[i]), NODE, placed);
        apply(docs, i, e);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Whatever the order, repeats and gaps: the node is never in no
    /// region, the entry shown is in a region that holds it, and once each
    /// move has run its steps (or repair has) it is in exactly one, the
    /// last target.
    #[test]
    fn a_node_is_always_somewhere_and_ends_in_one_region(steps in steps(), start in 0usize..4) {
        let mut docs: Vec<Value> = (0..4).map(|i| if i == 0 { Value::Object(ops::new_home()) } else { json!({"bg": "region", "v": 1, "nodes": {}}) }).collect();
        let mut stamp = 1;
        let e = ops::node_put(Cur::new(1, &docs[start]), start == 0, NODE, &Map::new(), stamp).unwrap();
        apply(&mut docs, start, e);
        let mut at = start;
        for s in steps {
            let (src, s_stamp) = (at, stamp);
            if s.to == src {
                continue;
            }
            stamp += s.gap;
            let put = |docs: &mut [Value]| {
                let e = ops::node_put(Cur::new(1, &docs[s.to]), s.to == 0, NODE, &Map::new(), stamp).unwrap();
                apply(docs, s.to, e);
            };
            put(&mut docs);
            prop_assert!(holders(&docs).contains(&s.to) && holders(&docs).contains(&src));
            if s.put_again {
                put(&mut docs);
            }
            let drop = |docs: &mut [Value]| {
                let e = ops::node_drop(Cur::new(1, &docs[src]), NODE, s_stamp);
                apply(docs, src, e);
            };
            match s.drop {
                Drop::Now => drop(&mut docs),
                Drop::Twice => {
                    drop(&mut docs);
                    drop(&mut docs);
                }
                Drop::Later => repair(&mut docs),
            }
            at = s.to;
            prop_assert_eq!(holders(&docs), vec![at], "after a move to {} at {}", s.to, stamp);
        }
    }

    /// Deleting a region (`home_put_many`, then `null`) leaves each node
    /// it showed in `home`, and home's own entries for other nodes alone.
    #[test]
    fn a_deleted_regions_nodes_land_in_home(region in nodes(), home in nodes()) {
        let region = json!({"bg": "region", "v": 1, "nodes": region});
        let home = json!({"bg": "region", "v": 1, "nodes": home});
        let moved: Vec<(String, Map<String, Value>)> = region["nodes"].as_object().unwrap().iter().filter_map(|(k, e)| Some((k.clone(), e.as_object()?.clone()))).collect();
        let Edit::Write(after, ()) = ops::home_put_many(Cur::new(2, &home), &moved) else { return Err(TestCaseError::fail("no write")) };
        for (k, _) in &moved {
            prop_assert!(after["nodes"].get(k).is_some(), "{k} is in no region");
        }
        for (k, e) in home["nodes"].as_object().unwrap() {
            if !moved.iter().any(|(m, _)| m == k) {
                prop_assert_eq!(&after["nodes"][k], e);
            }
        }
    }
}

// ----- attention -----

fn addr() -> impl Strategy<Value = Addr> {
    (0usize..5).prop_map(|i| Addr::parse(&format!("t{}", i + 1)).unwrap())
}

const NOW: u64 = 10_000_000;

/// A time label: mostly near `NOW`, now and then 0, the largest number, or far away
/// in either direction, as an old, broken or hostile writer leaves one (the
/// scan's class of unchecked arithmetic on label numbers).
fn stamp() -> impl Strategy<Value = u64> {
    prop_oneof![
        12 => (NOW - 200_000)..(NOW + 1000),
        1 => Just(0u64),
        1 => Just(u64::MAX),
        1 => Just(u64::MAX - 1),
        1 => Just(1u64 << 53),
        1 => (NOW + 1000)..u64::MAX,
        1 => 0..NOW,
    ]
}

fn facts(me: Addr) -> impl Strategy<Value = Facts> {
    let ms = stamp;
    let status = (select(&[HState::Working, HState::Blocked, HState::Done, HState::Idle, HState::Unknown]), proptest::option::of(select(&["error", "permission", "question"])));
    let hook = proptest::option::of((status.clone(), ms(), proptest::option::of(99u64..102)).prop_map(|((state, kind), ms, pid)| Hook {
        status: HStatus { state, kind: kind.map(String::from), message: None },
        ms,
        pid,
    }));
    let program = proptest::option::of((status, ms()).prop_map(|((state, kind), ms)| (HStatus { state, kind: kind.map(String::from), message: None }, ms)));
    let decl = proptest::option::of(
        (select(&["user", "wait", "other"]), ms(), proptest::option::of(ms()), proptest::option::of(99u64..102), 0u64..3).prop_map(|(want, ms, until_ms, pid, turn)| Decl {
            want: want.into(),
            msg: "why".into(),
            ms,
            until_ms,
            pid,
            turn,
        }),
    );
    (
        (any::<bool>(), proptest::option::of(99u64..102), hook, program, decl),
        (
            proptest::option::of(ms()),
            proptest::option::of(ms()),
            0u64..3,
            any::<bool>(),
            proptest::option::of(addr()),
            ms(),
            proptest::option::of(ms()),
            any::<bool>(),
            proptest::option::of(ms()),
        ),
    )
        .prop_map(move |((live, pid, hook, program, decl), (turn_began, seen, hc_turn, reported, parent, created_ms, finished_ms, bare_shell, working))| Facts {
            addr: Some(me.clone()),
            live,
            pid,
            program,
            program_working_since: working,
            hook,
            turn_began,
            seen,
            decl,
            hc_turn,
            reported,
            parent: parent.filter(|p| *p != me),
            created_ms,
            finished_ms,
            bare_shell,
        })
}

/// Up to five terminals whose parents may form a loop or point outside.
fn world() -> impl Strategy<Value = World> {
    let terms = proptest::collection::vec(any::<()>(), 1..6).prop_flat_map(|v| {
        let all: Vec<_> = (0..v.len()).map(|i| facts(Addr::parse(&format!("t{}", i + 1)).unwrap()).boxed()).collect();
        all
    });
    (
        terms,
        proptest::collection::btree_set(select(vec![Machine::Local, Machine::named("box")]), 0..2),
        prop_oneof![8 => 0u64..120_000, 1 => Just(u64::MAX), 1 => Just(0u64)],
        proptest::collection::vec((addr(), stamp(), stamp()), 0..3),
    )
        .prop_map(|(terms, down, grace_ms, saw)| {
            let mut w = World { grace_ms, down, ..World::default() };
            for f in terms {
                w.insert(f);
            }
            for (a, e, seen) in saw {
                w.saw_end.insert(a, (e, seen));
            }
            w
        })
}

fn holds_together(a: &Attention, now: u64) -> Result<(), TestCaseError> {
    // Only a blocked or done terminal is counted.
    prop_assert!(!a.needs_user || matches!(a.state, Shown::Blocked | Shown::Done), "{a:?}");
    // A `done` that a parent holds is not counted.
    prop_assert!(a.reports_to.is_none() || (!a.needs_user && matches!(a.state, Shown::Blocked | Shown::Done)), "{a:?}");
    // A waiting terminal says what it waits on; another doesn't.
    prop_assert_eq!(a.state == Shown::Waiting, a.waiting_on.is_some(), "{:?}", a);
    // Asked to look again later, never earlier.
    prop_assert!(a.recheck_ms.is_none_or(|r| r > now), "{a:?}");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    /// Any world, loops in the parent links included: an answer for every
    /// terminal (and one for an address that isn't there), consistent in
    /// itself; a terminal that isn't live shows nothing and asks for nothing.
    #[test]
    fn attention_is_total_and_consistent(w in world(), at in addr(), now in prop_oneof![8 => (NOW - 100_000)..(NOW + 100_000), 1 => Just(0u64), 1 => Just(u64::MAX), 1 => any::<u64>()]) {
        for t in w.terms.keys() {
            let a = attention(&w, t, now);
            holds_together(&a, now)?;
            if !w.terms[t].live {
                prop_assert_eq!(a.state, Shown::Unknown);
                prop_assert!(!a.needs_user);
            }
            prop_assert_eq!(&attention(&w, t, now), &a, "the same world gives the same answer");
        }
        let a = attention(&w, &at, now);
        if !w.terms.contains_key(&at) {
            prop_assert_eq!(a, Attention::default());
        }
    }

    /// "I need the user", declared by the terminal's own program and not
    /// yet overtaken by a new turn, is always counted.
    #[test]
    fn a_declared_need_is_counted(f in facts(Addr::parse("t1").unwrap()), ms in 1000u64..NOW) {
        let f = Facts {
            live: true,
            pid: Some(100),
            turn_began: None,
            reported: false,
            decl: Some(Decl { want: "user".into(), msg: "help".into(), ms, until_ms: None, pid: Some(100), turn: 0 }),
            ..f
        };
        let mut w = World { grace_ms: 60_000, ..World::default() };
        w.insert(f);
        let a = attention(&w, &Addr::parse("t1").unwrap(), NOW);
        prop_assert_eq!((a.state, a.needs_user, a.message.as_deref()), (Shown::Blocked, true, Some("help")));
    }

    /// A terminal that is working is never counted, whatever its children
    /// and parent say.
    #[test]
    fn working_is_never_counted(w in world(), now in (NOW - 100_000)..(NOW + 100_000)) {
        for (t, f) in &w.terms {
            let a = attention(&w, t, now);
            if a.state == Shown::Working {
                prop_assert!(!a.needs_user && f.live);
            }
        }
    }
}
