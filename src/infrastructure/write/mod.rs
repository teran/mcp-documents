//! Document writer adapters. One adapter per writable format, implementing the
//! domain `DocumentWriter` port. All writers are wrapped in panic isolation
//! and their errors are mapped onto domain `ExtractionError`s — no writer
//! library reaches the domain or application layers.

pub mod docx;

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use crate::domain::document::DocumentKind;
use crate::domain::error::ExtractionError;
use crate::domain::write::DocumentWriter;

pub use docx::DocxWriter;

/// Register a [`DocumentWriter`] for a kind, or `None` when the format has no
/// writer implemented yet (Phase 0/1: only Docx).
pub fn make_writer(kind: DocumentKind) -> Option<Arc<dyn DocumentWriter>> {
    match kind {
        DocumentKind::Docx => Some(Arc::new(DocxWriter)),
        _ => None,
    }
}

/// Run a writer body under `catch_unwind`, translating any panic into
/// `ExtractionError::Write` so a misbehaving writer never aborts the process.
pub fn catch_unwind_write<F>(f: F) -> Result<Vec<u8>, ExtractionError>
where
    F: FnOnce() -> Result<Vec<u8>, ExtractionError>,
{
    match std::panic::catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => Err(ExtractionError::Write("document writer panicked".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_unwind_write_passthrough_success() {
        assert_eq!(
            catch_unwind_write(|| Ok(vec![1u8, 2, 3])).unwrap(),
            vec![1u8, 2, 3]
        );
    }

    #[test]
    fn catch_unwind_write_turns_panic_into_write_error() {
        let err = catch_unwind_write(|| -> Result<Vec<u8>, ExtractionError> {
            panic!("writer panicked")
        })
        .unwrap_err();
        assert!(matches!(err, ExtractionError::Write(_)));
    }
}
