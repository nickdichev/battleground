//! Parsers for `bgr`'s argument strings, and small helpers the command groups share.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use battleground_harness::State as HState;
use battleground_state::{self as state, Delivery, Shown};

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(super) fn size_of(s: &str) -> Result<(u16, u16)> {
    s.split_once('x').and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?))).filter(|&(c, r)| c >= 2 && r >= 2).context("--size must be COLSxROWS")
}

pub(super) fn point_of(s: &str) -> Result<(f64, f64)> {
    s.split_once(',')
        .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)))
        .filter(|(x, y): &(f64, f64)| x.is_finite() && y.is_finite())
        .context("--at must be X,Y")
}

pub(super) fn rect_of(s: &str) -> Result<(f64, f64, f64, f64)> {
    let v: Vec<f64> = s
        .split(',')
        .map(|p| p.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()
        .filter(|v: &Vec<f64>| v.len() == 4 && v.iter().all(|x| x.is_finite()))
        .context("--rect must be X,Y,W,H")?;
    Ok((v[0], v[1], v[2], v[3]))
}

pub(super) fn key_value(s: &str) -> Result<(String, String)> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).filter(|(k, _)| !k.is_empty()).with_context(|| format!("{s:?} isn't KEY=VALUE"))
}

/// The most one offered file may hold (the app fetches no more).
const MAX_OFFER_BYTES: u64 = 1 << 30;

/// `bgr offer`'s files, checked here where they are: each a regular file
/// that can be read now, by its real absolute path, with its size.
pub(super) fn offered_files(files: &[PathBuf]) -> Result<Vec<state::labels::OfferedFile>> {
    if files.len() > state::labels::MAX_OFFER_FILES {
        bail!("{} files: at most {} can be offered at once (archive them first)", files.len(), state::labels::MAX_OFFER_FILES);
    }
    let mut out = Vec::new();
    for f in files {
        let shown = f.display();
        let real = std::fs::canonicalize(f).map_err(|e| anyhow!("{shown}: {e}"))?;
        let meta = std::fs::metadata(&real).map_err(|e| anyhow!("{shown}: {e}"))?;
        if !meta.is_file() {
            bail!("{shown} is not a file (archive a folder first)");
        }
        if meta.len() > MAX_OFFER_BYTES {
            bail!("{shown} is {} bytes: at most {MAX_OFFER_BYTES} (1 GB) can be offered", meta.len());
        }
        std::fs::File::open(&real).map_err(|e| anyhow!("{shown}: {e}"))?;
        let Some(path) = real.to_str().filter(|p| !p.chars().any(char::is_control)) else {
            bail!("{shown}: its path isn't plain text, so it can't be offered (rename it)");
        };
        out.push(state::labels::OfferedFile { path: path.into(), bytes: meta.len() });
    }
    Ok(out)
}

/// `90s`, `20m`, `2h`, `1h30m`, or plain seconds.
pub(super) fn duration_of(s: &str) -> Result<Duration> {
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        return Ok(Duration::from_secs(n));
    }
    let mut total = 0u64;
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().with_context(|| format!("not a duration: {s:?} (90s, 20m, 2h)"))?;
        num.clear();
        total += n * match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => bail!("not a duration: {s:?} (90s, 20m, 2h)"),
        };
    }
    if !num.is_empty() {
        bail!("not a duration: {s:?} (90s, 20m, 2h)");
    }
    Ok(Duration::from_secs(total))
}

pub(super) fn hstate_of(s: &str) -> Result<HState> {
    Ok(match s {
        "working" => HState::Working,
        "blocked" => HState::Blocked,
        "done" => HState::Done,
        "idle" => HState::Idle,
        "unknown" => HState::Unknown,
        _ => bail!("unknown state {s:?} (working, blocked, done, idle, unknown)"),
    })
}

pub(super) fn shown_of(s: &str) -> Result<Shown> {
    Ok(match s.trim() {
        "working" => Shown::Working,
        "waiting" => Shown::Waiting,
        "blocked" => Shown::Blocked,
        "done" => Shown::Done,
        "idle" => Shown::Idle,
        "unknown" => Shown::Unknown,
        _ => bail!("unknown state {s:?} (working, waiting, blocked, done, idle, unknown)"),
    })
}

pub(super) fn color_of(s: &str) -> Result<&'static str> {
    Ok(match s {
        "red" | "blocked" => "red",
        "yellow" | "note" => "yellow",
        "green" | "done" => "green",
        "blue" | "todo" => "blue",
        _ => bail!("unknown card color {s:?} (red, yellow, green, blue or todo)"),
    })
}

pub(super) fn delivery_of(s: &str) -> Result<Delivery> {
    Ok(match s {
        "auto" => Delivery::Auto,
        "inbox" => Delivery::Inbox,
        "inject" => Delivery::Inject,
        _ => bail!("unknown delivery {s:?} (auto, inbox, inject)"),
    })
}

pub(super) fn read_body(body: String) -> Result<String> {
    if body == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    } else {
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::out;
    use battleground_hcclient::Addr;
    use battleground_state::clean;

    #[test]
    fn durations() {
        assert_eq!(duration_of("90").unwrap(), Duration::from_secs(90));
        assert_eq!(duration_of("20m").unwrap(), Duration::from_secs(1200));
        assert_eq!(duration_of("1h30m").unwrap(), Duration::from_secs(5400));
        for bad in ["", "m", "20x", "5m3"] {
            assert!(duration_of(bad).is_err() || bad.is_empty(), "{bad}");
        }
        assert!(duration_of("20x").is_err());
        assert!(duration_of("5m3").is_err());
    }

    #[test]
    fn addresses_and_words() {
        assert_eq!(color_of("todo").unwrap(), "blue");
        assert!(color_of("pink").is_err());
        assert_eq!(shown_of("waiting").unwrap(), Shown::Waiting);
        assert!(hstate_of("waiting").is_err(), "a hook can't say waiting");
        assert_eq!(rect_of("1, 2,3,4").unwrap(), (1.0, 2.0, 3.0, 4.0));
        assert!(rect_of("1,2,3").is_err());
        assert!(point_of("1,nan").is_err());
    }

    #[test]
    fn addresses_and_invisible_characters_are_cleaned() {
        let evil = Addr::local("t1\u{1b}]0;x\u{7}\u{202E}\u{2066}\u{200B}");
        assert_eq!(out::addr(&evil), "t1]0;x");
        let a = state::Attention { state: Shown::Done, reports_to: Some(evil.clone()), waiting_on: Some(state::WaitingOn::Children(vec![evil])), ..Default::default() };
        let words = out::attention_words(&a);
        assert!(!words.chars().any(|c| c.is_control() || state::invisible(c)), "{words:?}");
        assert_eq!(clean("li\u{202E}ve\u{FEFF}"), "live");
        assert_eq!(out::clean_text("a\u{2028}b\nc\u{202D}"), "ab\nc");
    }
}
