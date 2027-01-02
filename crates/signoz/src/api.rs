//! The one call to SigNoz: its alert rules that are on.
//!
//! Blocking `ureq` with a 20 s timeout; TLS with rustls, certificates checked
//! by the platform's verifier. The key goes in the `SIGNOZ-API-KEY` header
//! and is never printed: a refusal names the variable it came from.

use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig};

use crate::rules::{Rule, parse_page};

/// SigNoz's largest page.
pub const PAGE: u64 = 200;
/// At most this many pages a poll (1000 rules on at once).
pub const MAX_PAGES: u64 = 5;
const TIMEOUT: Duration = Duration::from_secs(20);
/// A reply larger than this is not a rule list.
const MAX_BODY: u64 = 16 * 1024 * 1024;

/// Why a poll failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// SigNoz refused the key (401, 403), or there is none: polling again
    /// won't help until someone changes it.
    Refused(String),
    /// Anything else: unreachable, an error status, an unexpected reply.
    Other(String),
}

impl Failure {
    pub fn text(&self) -> &str {
        match self {
            Failure::Refused(s) | Failure::Other(s) => s,
        }
    }
}

pub struct Api {
    base: String,
    key: String,
    key_env: String,
    agent: ureq::Agent,
}

/// At most `n` characters of `s`, without control characters (SigNoz's
/// text, quoted in a reason).
fn excerpt(s: &str, n: usize) -> String {
    let t: String = s.trim().chars().filter(|c| !c.is_control()).take(n).collect();
    if s.trim().chars().count() > n { format!("{t}…") } else { t }
}

impl Api {
    /// `base` is SigNoz's address (`https://<tenant>.us2.signoz.cloud`);
    /// `key_env` is only for the wording of a refusal.
    pub fn new(base: &str, key: &str, key_env: &str) -> Api {
        let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build();
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(TIMEOUT)).http_status_as_error(false).tls_config(tls).build().into();
        Api { base: base.trim_end_matches('/').to_string(), key: key.to_string(), key_env: key_env.to_string(), agent }
    }

    /// Every rule that is firing, pending or recovering.
    pub fn rules(&self) -> Result<Vec<Rule>, Failure> {
        let mut out = Vec::new();
        for page in 0..MAX_PAGES {
            let url = format!("{}/api/v3/rules?states=firing&states=pending&states=recovering&limit={PAGE}&offset={}", self.base, page * PAGE);
            let p = parse_page(&self.get(&url)?).map_err(|e| Failure::Other(format!("SigNoz's rule list had an unexpected shape: {e}")))?;
            let n = p.rules.len() as u64 + p.skipped as u64;
            out.extend(p.rules);
            if n < PAGE || p.total.is_some_and(|t| (page + 1) * PAGE >= t) {
                break;
            }
        }
        Ok(out)
    }

    fn get(&self, url: &str) -> Result<serde_json::Value, Failure> {
        let mut resp = self
            .agent
            .get(url)
            .header("SIGNOZ-API-KEY", &self.key)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| Failure::Other(format!("SigNoz is unreachable: {e}")))?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().with_config().limit(MAX_BODY).read_to_string().map_err(|e| Failure::Other(format!("reading SigNoz's reply: {e}")))?;
        match status {
            200..=299 => serde_json::from_str(&body).map_err(|e| Failure::Other(format!("SigNoz's reply isn't JSON: {e}"))),
            401 | 403 => Err(Failure::Refused(format!("SigNoz refused the key (HTTP {status}): check ${}", self.key_env))),
            404 => Err(Failure::Other(format!("SigNoz has no /api/v3/rules (HTTP 404): is --url SigNoz's address, and is it v0.150 or newer? {}", quote(&body)))),
            _ => Err(Failure::Other(format!("SigNoz answered HTTP {status}: {}", quote(&body)))),
        }
    }
}

/// SigNoz's error body, in a reason: its JSON cut short; anything else (a
/// proxy's HTML page) only by its size.
fn quote(body: &str) -> String {
    let t = body.trim_start();
    if t.starts_with('{') || t.starts_with('[') { excerpt(body, 200) } else { format!("({} bytes, not JSON)", body.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_is_cut_by_character_and_loses_control_characters() {
        assert_eq!(excerpt("  é\u{1b}[31mab\ncd  ", 4), "é[31…");
        assert_eq!(excerpt("short", 10), "short");
    }

    #[test]
    fn only_a_json_body_is_quoted() {
        assert_eq!(quote(r#" {"error":"busy"}"#), r#"{"error":"busy"}"#);
        assert_eq!(quote("<!doctype html><title>x</title>"), "(31 bytes, not JSON)");
    }
}
