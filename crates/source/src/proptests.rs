//! Property tests (plan 5.3): source frames and node addresses. A source
//! is another program (maybe on another machine), so a line it sends is
//! untrusted: any text must decode to a frame or an error.

use proptest::prelude::*;
use serde_json::{Map, Value};

use crate::addr::{self, NodeAddr, Parsed};
use crate::frame::Frame;

/// JSON with no floats (a float may print differently on its way back).
fn json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![Just(Value::Null), any::<bool>().prop_map(Value::from), any::<i64>().prop_map(Value::from), "\\PC{0,12}".prop_map(Value::from)];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            proptest::collection::vec(("\\PC{0,6}", inner), 0..4).prop_map(|kv| Value::Object(kv.into_iter().collect::<Map<_, _>>())),
        ]
    })
}

fn frame() -> impl Strategy<Value = Frame> {
    (proptest::option::of("\\PC{0,8}"), proptest::option::of("\\PC{0,8}"), "\\PC{0,16}", "\\PC{0,16}", json()).prop_map(|(j, r, topic, event, payload)| Frame {
        join_ref: j,
        r#ref: r,
        topic,
        event,
        payload,
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// A frame written is the frame read, and it is one line (frames are
    /// separated by newlines on stdio).
    #[test]
    fn frames_round_trip(f in frame()) {
        let line = f.encode();
        prop_assert!(!line.contains('\n'));
        prop_assert_eq!(Frame::decode(&line), Ok(f));
    }

    /// Any text: a frame or a reason, never a panic; a frame read
    /// encodes to text that reads as the same frame.
    #[test]
    fn decode_any_text(s in "\\PC{0,80}") {
        if let Ok(f) = Frame::decode(&s) {
            prop_assert_eq!(Frame::decode(&f.encode()), Ok(f));
        }
    }

    /// Text shaped like a frame (five JSON values in an array) gets further
    /// than random text does.
    #[test]
    fn decode_five_element_arrays(items in proptest::collection::vec(json(), 0..7)) {
        let s = Value::Array(items.clone()).to_string();
        let got = Frame::decode(&s);
        if items.len() != 5 {
            prop_assert!(got.is_err());
        }
        if let Ok(f) = got {
            prop_assert_eq!(f.payload, items[4].clone());
        }
    }

    /// A `phx_reply` reads as its status and response, and nothing else
    /// does.
    #[test]
    fn only_phx_reply_is_a_reply(f in frame(), status in "[a-z]{0,6}", response in json()) {
        if f.event != "phx_reply" {
            prop_assert!(f.reply().is_none());
        }
        let r = Frame::reply_to(&f, &status, response.clone());
        let (s, resp) = r.reply().unwrap();
        prop_assert_eq!((s, resp), (status.as_str(), &response));
        prop_assert_eq!((&r.topic, &r.r#ref), (&f.topic, &f.r#ref));
    }

    /// Any argument: no panic; a node it names prints back as the argument.
    #[test]
    fn node_addr_parse_any(s in "\\PC{0,30}|[a-z]{1,6}:[a-z]{0,6}/?[a-z/]{0,6}") {
        let sources = ["portal", "beads"];
        if let Ok(Parsed::Node(n)) = addr::parse(&s, &sources) {
            prop_assert_eq!(n.to_string(), s.clone());
            prop_assert!(sources.contains(&n.source.as_str()));
            prop_assert!(!n.kind().is_empty() && !n.id().is_empty());
        }
    }

    /// A node of a configured source, written out, reads back as itself.
    #[test]
    fn node_addr_round_trips(kind in "[a-z]{1,8}", id in "[a-zA-Z0-9._/-]{1,16}") {
        prop_assume!(!id.starts_with('/') && !id.ends_with('/') && !id.contains("//"));
        let n = NodeAddr::new("portal", format!("{kind}/{id}"));
        prop_assert_eq!(addr::parse(&n.to_string(), &["portal"]), Ok(Parsed::Node(n.clone())));
        prop_assert_eq!((n.kind(), n.id()), (kind.as_str(), id.as_str()));
    }

    /// A reserved prefix is never a source node, whatever follows.
    #[test]
    fn reserved_prefixes_are_not_sources(r in proptest::sample::select(addr::RESERVED), rest in "[a-z0-9/]{0,10}") {
        prop_assert_eq!(addr::parse(&format!("{r}:{rest}"), &["portal"]), Ok(Parsed::NotSource));
    }
}
