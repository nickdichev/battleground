//! The old battleground-daemon, read only: how many of its sessions still
//! run there (the app doesn't show them, and doesn't carry them over).
//!
//! Like the importer, it reads a copy: `daemon.db` and its `-wal` go into a
//! fresh folder only this user can enter, the copy is read, and the folder
//! is removed. The daemon and its files are never written or stopped.

use std::path::{Path, PathBuf};

/// Sessions in `daemon.db` whose program hasn't ended. `None`: no
/// database there, or it can't be read.
pub fn running_sessions(db: &Path) -> Option<u64> {
    if !db.is_file() {
        return None;
    }
    let dir = private_dir()?;
    let n = (|| {
        let copy = dir.join("daemon.db");
        std::fs::copy(db, &copy).ok()?;
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        if wal.is_file() {
            std::fs::copy(&wal, dir.join("daemon.db-wal")).ok()?;
        }
        let c = rusqlite::Connection::open(&copy).ok()?;
        let has = c.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name='sessions'", [], |r| r.get::<_, i64>(0)).ok()? > 0;
        if !has {
            return Some(0);
        }
        c.query_row("SELECT count(*) FROM sessions WHERE exited_ms IS NULL", [], |r| r.get::<_, i64>(0)).ok().map(|n| n.max(0) as u64)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    n
}

fn private_dir() -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    for k in 0..16 {
        let p = std::env::temp_dir().join(format!("bg-old-{}-{k}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0)));
        match std::fs::DirBuilder::new().mode(0o700).create(&p) {
            Ok(()) => return Some(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counted from a copy; the database itself is left byte for byte.
    #[test]
    fn counts_running_sessions_from_a_copy() {
        let dir = private_dir().unwrap();
        let db = dir.join("daemon.db");
        {
            let c = rusqlite::Connection::open(&db).unwrap();
            c.execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE sessions (id INTEGER PRIMARY KEY, exited_ms INTEGER);
                 INSERT INTO sessions VALUES (1, NULL), (2, 5), (3, NULL);",
            )
            .unwrap();
            let before = std::fs::read(&db).unwrap();
            assert_eq!(running_sessions(&db), Some(2));
            assert_eq!(std::fs::read(&db).unwrap(), before);
        }
        assert_eq!(running_sessions(&dir.join("missing.db")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
