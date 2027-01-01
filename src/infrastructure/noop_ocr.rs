//! OCR-availability adapters and the shared degradation/atomic-write seams.
//!
//! This module is compiled in **both** builds (with and without `ocr-native`).
//! It provides:
//!
//! - [`NoopOcrProvider`] — the disabled-OCR adapter used when the `ocr-native`
//!   feature is off. It satisfies the `OcrProvider` port so the pipeline
//!   compiles and behaves correctly without a real OCR engine: any OCR request
//!   fails explicitly with `ExtractionError::OcrUnavailable` rather than
//!   silently returning empty content.
//! - [`UnavailableOcrProvider`] — a degraded provider reporting OCR as
//!   unavailable with a reason, returned by [`degrade_ocr`] when engine
//!   initialization fails.
//! - [`degrade_ocr`] — the shared seam that makes OCR initialization
//!   **non-fatal**: a failing factory degrades to an unavailable provider
//!   instead of aborting startup.
//! - [`write_file_atomic`] — the shared atomic (temp + rename) file write used
//!   to materialize tessdata into the cache dir without exposing readers to a
//!   partially-written file (fixes the ocr-native startup race).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::domain::error::ExtractionError;
use crate::domain::ports::OcrProvider;
use crate::domain::result::PageBitmap;

/// Monotonic counter used to uniquify temp file names within this process.
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A stub OCR provider that always reports OCR as unavailable.
#[derive(Debug, Default)]
pub struct NoopOcrProvider {}

impl NoopOcrProvider {
    /// Create the stub provider.
    pub fn new() -> Self {
        Self {}
    }
}

impl OcrProvider for NoopOcrProvider {
    fn ocr_page(&self, _bitmap: &PageBitmap) -> Result<String, ExtractionError> {
        Err(ExtractionError::OcrUnavailable(
            "OCR is not compiled in (build with --features ocr-native)".into(),
        ))
    }
}

/// A degraded OCR provider that reports OCR as unavailable with a reason.
///
/// Returned by [`degrade_ocr`] when OCR engine initialization fails, so a
/// broken engine degrades to "OCR unavailable" instead of aborting startup.
#[derive(Debug)]
pub struct UnavailableOcrProvider {
    reason: String,
}

impl UnavailableOcrProvider {
    /// Create the degraded provider with a human-readable reason.
    pub fn new(reason: String) -> Self {
        Self { reason }
    }
}

impl OcrProvider for UnavailableOcrProvider {
    fn ocr_page(&self, _bitmap: &PageBitmap) -> Result<String, ExtractionError> {
        Err(ExtractionError::OcrUnavailable(self.reason.clone()))
    }
}

/// Build an `Arc<dyn OcrProvider>` for wiring/composition when OCR is off.
pub fn make_ocr() -> Arc<dyn OcrProvider> {
    Arc::new(NoopOcrProvider::new())
}

/// Run a provider factory, degrading to an OCR-unavailable provider on failure.
///
/// This is the shared seam that makes OCR initialization **non-fatal**. If the
/// factory returns an error (e.g. the tesseract engine cannot initialize), we
/// log a warning and return a provider that reports `ExtractionError::
/// OcrUnavailable` rather than propagating the error and aborting startup.
pub fn degrade_ocr<F>(factory: F) -> Arc<dyn OcrProvider>
where
    F: FnOnce() -> Result<Arc<dyn OcrProvider>, ExtractionError>,
{
    match factory() {
        Ok(provider) => provider,
        Err(e) => {
            tracing::warn!("OCR unavailable; continuing without OCR: {e}");
            Arc::new(UnavailableOcrProvider::new(format!(
                "OCR engine failed to initialize: {e}"
            )))
        }
    }
}

/// Write `bytes` to `dir/name` atomically (temp file + rename).
///
/// Fast path / self-healing: if `dir/name` already exists with size ==
/// `bytes.len()`, return `Ok(())` without rewriting. Otherwise write the bytes
/// to a unique temp file in `dir` (`.name.tmp-{pid}-{counter}`) and `rename` it
/// into place. On rename failure, clean up the temp and, if a correct-size file
/// is now present (a racing process placed it after our fast-path check), treat
/// it as success; otherwise return `ExtractionError::Io`.
pub fn write_file_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), ExtractionError> {
    let path = dir.join(name);

    // Fast path: file present with the exact target size -> keep it (no rewrite).
    if std::fs::metadata(&path).map(|m| m.len()).ok() == Some(bytes.len() as u64) {
        return Ok(());
    }

    let tmp_name = format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let tmp_path = dir.join(&tmp_name);

    if let Err(e) = std::fs::write(&tmp_path, bytes)
        .map_err(|e| ExtractionError::Io(format!("write {tmp_name}: {e}")))
    {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    match std::fs::rename(&tmp_path, &path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            // A racing process may have placed a correct-size file after our
            // fast-path check; treat that as success.
            if std::fs::metadata(&path).map(|m| m.len()).ok() == Some(bytes.len() as u64) {
                return Ok(());
            }
            Err(ExtractionError::Io(format!(
                "rename {tmp_name} -> {name}: {e}"
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    /// A unique scratch dir for a test, removed after the test.
    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "noop-ocr-test-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn noop_returns_ocr_unavailable() {
        let p = NoopOcrProvider::new();
        let bmp = PageBitmap::new(1, 1, 1, vec![0]).unwrap();
        let err = p.ocr_page(&bmp).unwrap_err();
        assert!(matches!(err, ExtractionError::OcrUnavailable(_)));
    }

    #[test]
    fn make_ocr_builds_noop_provider() {
        let ocr = make_ocr();
        let bmp = PageBitmap::new(2, 2, 1, vec![0; 4]).unwrap();
        let err = ocr.ocr_page(&bmp).unwrap_err();
        assert!(matches!(err, ExtractionError::OcrUnavailable(_)));
    }

    #[test]
    fn unavailable_provider_reports_ocr_unavailable() {
        let p = UnavailableOcrProvider::new("boom".into());
        let bmp = PageBitmap::new(1, 1, 1, vec![0]).unwrap();
        match p.ocr_page(&bmp).unwrap_err() {
            ExtractionError::OcrUnavailable(msg) => assert_eq!(msg, "boom"),
            other => panic!("expected OcrUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn degrade_ocr_on_failure_returns_unavailable_provider() {
        // Regression test: OCR init failure must NOT abort — it degrades to an
        // OCR-unavailable provider.
        let provider = degrade_ocr(|| Err(ExtractionError::Internal("x".into())));
        let bmp = PageBitmap::new(1, 1, 1, vec![0]).unwrap();
        match provider.ocr_page(&bmp).unwrap_err() {
            ExtractionError::OcrUnavailable(msg) => {
                assert!(
                    msg.contains("OCR engine failed to initialize"),
                    "got: {msg}"
                )
            }
            other => panic!("expected OcrUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn degrade_ocr_on_success_returns_underlying_provider() {
        // On Ok the underlying provider is returned untouched (not degraded) —
        // distinguishable by its error message (no "failed to initialize").
        let provider = degrade_ocr(|| Ok(make_ocr()));
        let bmp = PageBitmap::new(2, 2, 1, vec![0; 4]).unwrap();
        match provider.ocr_page(&bmp).unwrap_err() {
            ExtractionError::OcrUnavailable(msg) => {
                assert!(
                    !msg.contains("failed to initialize"),
                    "should not degrade: {msg}"
                )
            }
            other => panic!("expected OcrUnavailable, got {other:?}"),
        }
    }

    // --- write_file_atomic ---

    #[test]
    fn write_file_atomic_writes_correct_bytes() {
        let dir = test_dir("write");
        write_file_atomic(&dir, "f.bin", b"hello").unwrap();
        let path = dir.join("f.bin");
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_file_atomic_skips_present_correct_size() {
        let dir = test_dir("skip");
        let path = dir.join("f.bin");
        std::fs::write(&path, b"hello").unwrap();
        let past = SystemTime::now() - std::time::Duration::from_secs(3600);
        {
            let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.set_modified(past).unwrap();
        }
        write_file_atomic(&dir, "f.bin", b"hello").unwrap();
        // Fast path: mtime unchanged (no rewrite).
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), past);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_file_atomic_rewrites_mismatched_size() {
        let dir = test_dir("rewrite");
        let path = dir.join("f.bin");
        std::fs::write(&path, b"SENTINEL").unwrap(); // wrong size (torn write repair)
        write_file_atomic(&dir, "f.bin", b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_file_atomic_concurrent_writers_are_safe() {
        let dir = test_dir("concurrent");
        let bytes = b"same-bytes-12345".to_vec();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let dir = dir.clone();
                let bytes = bytes.clone();
                std::thread::spawn(move || write_file_atomic(&dir, "f.bin", &bytes))
            })
            .collect();
        for h in handles {
            h.join().unwrap().unwrap();
        }
        let path = dir.join("f.bin");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
