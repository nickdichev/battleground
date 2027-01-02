//! The state tests' view of the shared kit (`battleground-testkit`): its
//! isolated cores and pairs, plus the typed clients (`hcclient`) and the
//! helpers that know `battleground-state`.

#![allow(dead_code, unused_imports, reason = "each test binary uses a different part of this module")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_hcclient::{Addr, Client, Machine, Options as HcOptions, Reach, Spec};
use battleground_state::{Change, Events};
use battleground_transport::{Target, Transports};
use futures_lite::future::block_on;
use serde_json::Value;

pub use battleground_testkit::{Core, Pair, Root, budget, budget_below, need_hc, pair, tool_str, until, within};

pub const T: Duration = Duration::from_secs(20);

/// What a state test asks of a core that needs `hcclient`.
pub trait CoreExt {
    fn options(&self) -> HcOptions;
    fn client(&self) -> Arc<Client>;
    /// A client whose local connection is a script that records its pid,
    /// so a test can drop that connection ([`Core::drop_local`]); hcclient
    /// reconnects and its subscriptions resync.
    fn logged_client(&self, root: &Root, probe: bool) -> Arc<Client>;
}

fn options_with(core: &Core, service: &str) -> HcOptions {
    let t = Transports { env: core.env(), forward_stderr: false, grace: Duration::from_millis(300), ..Transports::new() };
    HcOptions::new(t, Target::new("local", service))
}

impl CoreExt for Core {
    fn options(&self) -> HcOptions {
        options_with(self, &format!("{} connect", self.hc.display()))
    }

    fn client(&self) -> Arc<Client> {
        Arc::new(within(T, Client::connect(self.options())).expect("connect"))
    }

    fn logged_client(&self, root: &Root, probe: bool) -> Arc<Client> {
        let script = self.logged_connect(root);
        let mut o = options_with(self, &script.display().to_string());
        if !probe {
            o.probe_timeout = None;
        }
        Arc::new(within(T, Client::connect(o)).expect("connect"))
    }
}

pub trait PairExt {
    fn add_b(&self, client: &Client);
}

impl PairExt for battleground_testkit::Pair {
    fn add_b(&self, client: &Client) {
        within(Duration::from_secs(30), client.ensure_machine("b", &Reach::Via(self.via.display().to_string()), None)).unwrap();
        until(T, "b connected", || client.machine("b").is_some_and(|m| m.usable()));
    }
}

/// The next change matching `want`, skipping others.
pub fn expect(ev: &Events, d: Duration, what: &str, mut want: impl FnMut(&Change) -> bool) -> Change {
    let end = Instant::now() + budget(d);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no change: {what}");
        let c = block_on(futures_lite::future::or(async { ev.recv().await }, async {
            async_io::Timer::after(left).await;
            None
        }));
        match c {
            Some(c) if want(&c) => return c,
            Some(_) => {}
            None => panic!("no change: {what}"),
        }
    }
}

/// A Battleground terminal (label `bg=1`) running `cat`.
pub fn cat(client: &Client, m: Machine, name: &str) -> Addr {
    let mut spec = Spec { machine: m, argv: vec!["sh".into(), "-c".into(), "exec cat".into()], size: Some((80, 24)), ..Spec::default() };
    spec.labels.insert("bg".into(), "1".into());
    spec.labels.insert("bg.name".into(), name.into());
    within(T, client.create(&spec)).unwrap().addr
}

/// A document as it is on the core now.
pub fn raw(client: &Client, m: &Machine, name: &str) -> (u64, Value) {
    let d = within(T, client.doc_get(m, name)).unwrap();
    (d.version, d.value)
}

pub fn put_raw(client: &Client, m: &Machine, name: &str, v: Value) -> u64 {
    let (version, _) = raw(client, m, name);
    within(T, client.doc_set(m, name, &v, version)).unwrap()
}

/// This core's `bg-sync`, parsed (empty when there is none).
pub fn sync_model(client: &Arc<Client>) -> battleground_state::syncmodel::Model {
    let s = within(T, battleground_state::State::bare(client.clone(), battleground_state::Options::default())).unwrap();
    within(T, s.sync_doc(&Machine::Local)).map(|d| battleground_state::syncmodel::read(&d)).unwrap_or_default()
}

/// Whether `n` is placed in `r` in this core's `bg-sync` (`home`: in the Inbox).
pub fn placed_in(client: &Arc<Client>, r: &battleground_state::RegionKey, n: &battleground_state::NodeRef) -> bool {
    let want = (!r.is_home()).then(|| r.id.clone());
    sync_model(client).place.get(&n.key()).cloned().flatten().is_some_and(|p| p.r == want)
}
