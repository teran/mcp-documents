//! Write-side validation and persistence.
//!
//! Mirrors the read-side discipline (`file_reader.rs`) for writes, enforcing
//! three safety guarantees:
//! - **Scoped destination** — every destination is canonicalized and must be
//!   within `ALLOW_WRITE_DIR` (fail-closed when that is not configured).
//! - **No silent overwrite** — `write_bytes_atomic` refuses to replace an
//!   existing file unless `overwrite` is set, using `create_new`/`O_EXCL`
//!   semantics so an existing file is never touched without explicit opt-in.
//! - **Atomic persist** — bytes are written to a same-directory temp file
//!   (unpredictable random suffix, `create_new`, mode 0600), `fsync`'d, then
//!   atomically placed; a crash never leaves a truncated target.
//!
//! The final destination component is never followed through a symlink
//! (closing the check/write TOCTOU analog of the read path).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::config::allowwrite_roots;
use crate::domain::error::ExtractionError;

fn io_err(path: &Path, e: std::io::Error) -> ExtractionError {
    ExtractionError::Io(format!("{}: {e}", path.display()))
}

/// Open options with a restrictive `0600` mode on Unix (mirroring the log-file
/// handling, L01/S22). Generated document content is classified Restricted and
/// is now persisted.
fn open_options_0600() -> OpenOptions {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

/// Canonicalize the **parent** of a destination and require it to be within
/// `ALLOW_WRITE_DIR`. Returns the absolute destination path (canonical parent
/// + final component).
///
/// A not-yet-existing destination is validated by canonicalizing its parent;
/// the final component is opened with `O_NOFOLLOW`-safe semantics (see
/// [`validate_write_destination`]). Fails closed (writes disabled) when
/// `ALLOW_WRITE_DIR` is not configured.
pub fn canonicalize_within_write_dir(path: &Path) -> Result<PathBuf, ExtractionError> {
    let roots = allowwrite_roots().ok_or_else(|| {
        ExtractionError::Io(
            "writes are disabled: ALLOW_WRITE_DIR (or ALLOW_ROOT_DIR) is not configured".into(),
        )
    })?;
    let parent = path.parent().ok_or_else(|| {
        ExtractionError::Io(format!("{} has no parent directory", path.display()))
    })?;
    let parent_canon = std::fs::canonicalize(parent)
        .map_err(|e| ExtractionError::Io(format!("failed to resolve {}: {e}", parent.display())))?;
    let root_canons: Vec<PathBuf> = roots
        .iter()
        .map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
        .collect();
    let inside = root_canons.iter().any(|rc| parent_canon.starts_with(rc));
    if !inside {
        let listed = root_canons
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ExtractionError::Io(format!(
            "path {} is outside ALLOW_WRITE_DIR {listed}",
            parent_canon.display()
        )));
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| ExtractionError::Io(format!("{} has no file name", path.display())))?;
    Ok(parent_canon.join(file_name))
}

/// Validate a write destination against `ALLOW_WRITE_DIR` and the overwrite
/// policy, returning the canonical destination.
///
/// - Outside-root → `Io`.
/// - Existing directory or a symlink → `Io` (never write through a symlink).
/// - Existing file and `overwrite == false` → `Io("destination exists…")`
///   (no silent overwrite).
pub fn validate_write_destination(
    path: &Path,
    overwrite: bool,
) -> Result<PathBuf, ExtractionError> {
    let canonical = canonicalize_within_write_dir(path)?;
    match std::fs::symlink_metadata(&canonical) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(ExtractionError::Io(format!(
                    "destination is a directory: {}",
                    canonical.display()
                )));
            }
            if meta.file_type().is_symlink() {
                return Err(ExtractionError::Io(format!(
                    "destination is a symlink: {}",
                    canonical.display()
                )));
            }
            if !overwrite {
                return Err(ExtractionError::Io(format!(
                    "destination exists: {} (pass overwrite=true to replace)",
                    canonical.display()
                )));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(ExtractionError::Io(format!(
                "failed to stat {}: {e}",
                canonical.display()
            )));
        }
    }
    Ok(canonical)
}

/// Create a unique temp file (unpredictable crypto-random suffix, `create_new`,
/// mode 0600) in `parent`, retrying on the rare name collision. The random
/// component is drawn fresh on **every** attempt, so a collision retry uses a
/// new unpredictable value (НФ#2 — never a predictable pid/nanos sequence).
fn create_temp_file(parent: &Path) -> Result<(PathBuf, File), ExtractionError> {
    for attempt in 0..16 {
        let mut rand = [0u8; 16];
        getrandom::fill(&mut rand).map_err(|e| {
            ExtractionError::Io(format!("failed to draw randomness for temp file: {e}"))
        })?;
        let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let name = format!(".mcp-documents-write-{suffix}-{attempt}.tmp");
        let tmp = parent.join(&name);
        match open_options_0600().write(true).create_new(true).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&tmp, e)),
        }
    }
    Err(ExtractionError::Io(
        "could not create a unique temp file for atomic write".into(),
    ))
}

/// Atomically write `bytes` to `path` within `ALLOW_WRITE_DIR`, returning the
/// canonical destination path.
///
/// Bytes go to a same-directory temp file, are `fsync`'d, then placed:
/// - `overwrite == true`  → `rename` (atomic replace, no partial target).
/// - `overwrite == false` → `hard_link` to the destination (fails with
///   `AlreadyExists` if the destination appeared, so no silent overwrite even
///   under a race), then the temp is removed.
pub fn write_bytes_atomic(
    path: &Path,
    bytes: &[u8],
    overwrite: bool,
) -> Result<PathBuf, ExtractionError> {
    let canonical = validate_write_destination(path, overwrite)?;
    let parent = canonical
        .parent()
        .ok_or_else(|| ExtractionError::Io(format!("{} has no parent", canonical.display())))?;

    let (temp_path, mut temp_file) = create_temp_file(parent)?;
    let result = (|| -> Result<(), ExtractionError> {
        temp_file
            .write_all(bytes)
            .map_err(|e| io_err(&temp_path, e))?;
        temp_file.sync_all().map_err(|e| io_err(&temp_path, e))?;
        if overwrite {
            std::fs::rename(&temp_path, &canonical).map_err(|e| io_err(&canonical, e))?;
        } else {
            std::fs::hard_link(&temp_path, &canonical).map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    ExtractionError::Io(format!(
                        "destination exists: {} (pass overwrite=true to replace)",
                        canonical.display()
                    ))
                } else {
                    io_err(&canonical, e)
                }
            })?;
            let _ = std::fs::remove_file(&temp_path);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result.map(|()| canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ENV_LOCK;
    use std::path::Path;
    use std::sync::MutexGuard;

    fn lock() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set_var(k: &str, v: &str) {
        unsafe { std::env::set_var(k, v) };
    }
    fn remove_var(k: &str) {
        unsafe { std::env::remove_var(k) };
    }
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("mcp-fw-{tag}-{}", std::process::id()))
    }

    #[test]
    fn create_temp_file_uses_crypto_random_distinct_suffixes() {
        // НФ#2: temp files get an unpredictable crypto-random suffix drawn per
        // attempt, so two files in the same directory get distinct names and
        // the random component is exactly 16 bytes -> 32 lowercase hex chars.
        let dir = temp_dir("rand");
        std::fs::create_dir_all(&dir).unwrap();
        let (p1, f1) = create_temp_file(&dir).unwrap();
        let (p2, f2) = create_temp_file(&dir).unwrap();
        let n1 = p1.file_name().unwrap().to_string_lossy().into_owned();
        let n2 = p2.file_name().unwrap().to_string_lossy().into_owned();
        assert_ne!(n1, n2, "two temp files must get distinct names");
        let hexlen = |n: &str| n.split('-').nth(3).unwrap().len();
        assert_eq!(hexlen(&n1), 32, "name: {n1}");
        assert_eq!(hexlen(&n2), 32, "name: {n2}");
        drop(f1);
        drop(f2);
        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn create_temp_file_surfaces_non_collision_open_error() {
        // A temp-file open failure that is NOT a name collision — here the
        // "parent" is an existing file, so `parent.join(name)` cannot be opened
        // (NotADirectory/ENOTDIR) — surfaces as an `Io` error via the fallback
        // arm, rather than being mis-handled as a collision retry or looping.
        let dir = temp_dir("openfail");
        std::fs::create_dir_all(&dir).unwrap();
        let parent_file = dir.join("not-a-dir");
        std::fs::write(&parent_file, b"x").unwrap();
        let err = create_temp_file(&parent_file).unwrap_err();
        assert!(matches!(err, ExtractionError::Io(_)));
        assert!(
            err.to_string().contains("failed") || err.to_string().contains("mcp-documents-write"),
            "expected a descriptive Io error, got: {err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_fails_closed_when_no_root_configured() {
        let _g = lock();
        remove_var("ALLOW_WRITE_DIR");
        remove_var("ALLOW_ROOT_DIR");
        let err = canonicalize_within_write_dir(Path::new("/tmp/x.docx")).unwrap_err();
        assert!(err.to_string().contains("writes are disabled"));
    }

    #[test]
    fn write_within_root_succeeds() {
        let _g = lock();
        let dir = temp_dir("in");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let dest = dir.join("out.docx");
        let canonical = write_bytes_atomic(&dest, b"hello", false).unwrap();
        assert_eq!(std::fs::read(&canonical).unwrap(), b"hello");
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[test]
    fn write_outside_root_rejected() {
        let _g = lock();
        let dir = temp_dir("in2");
        let outside = temp_dir("out2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let dest = outside.join("x.docx");
        let err = write_bytes_atomic(&dest, b"x", false).unwrap_err();
        assert!(err.to_string().contains("outside ALLOW_WRITE_DIR"));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[test]
    fn write_refuses_overwrite_without_flag_and_leaves_file_untouched() {
        let _g = lock();
        let dir = temp_dir("ow");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let dest = dir.join("out.docx");
        std::fs::write(&dest, b"old").unwrap();
        // !overwrite -> refused; the existing file is untouched (no partial
        // write / no silent overwrite).
        let err = write_bytes_atomic(&dest, b"new", false).unwrap_err();
        assert!(err.to_string().contains("destination exists"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        // overwrite -> replaced atomically.
        let canonical = write_bytes_atomic(&dest, b"new", true).unwrap();
        assert_eq!(std::fs::read(&canonical).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[test]
    fn write_to_nonexistent_parent_fails_cleanly() {
        let _g = lock();
        let dir = temp_dir("np");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let dest = dir.join("no-such-dir").join("out.docx");
        let err = write_bytes_atomic(&dest, b"x", false).unwrap_err();
        assert!(matches!(err, ExtractionError::Io(_)));
        // No temp or target file is left behind.
        assert!(!dest.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[cfg(unix)]
    #[test]
    fn write_rejects_symlink_destination() {
        use std::os::unix::fs::symlink;
        let _g = lock();
        let dir = temp_dir("sym");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let target = dir.join("target.txt");
        let link = dir.join("link.docx");
        std::fs::write(&target, b"t").unwrap();
        symlink(&target, &link).unwrap();
        let err = write_bytes_atomic(&link, b"x", true).unwrap_err();
        assert!(err.to_string().contains("symlink"));
        assert_eq!(std::fs::read(&target).unwrap(), b"t");
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[test]
    fn validate_write_destination_rejects_directory() {
        let _g = lock();
        let dir = temp_dir("dir");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let err = validate_write_destination(&sub, true).unwrap_err();
        assert!(err.to_string().contains("directory"));
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[test]
    fn canonicalize_rejects_path_with_no_parent() {
        let _g = lock();
        let dir = temp_dir("nop");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        // An empty path has no parent component -> "no parent directory".
        let err = canonicalize_within_write_dir(Path::new("")).unwrap_err();
        assert!(err.to_string().contains("no parent"));
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[test]
    fn canonicalize_rejects_path_with_no_file_name() {
        let _g = lock();
        let dir = temp_dir("nofn");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        // "dir/.." resolves its parent but terminates in ".." -> no file name.
        let err = canonicalize_within_write_dir(&dir.join("..")).unwrap_err();
        assert!(err.to_string().contains("no file name"));
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }

    #[cfg(unix)]
    #[test]
    fn write_fails_cleanly_when_directory_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let _g = lock();
        let dir = temp_dir("ro");
        std::fs::create_dir_all(&dir).unwrap();
        set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap());
        let orig = std::fs::metadata(&dir).unwrap().permissions();
        let mut ro = orig.clone();
        ro.set_mode(0o500); // r-x: canonicalize/stat still work, writes are denied.
        std::fs::set_permissions(&dir, ro).unwrap();
        // Probe: skip when running as root (permissions do not block writes).
        if std::fs::write(dir.join("probe"), b"x").is_ok() {
            std::fs::set_permissions(&dir, orig).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            remove_var("ALLOW_WRITE_DIR");
            return;
        }
        let dest = dir.join("out.docx");
        // Temp-file creation fails -> Io (fail-closed), nothing left behind.
        let err = write_bytes_atomic(&dest, b"x", false).unwrap_err();
        assert!(matches!(err, ExtractionError::Io(_)));
        assert!(!dest.exists());
        std::fs::set_permissions(&dir, orig).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        remove_var("ALLOW_WRITE_DIR");
    }
}
