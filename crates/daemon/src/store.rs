//! What the daemon remembers across restarts, in SQLite next to its socket
//! (`daemon.sock` → `daemon.db`): sessions (how to start them again, and
//! their name, role, tags, layout), cards, mail and id counters.
//!
//! Each daemon keeps its own file. The app talks to every machine's daemon
//! and draws them on one canvas, so nothing needs syncing between machines.
//!
//! Writes go through on every change. Enums and lists are stored as JSON
//! text so a row stays readable with the `sqlite3` CLI.

use std::path::Path;

use anyhow::{Context, Result};
use battleground_proto::{Card, CreateSpec, Mail, SessionId, SessionInfo};
use rusqlite::{Connection, OptionalExtension, params};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY,
    program TEXT NOT NULL,
    args TEXT NOT NULL,
    env TEXT NOT NULL,
    cwd TEXT,
    name TEXT NOT NULL,
    role TEXT,
    tags TEXT NOT NULL,
    parent INTEGER,
    meta TEXT NOT NULL,
    pwd TEXT NOT NULL,
    cols INTEGER NOT NULL,
    rows INTEGER NOT NULL,
    -- Set by the program itself (e.g. Claude's SessionStart hook): run this
    -- instead of the original command to pick up where it left off.
    restore_argv TEXT,
    restore_cwd TEXT,
    -- Unix ms when its program ended, if it did.
    exited_ms INTEGER
);
CREATE TABLE IF NOT EXISTS cards (
    id INTEGER PRIMARY KEY,
    text TEXT NOT NULL,
    color TEXT NOT NULL,
    session INTEGER,
    author INTEGER,
    meta TEXT NOT NULL,
    archived INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS mail (
    id INTEGER PRIMARY KEY,
    from_id INTEGER,
    from_name TEXT NOT NULL,
    to_id INTEGER NOT NULL,
    address TEXT NOT NULL,
    body TEXT NOT NULL,
    sent_ms INTEGER NOT NULL,
    delivery TEXT NOT NULL,
    read INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS counters (name TEXT PRIMARY KEY, value INTEGER NOT NULL);
";

pub struct Store {
    db: Connection,
}

/// A saved session, ready to be started again.
pub struct Saved {
    pub id: SessionId,
    pub spec: CreateSpec,
    pub restore: Option<(Vec<String>, Option<String>)>,
    pub exited_ms: Option<u64>,
}

fn json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

fn unjson<T: serde::de::DeserializeOwned + Default>(s: &str) -> T {
    serde_json::from_str(s).unwrap_or_default()
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let db = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        db.execute_batch(SCHEMA)?;
        Ok(Store { db })
    }

    pub fn counter(&self, name: &str) -> u64 {
        self.db
            .query_row("SELECT value FROM counters WHERE name = ?1", [name], |r| r.get::<_, i64>(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or(1) as u64
    }

    pub fn set_counter(&self, name: &str, value: u64) {
        log(self.db.execute(
            "INSERT INTO counters (name, value) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET value = ?2",
            params![name, value as i64],
        ));
    }

    pub fn add_session(&self, id: SessionId, spec: &CreateSpec) {
        log(self.db.execute(
            "INSERT OR REPLACE INTO sessions (id, program, args, env, cwd, name, role, tags, parent, meta, pwd, cols, rows)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '', ?11, ?12)",
            params![
                id as i64,
                spec.program,
                json(&spec.args),
                json(&spec.env),
                spec.cwd,
                spec.name,
                spec.role,
                json(&spec.tags),
                spec.parent.map(|p| p as i64),
                spec.meta,
                spec.cols,
                spec.rows,
            ],
        ));
    }

    /// The parts of a session's info that are worth keeping.
    pub fn save_session(&self, i: &SessionInfo) {
        log(self.db.execute(
            "UPDATE sessions SET name = ?2, role = ?3, tags = ?4, parent = ?5, meta = ?6, pwd = ?7, cols = ?8, rows = ?9 WHERE id = ?1",
            params![i.id as i64, i.name, i.role, json(&i.tags), i.parent.map(|p| p as i64), i.meta, i.pwd, i.cols, i.rows],
        ));
    }

    pub fn set_restore(&self, id: SessionId, argv: &[String], cwd: Option<&str>) {
        let argv = (!argv.is_empty()).then(|| json(&argv));
        log(self.db.execute("UPDATE sessions SET restore_argv = ?2, restore_cwd = ?3 WHERE id = ?1", params![id as i64, argv, cwd]));
    }

    pub fn set_exited(&self, id: SessionId, ms: Option<u64>) {
        log(self.db.execute("UPDATE sessions SET exited_ms = ?2 WHERE id = ?1", params![id as i64, ms.map(|t| t as i64)]));
    }

    pub fn remove_session(&self, id: SessionId) {
        log(self.db.execute("DELETE FROM sessions WHERE id = ?1", [id as i64]));
    }

    pub fn sessions(&self) -> Result<Vec<Saved>> {
        let mut q = self.db.prepare(
            "SELECT id, program, args, env, cwd, name, role, tags, parent, meta, pwd, cols, rows, restore_argv, restore_cwd, exited_ms FROM sessions ORDER BY id",
        )?;
        let rows = q.query_map([], |r| {
            let pwd: String = r.get(10)?;
            let cwd: Option<String> = r.get(4)?;
            let restore_argv: Option<String> = r.get(13)?;
            Ok(Saved {
                id: r.get::<_, i64>(0)? as SessionId,
                spec: CreateSpec {
                    program: r.get(1)?,
                    args: unjson(&r.get::<_, String>(2)?),
                    env: unjson(&r.get::<_, String>(3)?),
                    // Start again where it last was.
                    cwd: Some(pwd).filter(|p| !p.is_empty()).or(cwd),
                    name: r.get(5)?,
                    role: r.get(6)?,
                    tags: unjson(&r.get::<_, String>(7)?),
                    parent: r.get::<_, Option<i64>>(8)?.map(|p| p as SessionId),
                    meta: r.get(9)?,
                    cols: r.get(11)?,
                    rows: r.get(12)?,
                },
                exited_ms: r.get::<_, Option<i64>>(15)?.map(|t| t as u64),
                restore: restore_argv.map(|a| unjson::<Vec<String>>(&a)).filter(|a| !a.is_empty()).map(|a| (a, r.get(14).ok().flatten())),
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    /// Replace all cards (there are few, and they change together).
    pub fn save_cards(&mut self, cards: &[Card]) {
        let tx = match self.db.transaction() {
            Ok(tx) => tx,
            Err(e) => return eprintln!("store: {e}"),
        };
        log(tx.execute("DELETE FROM cards", []));
        for c in cards {
            log(tx.execute(
                "INSERT INTO cards (id, text, color, session, author, meta, archived) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![c.id as i64, c.text, json(&c.color), c.session.map(|s| s as i64), c.author.map(|s| s as i64), c.meta, c.archived],
            ));
        }
        log(tx.commit());
    }

    pub fn cards(&self) -> Result<Vec<Card>> {
        let mut q = self.db.prepare("SELECT id, text, color, session, author, meta, archived FROM cards ORDER BY id")?;
        let rows = q.query_map([], |r| {
            Ok(Card {
                id: r.get::<_, i64>(0)? as u64,
                text: r.get(1)?,
                color: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or(battleground_proto::CardColor::Yellow),
                session: r.get::<_, Option<i64>>(3)?.map(|s| s as SessionId),
                author: r.get::<_, Option<i64>>(4)?.map(|s| s as SessionId),
                meta: r.get(5)?,
                archived: r.get(6)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn save_mail(&self, m: &Mail) {
        log(self.db.execute(
            "INSERT OR REPLACE INTO mail (id, from_id, from_name, to_id, address, body, sent_ms, delivery, read)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![m.id as i64, m.from.map(|f| f as i64), m.from_name, m.to as i64, m.address, m.body, m.sent_ms as i64, json(&m.delivery), m.read],
        ));
    }

    pub fn remove_mail_to(&self, id: SessionId) {
        log(self.db.execute("DELETE FROM mail WHERE to_id = ?1", [id as i64]));
    }

    pub fn mail(&self) -> Result<Vec<Mail>> {
        let mut q = self.db.prepare("SELECT id, from_id, from_name, to_id, address, body, sent_ms, delivery, read FROM mail ORDER BY id")?;
        let rows = q.query_map([], |r| {
            Ok(Mail {
                id: r.get::<_, i64>(0)? as u64,
                from: r.get::<_, Option<i64>>(1)?.map(|s| s as SessionId),
                from_name: r.get(2)?,
                to: r.get::<_, i64>(3)? as SessionId,
                address: r.get(4)?,
                body: r.get(5)?,
                sent_ms: r.get::<_, i64>(6)? as u64,
                delivery: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or(battleground_proto::Delivery::Auto),
                read: r.get(8)?,
            })
        })?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }
}

/// Saving is best effort: a failed write is logged, never fatal.
fn log<T>(r: rusqlite::Result<T>) {
    if let Err(e) = r {
        eprintln!("store: {e}");
    }
}

#[cfg(test)]
mod tests {
    use battleground_proto::{CardColor, Delivery};

    use super::*;

    #[test]
    fn round_trips_sessions_cards_and_mail() {
        let path = std::env::temp_dir().join(format!("bg-store-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut s = Store::open(&path).unwrap();
        let spec = CreateSpec { program: "/bin/zsh".into(), args: vec!["-l".into()], cols: 80, rows: 24, name: "w1".into(), cwd: Some("/tmp".into()), ..Default::default() };
        s.add_session(7, &spec);
        let mut info = SessionInfo {
            id: 7,
            name: "worker-1".into(),
            role: Some("worker".into()),
            tags: vec!["x".into()],
            parent: Some(3),
            command: String::new(),
            title: String::new(),
            pwd: "/var".into(),
            cols: 100,
            rows: 30,
            alive: true,
            meta: "1,2,".into(),
            attention: Default::default(),
            unread: 0,
        };
        s.save_session(&info);
        s.set_restore(7, &["claude".into(), "--resume".into(), "abc".into()], Some("/proj"));
        s.save_cards(&[Card { id: 2, text: "[ ] a".into(), color: CardColor::Blue, session: Some(7), author: None, meta: String::new(), archived: true }]);
        s.save_mail(&Mail { id: 5, from: None, from_name: "user".into(), to: 7, address: "7".into(), body: "hi".into(), sent_ms: 9, delivery: Delivery::Inbox, read: false });
        s.set_counter("card", 3);
        drop(s);

        let s = Store::open(&path).unwrap();
        let saved = s.sessions().unwrap();
        assert_eq!(saved.len(), 1);
        let r = &saved[0];
        assert_eq!((r.id, r.spec.name.as_str(), r.spec.cwd.as_deref(), r.spec.parent, r.spec.cols), (7, "worker-1", Some("/var"), Some(3), 100));
        assert_eq!(r.restore, Some((vec!["claude".into(), "--resume".into(), "abc".into()], Some("/proj".into()))));
        assert_eq!(s.cards().unwrap()[0].color, CardColor::Blue);
        assert!(s.cards().unwrap()[0].archived);
        assert_eq!(s.mail().unwrap()[0].delivery, Delivery::Inbox);
        assert_eq!((s.counter("card"), s.counter("mail")), (3, 1));
        info.name = "renamed".into();
        s.save_session(&info);
        s.set_restore(7, &[], None);
        assert!(s.sessions().unwrap()[0].restore.is_none());
        s.remove_session(7);
        assert!(s.sessions().unwrap().is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
