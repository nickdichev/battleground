//! `bg-signoz --url https://<tenant>.us2.signoz.cloud [--key-env SIGNOZ_API_KEY] [--every 30]`
//!
//! Battleground starts this with `command=` (topic `signoz`); see the
//! crate's docs. It reads frames on stdin until stdin closes, and polls
//! SigNoz every `--every` seconds on a thread of its own.

use std::io::BufRead;
use std::sync::Arc;
use std::time::Duration;

use battleground_signoz::adapter::Adapter;
use battleground_signoz::api::{Api, Failure};
use battleground_signoz::now;

const USAGE: &str = "usage: bg-signoz --url https://<tenant>.us2.signoz.cloud [--key-env SIGNOZ_API_KEY] [--every SECONDS]";

struct Args {
    url: String,
    key_env: String,
    every: Duration,
}

fn args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let (mut url, mut key_env, mut every) = (None, "SIGNOZ_API_KEY".to_string(), 30u64);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--url" => url = Some(it.next().ok_or("--url needs SigNoz's address")?),
            "--key-env" => key_env = it.next().ok_or("--key-env needs a variable name")?,
            "--every" => every = it.next().and_then(|s| s.parse().ok()).filter(|n| *n >= 1).ok_or("--every needs a number of seconds, 1 or more")?,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let url = url.ok_or("--url is required")?;
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!("--url should start with https:// (got {url:?})"));
    }
    Ok(Args { url, key_env, every: Duration::from_secs(every) })
}

fn main() {
    let a = match args() {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("bg-signoz: {e}");
            }
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    let adapter = Arc::new(Adapter::new(std::io::stdout(), &a.url));
    match std::env::var(&a.key_env).ok().filter(|k| !k.trim().is_empty()) {
        // No key: every join is refused with why, and nothing is polled.
        None => adapter.polled(Err(Failure::Refused(format!("${} is not set or is empty (a SigNoz API key with a viewer role)", a.key_env))), now()),
        Some(key) => {
            let api = Api::new(&a.url, key.trim(), &a.key_env);
            let poller = adapter.clone();
            let spawned = std::thread::Builder::new().name("bg-signoz-poll".into()).spawn(move || {
                loop {
                    let r = api.rules();
                    poller.polled(r, now());
                    std::thread::sleep(a.every);
                }
            });
            if let Err(e) = spawned {
                adapter.polled(Err(Failure::Other(format!("can't start the poller: {e}"))), now());
            }
        }
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        adapter.handle(&line);
    }
}
