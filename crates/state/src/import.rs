//! The one-shot importer's mapping from the old app's `canvas.json` and the
//! old daemon's cards to documents. Pure, apart from [`read_daemon_db`],
//! which reads a copy of the database. The sources are never changed.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// One workspace of `canvas.json`, as the old app wrote it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Workspace {
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: u32,
}

/// `canvas.json`: workspaces and two preferences.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default)]
pub struct CanvasJson {
    pub workspaces: Vec<Workspace>,
    pub minimap: bool,
    pub sidebar: bool,
}

impl Default for CanvasJson {
    fn default() -> Self {
        CanvasJson { workspaces: Vec::new(), minimap: true, sidebar: true }
    }
}

pub fn parse_canvas_json(bytes: &[u8]) -> Result<CanvasJson, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("canvas.json: {e}"))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase unpadded base32 (`a-z2-7`).
pub fn base32(bytes: &[u8]) -> String {
    const A: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(A[((buf >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(A[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The region id of workspace `i`: the first 8 characters of base32 of
/// sha256 of `[i,label,x,y,w,h,color]` (positions rounded half away from
/// zero), so importing twice makes the same regions.
pub fn region_id(i: usize, w: &Workspace) -> String {
    let r = |v: f32| v.round() as i64;
    let key = serde_json::to_string(&json!([i, w.label, r(w.x), r(w.y), r(w.w), r(w.h), w.color])).expect("json");
    base32(&Sha256::digest(key.as_bytes()))[..8].to_string()
}

pub fn color_hex(c: u32) -> String {
    format!("#{:06x}", c & 0xff_ffff)
}

/// An imported region's name is cut to this many characters.
pub const MAX_NAME: usize = 256;

/// A coordinate from `canvas.json`, rounded, in `lo..=hi` (a float past f32,
/// such as `1e39`, reads as infinite).
fn coord(v: f32, lo: f64, hi: f64) -> f64 {
    let v = v.round() as f64;
    if v.is_nan() { 0f64.clamp(lo, hi) } else { v.clamp(lo, hi) }
}

/// The region document's own fields for a workspace (`region.create` adds
/// `created.op`).
pub fn region_body(w: &Workspace, now: u64) -> Map<String, Value> {
    use crate::doc::{MAX_POS, MAX_SIZE};
    let rect = json!({
        "x": coord(w.x, -MAX_POS, MAX_POS),
        "y": coord(w.y, -MAX_POS, MAX_POS),
        "w": coord(w.w, 1.0, MAX_SIZE),
        "h": coord(w.h, 1.0, MAX_SIZE),
    });
    let mut m = Map::new();
    m.insert("name".into(), w.label.chars().take(MAX_NAME).collect::<String>().into());
    m.insert("color".into(), color_hex(w.color).into());
    m.insert("rect".into(), rect);
    m.insert("meta".into(), json!({}));
    m.insert("created".into(), json!({"ms": now}));
    m
}

/// One card of the old daemon.
#[derive(Clone, Debug, PartialEq)]
pub struct DaemonCard {
    pub id: u64,
    pub text: String,
    /// The column holds JSON: `"blue"`.
    pub color: String,
    pub archived: bool,
}

/// A daemon card's fields in `bg-cards`. Pins, positions and authors are
/// dropped: daemon sessions don't exist on hc.
pub fn card_fields(c: &DaemonCard) -> Map<String, Value> {
    let color = serde_json::from_str::<String>(&c.color).unwrap_or_else(|_| c.color.trim_matches('"').to_string());
    let color = if ["red", "yellow", "green", "blue"].contains(&color.as_str()) { color } else { "yellow".into() };
    let mut m = Map::new();
    m.insert("text".into(), c.text.clone().into());
    m.insert("color".into(), color.into());
    m.insert("min".into(), false.into());
    m.insert("archived".into(), c.archived.into());
    m
}

pub fn card_token(c: &DaemonCard) -> String {
    format!("import-{}", c.id)
}

/// What the old daemon's database holds that the importer uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DaemonDb {
    pub cards: Vec<DaemonCard>,
    /// Unread messages, left behind.
    pub unread_mail: u64,
}

/// Read `daemon.db` without touching it: the database and its `-wal` are
/// copied into a fresh temporary folder and the copy is read (a WAL
/// database can't be opened read-only without its `-shm`, which sqlite
/// would write). The folder is removed afterwards.
pub fn read_daemon_db(path: &Path) -> Result<DaemonDb, String> {
    let dir = temp_dir()?;
    let result = (|| {
        let copy = dir.join("daemon.db");
        std::fs::copy(path, &copy).map_err(|e| format!("copy {}: {e}", path.display()))?;
        let wal = PathBuf::from(format!("{}-wal", path.display()));
        if wal.exists() {
            std::fs::copy(&wal, dir.join("daemon.db-wal")).map_err(|e| format!("copy {}: {e}", wal.display()))?;
        }
        let db = rusqlite::Connection::open(&copy).map_err(|e| format!("open the copy of {}: {e}", path.display()))?;
        let mut out = DaemonDb::default();
        let has = |t: &str| db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1", [t], |r| r.get::<_, i64>(0)).unwrap_or(0) > 0;
        if has("cards") {
            let mut q = db.prepare("SELECT id, text, color, archived FROM cards ORDER BY id").map_err(|e| e.to_string())?;
            let rows = q
                .query_map([], |r| Ok(DaemonCard { id: r.get::<_, i64>(0)? as u64, text: r.get(1)?, color: r.get(2)?, archived: r.get::<_, i64>(3)? != 0 }))
                .map_err(|e| e.to_string())?;
            for row in rows {
                out.cards.push(row.map_err(|e| e.to_string())?);
            }
        }
        if has("mail") {
            out.unread_mail = db.query_row("SELECT count(*) FROM mail WHERE read = 0", [], |r| r.get::<_, i64>(0)).map_err(|e| e.to_string())? as u64;
        }
        Ok(out)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// A fresh folder only this user can enter (`/tmp` is shared on Linux, and
/// the copy keeps daemon.db's own permission bits).
fn temp_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let base = std::env::temp_dir();
    for _ in 0..16 {
        let p = base.join(format!("bg-import-{}-{}", std::process::id(), crate::keys::new_token()));
        match std::fs::DirBuilder::new().mode(0o700).create(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("temp dir: {e}")),
        }
    }
    Err("temp dir: no free name".into())
}

/// Whether a workspace's failed write is a lasting problem (its document
/// refused, or something not ours holding its id): it goes into the
/// report's problems and the rest go on. Anything else (a dropped
/// connection or line, a timeout, unknown outcome, busy) may yet work, so
/// it fails the import, nothing is recorded, and the next start tries
/// again.
pub(crate) fn lasting(e: &crate::Error) -> bool {
    use crate::Error;
    matches!(e, Error::Unreadable { .. } | Error::ReadOnly { .. } | Error::Invalid(_) | Error::Client(battleground_hcclient::Error::Rpc(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_and_ids() {
        assert_eq!(base32(b""), "");
        assert_eq!(base32(b"f"), "my");
        assert_eq!(base32(b"foobar"), "mzxw6ytboi");
        let w = Workspace { label: "run 42".into(), x: 10.5, y: -10.5, w: 1000.0, h: 640.0, color: 0xa6e3a1 };
        let id = region_id(0, &w);
        assert!(crate::keys::valid_region_id(&id), "{id}");
        assert_eq!(id, region_id(0, &w));
        assert_ne!(id, region_id(1, &w));
        // Rounded: a sub-unit change doesn't make a new region.
        assert_eq!(id, region_id(0, &Workspace { x: 10.6, ..w.clone() }));
        let body = region_body(&w, 5);
        assert_eq!(body["rect"], json!({"x": 11.0, "y": -11.0, "w": 1000.0, "h": 640.0}));
        assert_eq!(body["color"], "#a6e3a1");
        // Past f32, negative, and a long name: clamped and cut.
        let odd: Workspace = serde_json::from_str(&format!(r#"{{"label":"{}","x":1e39,"y":-1e39,"w":-5,"h":1e39,"color":4294967295}}"#, "x".repeat(5000))).unwrap();
        let body = region_body(&odd, 5);
        use crate::doc::{MAX_POS, MAX_SIZE};
        assert_eq!(body["rect"], json!({"x": MAX_POS, "y": -MAX_POS, "w": 1.0, "h": MAX_SIZE}));
        assert_eq!(body["name"].as_str().unwrap().chars().count(), MAX_NAME);
        assert_eq!(body["color"], "#ffffff");
    }

    #[test]
    fn the_temp_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = temp_dir().unwrap();
        let mode = std::fs::metadata(&d).unwrap().permissions().mode() & 0o777;
        std::fs::remove_dir(&d).unwrap();
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn canvas_json_and_cards() {
        let c = parse_canvas_json(br#"{"workspaces":[{"label":"a","x":1,"y":2,"w":3,"h":4,"color":255}],"minimap":false}"#).unwrap();
        assert_eq!((c.workspaces.len(), c.minimap, c.sidebar), (1, false, true));
        assert_eq!(parse_canvas_json(b"{}").unwrap(), CanvasJson::default());
        assert!(parse_canvas_json(b"nope").is_err());
        let f = card_fields(&DaemonCard { id: 3, text: "[ ] x".into(), color: "\"blue\"".into(), archived: true });
        assert_eq!(Value::Object(f), json!({"text": "[ ] x", "color": "blue", "min": false, "archived": true}));
        assert_eq!(card_fields(&DaemonCard { id: 3, text: String::new(), color: "\"mauve\"".into(), archived: false })["color"], "yellow");
    }

    #[test]
    fn only_a_refused_document_is_a_lasting_problem() {
        use crate::Error;
        use battleground_hcclient::{Error as Hc, Machine, RpcError};
        for e in [Error::Unreadable { doc: "bg-r-x".into() }, Error::ReadOnly { doc: "bg-r-x".into(), v: 2 }, Error::Invalid("x".into()), Error::Client(Hc::Rpc(RpcError { kind: "too_large".into(), message: "x".into(), hint: None }))] {
            assert!(lasting(&e), "{e:?}");
        }
        for e in [
            Error::Client(Hc::ConnectionLost),
            Error::Client(Hc::LineLost { machine: "b".into(), why: None }),
            Error::Client(Hc::Closed),
            Error::Client(Hc::HelloTimeout(std::time::Duration::from_secs(1))),
            Error::DidNotHappen { machine: Machine::Local, silent: false },
            Error::MayNotHaveBeenSaved { what: "x".into() },
            Error::Busy,
            Error::Halted,
        ] {
            assert!(!lasting(&e), "{e:?}");
        }
    }
}
