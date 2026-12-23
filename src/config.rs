//! Runtime configuration read from environment variables.
//!
//! All settings have safe defaults and are read at call time (so tests can set
//! them per-case). None of these are MCP-framework settings, so they use
//! unprefixed names (`MAX_INPUT_BYTES`, `OCR_MAX_PAGES`, `OCR_CONCURRENCY`,
//! `ALLOW_ROOT_DIR`, `MAX_RETURN_CHARS`).

use std::path::PathBuf;
use std::str::FromStr;

/// Global lock serializing tests that mutate process-wide env vars.
///
/// `config`, `tools` and `file_reader` tests all read/write the same env vars
/// (`MAX_INPUT_BYTES`, `ALLOW_ROOT_DIR`, ...). Each used to define its own local
/// `Mutex`, so the full parallel test suite raced on those env vars (e.g. a
/// `config` test resetting `MAX_INPUT_BYTES` while a `tools` test was mid-way
/// relying on a value it had just set, causing flaky failures). All such tests
/// must take this single shared lock instead.
#[cfg(test)]
pub static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Default maximum input size in bytes (250 MiB).
pub const DEFAULT_MAX_INPUT_BYTES: usize = 250 * 1024 * 1024;

/// Default maximum number of OCR pages processed per single request.
pub const DEFAULT_OCR_MAX_PAGES: usize = 300;

/// Default maximum characters returned for a `word_range` chunk (safety net).
pub const DEFAULT_MAX_RETURN_CHARS: usize = 50_000_000;

/// Default maximum decompressed bytes for a single archive member (256 MiB).
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

/// Default maximum generated output size in bytes (250 MiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 250 * 1024 * 1024;

/// Default log file name when `LOG_FILENAME` is unset.
pub const DEFAULT_LOG_FILENAME: &str = "mcp-documents.log";

/// Log output format, from `LOG_FORMAT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// Human-readable text (default).
    #[default]
    Text,
    /// Structured JSON lines (`LOG_FORMAT=json`).
    Json,
}

/// Read `LOG_LEVEL` and parse it into a `tracing::Level`.
///
/// This server is **stdio-only**, so logging is enabled **only when
/// `LOG_LEVEL` is set** (L02): an unset/empty value returns `None` (logging
/// disabled); an unparseable value also returns `None`.
pub fn log_level() -> Option<tracing::Level> {
    let raw = std::env::var("LOG_LEVEL").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    tracing::Level::from_str(trimmed).ok()
}

/// Read `LOG_FILENAME`, defaulting to [`DEFAULT_LOG_FILENAME`] (L03).
pub fn log_filename() -> String {
    match std::env::var("LOG_FILENAME") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => DEFAULT_LOG_FILENAME.to_string(),
    }
}

/// Read `LOG_FORMAT`: `json` (case-insensitive) selects [`LogFormat::Json`],
/// anything else defaults to [`LogFormat::Text`] (L04).
pub fn log_format() -> LogFormat {
    match std::env::var("LOG_FORMAT") {
        Ok(v) if v.trim().eq_ignore_ascii_case("json") => LogFormat::Json,
        _ => LogFormat::Text,
    }
}

/// Read `MAX_INPUT_BYTES` (bytes), defaulting to 250 MiB. Enforced **before**
/// base64 decode and before/while reading a path file.
pub fn max_input_bytes() -> usize {
    env_usize("MAX_INPUT_BYTES", DEFAULT_MAX_INPUT_BYTES)
}

/// Read `OCR_MAX_PAGES`, defaulting to 300 — cap on OCR pages per request.
pub fn ocr_max_pages() -> usize {
    env_usize("OCR_MAX_PAGES", DEFAULT_OCR_MAX_PAGES)
}

/// Read `OCR_CONCURRENCY`, defaulting to the number of CPU cores. Bounds the
/// number of pages OCR'd in parallel per request (via a semaphore).
pub fn ocr_concurrency() -> usize {
    let from_env = env_usize("OCR_CONCURRENCY", 0);
    if from_env > 0 {
        return from_env;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

/// Read `MAX_RETURN_CHARS`, defaulting to 50M — safety-net cap on the size of a
/// `word_range` chunk returned to the caller (guards against a single enormous
/// whitespace-delimited "word").
pub fn max_return_chars() -> usize {
    env_usize("MAX_RETURN_CHARS", DEFAULT_MAX_RETURN_CHARS)
}

/// Read `MAX_DECOMPRESSED_BYTES`, defaulting to 256 MiB — cap on the
/// decompressed size of a single archive member (e.g. a PPTX slide XML part)
/// read by adapters that parse zip containers directly. Guards against
/// decompression bombs where a tiny compressed member expands to an enormous
/// amount of text.
pub fn max_decompressed_bytes() -> usize {
    env_usize("MAX_DECOMPRESSED_BYTES", DEFAULT_MAX_DECOMPRESSED_BYTES)
}

/// Read `MAX_OUTPUT_BYTES` (bytes), defaulting to 250 MiB. Cap on generated
/// file size in the write path → `ResourceLimit`.
pub fn max_output_bytes() -> usize {
    env_usize("MAX_OUTPUT_BYTES", DEFAULT_MAX_OUTPUT_BYTES)
}

/// The user's home directory, from `$HOME` (Unix) or `USERPROFILE` (Windows).
fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Expand a leading `~` (or `~/`) to the user's home directory.
///
/// `~` alone → home; `~/Documents/foo` → `<home>/Documents/foo`; any other
/// value (including absolute and relative paths) is returned unchanged. Falls
/// back to the literal input when the home directory is unavailable.
pub fn expand_tilde(input: &str) -> PathBuf {
    let trimmed = input.trim();
    if trimmed == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let mut base = home_dir().unwrap_or_else(|| PathBuf::from("~"));
        base.push(rest);
        return base;
    }
    PathBuf::from(trimmed)
}

/// The default root(s) when `ALLOW_ROOT_DIR` is unset.
fn default_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        // System disk root, e.g. `C:\`.
        let d = match std::env::var("SystemDrive") {
            Ok(d) if !d.is_empty() => format!("{d}\\"),
            _ => "C:\\".into(),
        };
        vec![PathBuf::from(d)]
    }
    #[cfg(not(windows))]
    {
        match home_dir() {
            Some(home) => vec![home.join("Documents")],
            None => vec![PathBuf::from("/")],
        }
    }
}

/// Read `ALLOW_ROOT_DIR` and return **one or more** root directories.
///
/// The variable may hold a single path or a comma/semicolon-separated list of
/// paths (each `~`-expanded). When unset/empty it defaults to `~/Documents` on
/// Unix (falling back to `/` when the home directory is unavailable, e.g. in
/// minimal containers) and to the system volume root on Windows. Every `path`
/// passed to a tool is canonicalized and must be within **any** of these roots.
pub fn allowroots() -> Vec<PathBuf> {
    match std::env::var("ALLOW_ROOT_DIR") {
        Ok(v) if !v.trim().is_empty() => v
            .split([';', ','])
            .map(|s| expand_tilde(s.trim()))
            .filter(|p| !p.as_os_str().is_empty())
            .collect::<Vec<_>>(),
        _ => default_roots(),
    }
}

/// The primary `ALLOW_ROOT_DIR` (first entry), for callers that want a single
/// root. See [`allowroots`] for the full (possibly multiple) set.
pub fn allowroot() -> PathBuf {
    allowroots()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Parse a comma/semicolon-separated root list from an env var (each entry
/// `~`-expanded). Returns `None` when the var is unset or empty.
fn parse_roots_env(key: &str) -> Option<Vec<PathBuf>> {
    let raw = std::env::var(key).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        trimmed
            .split([';', ','])
            .map(|s| expand_tilde(s.trim()))
            .filter(|p| !p.as_os_str().is_empty())
            .collect(),
    )
}

/// Read `ALLOW_WRITE_DIR`, falling back to an **explicitly-set** `ALLOW_ROOT_DIR`
/// when unset.
///
/// Returns `None` (writes **fail closed**) when neither is explicitly set —
/// writes never default to `/` or to the implicit `~/Documents` fallback of
/// [`allowroots`]. Every create `path` is canonicalized and must be within one
/// of these roots.
pub fn allowwrite_roots() -> Option<Vec<PathBuf>> {
    parse_roots_env("ALLOW_WRITE_DIR").or_else(|| parse_roots_env("ALLOW_ROOT_DIR"))
}

/// The primary `ALLOW_WRITE_DIR`, if any (see [`allowwrite_roots`]).
pub fn allowwrite_root() -> Option<PathBuf> {
    allowwrite_roots().and_then(|r| r.into_iter().next())
}

/// Parse a `usize` from the given env var, falling back to `default` on
/// missing/unparseable/zero-unless-explicit values.
fn env_usize(key: &str, default: usize) -> usize {
    match std::env::var(key) {
        Ok(v) => v.trim().parse::<usize>().unwrap_or(default),
        Err(_) => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    fn lock() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_var(key: &str, val: &str) {
        unsafe { std::env::set_var(key, val) };
    }
    fn remove_var(key: &str) {
        unsafe { std::env::remove_var(key) };
    }

    #[test]
    fn defaults_when_unset() {
        let _g = lock();
        remove_var("MAX_INPUT_BYTES");
        remove_var("OCR_MAX_PAGES");
        remove_var("OCR_CONCURRENCY");
        remove_var("MAX_RETURN_CHARS");
        remove_var("ALLOW_ROOT_DIR");
        assert_eq!(max_input_bytes(), DEFAULT_MAX_INPUT_BYTES);
        assert_eq!(ocr_max_pages(), DEFAULT_OCR_MAX_PAGES);
        assert_eq!(max_return_chars(), DEFAULT_MAX_RETURN_CHARS);
        assert_eq!(max_decompressed_bytes(), DEFAULT_MAX_DECOMPRESSED_BYTES);
        assert_eq!(
            ocr_concurrency(),
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        );
        #[cfg(not(windows))]
        {
            let expected = home_dir()
                .map(|h| h.join("Documents"))
                .unwrap_or_else(|| PathBuf::from("/"));
            assert_eq!(allowroot(), expected);
        }
    }

    #[test]
    fn parses_decompressed_bytes() {
        let _g = lock();
        set_var("MAX_DECOMPRESSED_BYTES", "1024");
        assert_eq!(max_decompressed_bytes(), 1024);
        remove_var("MAX_DECOMPRESSED_BYTES");
    }

    #[test]
    fn default_constants_have_expected_values() {
        // Literal-value assertions (independent of the constants) so a mutated
        // constant (e.g. `*` -> `+`) cannot hide behind a self-referential
        // `max_input_bytes() == DEFAULT_MAX_INPUT_BYTES` check.
        assert_eq!(DEFAULT_MAX_INPUT_BYTES, 262_144_000); // 250 MiB
        assert_eq!(DEFAULT_MAX_DECOMPRESSED_BYTES, 268_435_456); // 256 MiB
    }

    #[test]
    fn expand_tilde_handles_home_and_other() {
        let _g = lock();
        // Pin a known home so the `~`/`~/` branches run regardless of the
        // ambient HOME.
        let home = std::env::temp_dir().join(format!("mcp-thome-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        set_var("HOME", home.to_str().unwrap());

        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/Documents"), home.join("Documents"));

        // Non-tilde inputs are returned unchanged.
        assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
        assert_eq!(expand_tilde("rel/path"), PathBuf::from("rel/path"));
        // `~user` is intentionally NOT expanded (only `~` and `~/`).
        assert_eq!(expand_tilde("~other/x"), PathBuf::from("~other/x"));

        std::fs::remove_dir_all(&home).unwrap();
        remove_var("HOME");
    }

    #[test]
    fn allowroots_splits_and_expands_multiple() {
        let _g = lock();
        // Unset → a single default root.
        remove_var("ALLOW_ROOT_DIR");
        assert_eq!(allowroots().len(), 1);

        // Comma/semicolon-separated list, each entry `~`-expanded.
        let home = std::env::temp_dir().join(format!("mcp-aroot-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        set_var("HOME", home.to_str().unwrap());
        set_var("ALLOW_ROOT_DIR", "/a/b, ~/Downloads;/c/d");
        let roots = allowroots();
        assert_eq!(roots.len(), 3);
        assert_eq!(roots[0], PathBuf::from("/a/b"));
        assert_eq!(roots[1], home.join("Downloads"));
        assert_eq!(roots[2], PathBuf::from("/c/d"));
        remove_var("ALLOW_ROOT_DIR");
        std::fs::remove_dir_all(&home).unwrap();
        remove_var("HOME");
    }

    #[test]
    fn parses_env_values() {
        let _g = lock();
        set_var("MAX_INPUT_BYTES", "1024");
        set_var("OCR_MAX_PAGES", "7");
        set_var("OCR_CONCURRENCY", "3");
        set_var("MAX_RETURN_CHARS", "100");
        assert_eq!(max_input_bytes(), 1024);
        assert_eq!(ocr_max_pages(), 7);
        assert_eq!(ocr_concurrency(), 3);
        assert_eq!(max_return_chars(), 100);

        remove_var("MAX_INPUT_BYTES");
        remove_var("OCR_MAX_PAGES");
        remove_var("OCR_CONCURRENCY");
        remove_var("MAX_RETURN_CHARS");
    }

    #[test]
    fn invalid_env_falls_back_to_default() {
        let _g = lock();
        set_var("OCR_MAX_PAGES", "not-a-number");
        assert_eq!(ocr_max_pages(), DEFAULT_OCR_MAX_PAGES);
        remove_var("OCR_MAX_PAGES");
    }

    #[test]
    fn log_level_unset_or_empty_disables_logging() {
        let _g = lock();
        remove_var("LOG_LEVEL");
        assert_eq!(log_level(), None);
        set_var("LOG_LEVEL", "   ");
        assert_eq!(log_level(), None);
        remove_var("LOG_LEVEL");
    }

    #[test]
    fn log_level_parses_valid_levels() {
        let _g = lock();
        set_var("LOG_LEVEL", "debug");
        assert_eq!(log_level(), Some(tracing::Level::DEBUG));
        set_var("LOG_LEVEL", "INFO");
        assert_eq!(log_level(), Some(tracing::Level::INFO));
        set_var("LOG_LEVEL", "trace");
        assert_eq!(log_level(), Some(tracing::Level::TRACE));
        set_var("LOG_LEVEL", "warn");
        assert_eq!(log_level(), Some(tracing::Level::WARN));
        set_var("LOG_LEVEL", "ERROR");
        assert_eq!(log_level(), Some(tracing::Level::ERROR));
        remove_var("LOG_LEVEL");
    }

    #[test]
    fn log_level_invalid_value_disables_logging() {
        let _g = lock();
        set_var("LOG_LEVEL", "verbose");
        assert_eq!(log_level(), None);
        remove_var("LOG_LEVEL");
    }

    #[test]
    fn log_filename_defaults_and_overrides() {
        let _g = lock();
        remove_var("LOG_FILENAME");
        assert_eq!(log_filename(), DEFAULT_LOG_FILENAME);
        set_var("LOG_FILENAME", "");
        assert_eq!(log_filename(), DEFAULT_LOG_FILENAME);
        set_var("LOG_FILENAME", "/tmp/custom.log");
        assert_eq!(log_filename(), "/tmp/custom.log");
        remove_var("LOG_FILENAME");
    }

    #[test]
    fn log_format_defaults_to_text_and_json_override() {
        let _g = lock();
        remove_var("LOG_FORMAT");
        assert_eq!(log_format(), LogFormat::Text);
        set_var("LOG_FORMAT", "text");
        assert_eq!(log_format(), LogFormat::Text);
        set_var("LOG_FORMAT", "json");
        assert_eq!(log_format(), LogFormat::Json);
        set_var("LOG_FORMAT", "JSON");
        assert_eq!(log_format(), LogFormat::Json);
        remove_var("LOG_FORMAT");
    }

    #[test]
    fn expand_tilde_and_allowroots_use_home_env() {
        let _g = lock();
        // Force a known home dir so the `~`/`~/` expansion branches run even in
        // environments where HOME is otherwise unset.
        let home = std::env::temp_dir().join(format!("mcp-home-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        set_var("HOME", home.to_str().unwrap());

        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/Documents"), home.join("Documents"));

        // allowroots() with HOME set defaults to <home>/Documents.
        remove_var("ALLOW_ROOT_DIR");
        assert_eq!(allowroot(), home.join("Documents"));

        std::fs::remove_dir_all(&home).unwrap();
        remove_var("HOME");
        remove_var("ALLOW_ROOT_DIR");
    }

    #[test]
    fn default_output_bytes_literal() {
        // Literal assertion so a mutated constant cannot hide behind a
        // self-referential check.
        assert_eq!(DEFAULT_MAX_OUTPUT_BYTES, 262_144_000); // 250 MiB
    }

    #[test]
    fn max_output_bytes_default_and_parse() {
        let _g = lock();
        remove_var("MAX_OUTPUT_BYTES");
        assert_eq!(max_output_bytes(), DEFAULT_MAX_OUTPUT_BYTES);
        set_var("MAX_OUTPUT_BYTES", "2048");
        assert_eq!(max_output_bytes(), 2048);
        remove_var("MAX_OUTPUT_BYTES");
    }

    #[test]
    fn allowwrite_roots_fail_closed_when_unset() {
        let _g = lock();
        remove_var("ALLOW_WRITE_DIR");
        remove_var("ALLOW_ROOT_DIR");
        assert_eq!(allowwrite_roots(), None);
        assert_eq!(allowwrite_root(), None);
    }

    #[test]
    fn allowwrite_falls_back_to_explicit_allow_root_dir() {
        let _g = lock();
        remove_var("ALLOW_WRITE_DIR");
        set_var("ALLOW_ROOT_DIR", "/a,/b");
        let roots = allowwrite_roots().unwrap();
        assert_eq!(roots, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
        remove_var("ALLOW_ROOT_DIR");
    }

    #[test]
    fn allowwrite_own_value_preferred_over_root_dir() {
        let _g = lock();
        set_var("ALLOW_WRITE_DIR", "/w");
        set_var("ALLOW_ROOT_DIR", "/a");
        let roots = allowwrite_roots().unwrap();
        assert_eq!(roots, vec![PathBuf::from("/w")]);
        remove_var("ALLOW_WRITE_DIR");
        remove_var("ALLOW_ROOT_DIR");
    }
}
