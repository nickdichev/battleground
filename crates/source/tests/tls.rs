//! `wss://`: the client against the fake Fleet Channel over TLS, with a CA
//! made here (never the system's roots, never another host).

use std::sync::Arc;
use std::time::Duration;

use battleground_source::fake::{FakeFleet, FakeState, demo_model};
use battleground_source::{Client, Endpoint, Error, HistoryState, Source, Status, Tls};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const T: Duration = Duration::from_secs(5);

/// A CA and a server certificate it signed for `names`.
struct Pki {
    ca: CertificateDer<'static>,
    server: Arc<rustls::ServerConfig>,
}

fn pki(ca_name: &str, names: &[&str]) -> Pki {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.distinguished_name.push(DnType::CommonName, ca_name);
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap().signed_by(&key, &ca).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let server = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone(), ca.der().clone()], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())))
        .unwrap();
    Pki { ca: ca.der().clone(), server: Arc::new(server) }
}

fn trusting(ca: &CertificateDer<'static>) -> Tls {
    let mut roots = RootCertStore::empty();
    roots.add(ca.clone()).unwrap();
    Tls::with_roots(roots)
}

fn fake_tls(p: &Pki) -> FakeFleet {
    FakeFleet::serve_tls("127.0.0.1:0", FakeState::new(demo_model()).with_token("s3cret"), p.server.clone()).unwrap()
}

fn wait_history(c: &Client) {
    let end = std::time::Instant::now() + T;
    while !matches!(c.model().history_state, HistoryState::Loaded { .. }) && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(c.model().history_state, HistoryState::Loaded { .. }), "{:?}", c.model().history_state);
}

#[test]
fn wss_joins_and_gets_the_snapshot_and_history() {
    let p = pki("test CA", &["127.0.0.1", "localhost"]);
    let f = fake_tls(&p);
    assert!(f.url().starts_with("wss://127.0.0.1:"), "{}", f.url());
    let c = Client::start_with_tls("portal", Endpoint::Url { url: f.url(), token: Some("s3cret".into()), bearer: false }, Some(trusting(&p.ca)));
    c.wait_connected(T).unwrap();
    let m = c.model();
    assert_eq!(m.source.name, "portal");
    assert_eq!(m.agents.len(), 3);
    assert_eq!(m.runs.len(), 4);
    assert_eq!(c.status(), Status::Connected);
    // A request and its reply over the same TLS stream (the history reply
    // is the large one).
    wait_history(&c);
    let text = c.read("agent/o11y-triage").wait(T).unwrap();
    assert!(text.contains("o11y-triage"), "{text}");
}

#[test]
fn wss_carries_a_large_frame() {
    // A history week of the full fleet: a reply well over 70 KB, in many
    // TLS records, read through 100 ms poll timeouts.
    let p = pki("test CA", &["127.0.0.1"]);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let model = battleground_source::fake::fleet_model(now, 7);
    let f = FakeFleet::serve_tls("127.0.0.1:0", FakeState::new(model), p.server.clone()).unwrap();
    let c = Client::start_with_tls("portal", Endpoint::Url { url: f.url(), token: None, bearer: false }, Some(trusting(&p.ca)));
    c.wait_connected(T).unwrap();
    wait_history(&c);
    let m = c.model();
    let size = serde_json::to_string(&battleground_source::fake::history_reply(&f.state.0.lock().unwrap().model, &serde_json::json!({"since": 0}))).unwrap().len();
    assert!(size > 70_000, "history reply only {size} bytes");
    assert!(m.history.len() > 100, "{}", m.history.len());
}

fn refused(c: &Client) -> String {
    match c.wait_connected(Duration::from_secs(2)) {
        Err(Error::Down(reason)) => reason,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_untrusted_certificate_is_refused() {
    let p = pki("test CA", &["127.0.0.1"]);
    let other = pki("another CA", &["127.0.0.1"]);
    let f = fake_tls(&p);
    // Trusting another CA: the server's chain doesn't reach it.
    let c = Client::start_with_tls("portal", Endpoint::Url { url: f.url(), token: Some("s3cret".into()), bearer: false }, Some(trusting(&other.ca)));
    let reason = refused(&c);
    assert!(reason.starts_with("tls 127.0.0.1: invalid peer certificate: UnknownIssuer"), "{reason}");
    assert_eq!(f.state.joins(), 0);
}

#[test]
fn a_certificate_for_another_name_is_refused() {
    // Trusted CA, but the certificate names another host than the URL's.
    let p = pki("test CA", &["console.example.test"]);
    let f = fake_tls(&p);
    let c = Client::start_with_tls("portal", Endpoint::Url { url: f.url(), token: Some("s3cret".into()), bearer: false }, Some(trusting(&p.ca)));
    let reason = refused(&c);
    assert!(reason.contains("tls 127.0.0.1: invalid peer certificate: certificate not valid for name"), "{reason}");
    assert_eq!(f.state.joins(), 0);
}

#[test]
fn wss_to_a_plain_server_is_refused() {
    // wss:// never falls back to plain.
    let plain = FakeFleet::serve("127.0.0.1:0", FakeState::new(demo_model())).unwrap();
    let wss_url = plain.url().replacen("ws://", "wss://", 1);
    let p = pki("test CA", &["127.0.0.1"]);
    let c = Client::start_with_tls("portal", Endpoint::Url { url: wss_url, token: None, bearer: false }, Some(trusting(&p.ca)));
    let reason = refused(&c);
    assert!(reason.starts_with("tls 127.0.0.1"), "{reason}");
    assert_eq!(plain.state.joins(), 0);
}
