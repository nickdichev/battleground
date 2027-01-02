//! A source's token read from a file (`token-file=`), with the checks
//! agent-desk's headers helper makes (dotfiles `lib/agent-desk.nix`): the
//! file must exist, be a regular file (a symlink to one is followed), give
//! group and others no access at all, and hold one token. Errors name the
//! file, never what is in it.

use std::io::Read;
use std::path::Path;

/// More than this is not a token; reading stops here.
const MAX_LEN: u64 = 4096;

/// The token in `path`, surrounding whitespace dropped, or why not.
pub fn read_token_file(path: &Path) -> Result<String, String> {
    let shown = path.display();
    let fail = |why: String| format!("token file {shown}: {why}");
    // Checked before opening: opening a FIFO or a device could block or
    // read something that is not a file at all.
    let meta = std::fs::metadata(path).map_err(|e| {
        fail(match e.kind() {
            std::io::ErrorKind::NotFound => "not found".into(),
            _ => e.to_string(),
        })
    })?;
    if !meta.is_file() {
        return Err(fail("not a regular file".into()));
    }
    let f = std::fs::File::open(path).map_err(|e| fail(e.to_string()))?;
    // The mode again, of the file actually opened (it may have been
    // swapped since the check above).
    let meta = f.metadata().map_err(|e| fail(e.to_string()))?;
    if !meta.is_file() {
        return Err(fail("not a regular file".into()));
    }
    check_mode(&meta).map_err(fail)?;
    let mut buf = Vec::new();
    f.take(MAX_LEN + 1).read_to_end(&mut buf).map_err(|e| fail(e.to_string()))?;
    if buf.len() as u64 > MAX_LEN {
        return Err(fail(format!("longer than {MAX_LEN} bytes, not a token")));
    }
    let token = std::str::from_utf8(&buf).map(str::trim).unwrap_or("\u{0}");
    if token.is_empty() {
        return Err(fail("empty".into()));
    }
    // RFC 6750 token characters, as the headers helper allows.
    if !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b)) {
        return Err(fail("does not hold a token (one line of letters, digits and -._~+/=)".into()));
    }
    Ok(token.to_string())
}

/// No bit for group or others: 0600 and 0400 pass, 0640 and 0644 do not.
#[cfg(unix)]
fn check_mode(meta: &std::fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!("open to group or others (mode {mode:03o}); it should be 0400 or 0600"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_mode(_: &std::fs::Metadata) -> Result<(), String> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write(dir: &Path, name: &str, body: &str, mode: u32) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn reads_a_private_file_and_refuses_the_rest() {
        let dir = std::env::temp_dir().join(format!("bg-token-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ok = write(&dir, "ok", "s3cret_-.~+/=\n", 0o400);
        assert_eq!(read_token_file(&ok).unwrap(), "s3cret_-.~+/=");
        assert_eq!(read_token_file(&write(&dir, "rw", "  abc  ", 0o600)).unwrap(), "abc");
        // A symlink to a private file is what clan provisions.
        let link = dir.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&ok, &link).unwrap();
        assert_eq!(read_token_file(&link).unwrap(), "s3cret_-.~+/=");

        let refused = |p: &Path, why: &str| {
            let e = read_token_file(p).unwrap_err();
            assert!(e.starts_with(&format!("token file {}: ", p.display())) && e.contains(why), "{e}");
            assert!(!e.contains("s3cret") && !e.contains("l00se"), "{e}");
        };
        refused(&dir.join("missing"), "not found");
        refused(&write(&dir, "group", "l00se", 0o640), "open to group or others (mode 640)");
        refused(&write(&dir, "world", "l00se", 0o604), "(mode 604)");
        refused(&write(&dir, "empty", " \n", 0o600), "empty");
        refused(&write(&dir, "two", "s3cret l00se\n", 0o600), "does not hold a token");
        refused(&write(&dir, "big", &"a".repeat(5000), 0o600), "longer than");
        refused(&dir, "not a regular file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
