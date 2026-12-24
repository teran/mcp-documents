//! `CreateDocumentUseCase` — generate document file bytes from a neutral
//! `DocumentSpec` by dispatching to the registered `DocumentWriter` for the
//! spec's kind.
//!
//! Synchronous and pure (fake-testable): it renders in-memory bytes only and
//! never touches the filesystem (persistence is an infrastructure concern).
//! The kind is validated at registration (fail fast) and at dispatch
//! (unwritable kinds → `Unsupported`), and the generated output is capped at
//! `MAX_OUTPUT_BYTES` → `ResourceLimit`.

use std::collections::HashMap;
use std::sync::Arc;

use crate::config::max_output_bytes;
use crate::domain::document::DocumentKind;
use crate::domain::error::ExtractionError;
use crate::domain::write::{DocumentSpec, DocumentWriter};

/// The set of kinds with a document writer (the writable set). Kinds outside
/// this set are rejected as `Unsupported`.
pub fn is_writable_kind(kind: DocumentKind) -> bool {
    matches!(
        kind,
        DocumentKind::Docx
            | DocumentKind::Xlsx
            | DocumentKind::Pptx
            | DocumentKind::Rtf
            | DocumentKind::Pdf
    )
}

/// Generates document bytes from a `DocumentSpec`.
#[derive(Clone)]
pub struct CreateDocumentUseCase {
    writers: HashMap<DocumentKind, Arc<dyn DocumentWriter>>,
    max_output_bytes: usize,
}

impl Default for CreateDocumentUseCase {
    fn default() -> Self {
        Self::new()
    }
}

impl CreateDocumentUseCase {
    /// Build the use case, reading `MAX_OUTPUT_BYTES` from env.
    pub fn new() -> Self {
        Self::with_max_output_bytes(max_output_bytes())
    }

    /// Build with an explicit output cap (used by tests to avoid env races).
    pub fn with_max_output_bytes(max_output_bytes: usize) -> Self {
        Self {
            writers: HashMap::new(),
            max_output_bytes,
        }
    }

    /// Register a writer for a kind, failing fast when the kind is not in the
    /// writable set.
    pub fn register(
        &mut self,
        kind: DocumentKind,
        writer: Arc<dyn DocumentWriter>,
    ) -> Result<(), ExtractionError> {
        if !is_writable_kind(kind) {
            return Err(ExtractionError::Unsupported(kind));
        }
        self.writers.insert(kind, writer);
        Ok(())
    }

    /// Render the spec to bytes via the registered writer for its kind.
    ///
    /// An unwritable kind (or one with no registered writer) is rejected as
    /// `Unsupported`; output larger than `MAX_OUTPUT_BYTES` is rejected as
    /// `ResourceLimit`.
    pub fn write(&self, spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError> {
        if !is_writable_kind(spec.kind) {
            return Err(ExtractionError::Unsupported(spec.kind));
        }
        let writer = self
            .writers
            .get(&spec.kind)
            .ok_or(ExtractionError::Unsupported(spec.kind))?;
        let bytes = writer.write(spec)?;
        if bytes.len() > self.max_output_bytes {
            return Err(ExtractionError::ResourceLimit(format!(
                "generated output is {} bytes, exceeding MAX_OUTPUT_BYTES={}",
                bytes.len(),
                self.max_output_bytes
            )));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::write::{DocumentContent, WriteOptions};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn spec(kind: DocumentKind) -> DocumentSpec {
        DocumentSpec {
            kind,
            content: DocumentContent::Prose("hello".into()),
            options: WriteOptions::default(),
        }
    }

    #[derive(Clone)]
    struct FakeWriter {
        bytes: Vec<u8>,
    }
    impl DocumentWriter for FakeWriter {
        fn write(&self, _spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError> {
            Ok(self.bytes.clone())
        }
    }

    #[derive(Clone)]
    struct ErrWriter(ExtractionError);
    impl DocumentWriter for ErrWriter {
        fn write(&self, _spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError> {
            Err(self.0.clone())
        }
    }

    #[derive(Clone)]
    struct CountingWriter {
        calls: Arc<AtomicUsize>,
    }
    impl DocumentWriter for CountingWriter {
        fn write(&self, _spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        }
    }

    #[test]
    fn happy_path_dispatches_to_writer() {
        let mut uc = CreateDocumentUseCase::with_max_output_bytes(100);
        uc.register(
            DocumentKind::Docx,
            Arc::new(FakeWriter {
                bytes: b"docx".to_vec(),
            }),
        )
        .unwrap();
        let spec = DocumentSpec {
            kind: DocumentKind::Docx,
            content: DocumentContent::Prose("hi".into()),
            options: WriteOptions {
                title: Some("T".into()),
                author: Some("A".into()),
            },
        };
        assert_eq!(uc.write(&spec).unwrap(), b"docx");
    }

    #[test]
    fn unwritable_kind_rejected_without_calling_writer() {
        let mut uc = CreateDocumentUseCase::with_max_output_bytes(100);
        let calls = Arc::new(AtomicUsize::new(0));
        let w = Arc::new(CountingWriter {
            calls: calls.clone(),
        });
        // Registration fails fast for an unwritable kind.
        assert!(matches!(
            uc.register(DocumentKind::Csv, w.clone()),
            Err(ExtractionError::Unsupported(DocumentKind::Csv))
        ));
        // Dispatch on an unwritable kind never calls the writer.
        let err = uc.write(&spec(DocumentKind::Csv)).unwrap_err();
        assert!(matches!(
            err,
            ExtractionError::Unsupported(DocumentKind::Csv)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn no_registered_writer_is_unsupported() {
        let uc = CreateDocumentUseCase::with_max_output_bytes(100);
        // Docx is writable but no writer registered -> Unsupported.
        let err = uc.write(&spec(DocumentKind::Docx)).unwrap_err();
        assert!(matches!(
            err,
            ExtractionError::Unsupported(DocumentKind::Docx)
        ));
    }

    #[test]
    fn dispatches_to_writer_per_kind() {
        let mut uc = CreateDocumentUseCase::with_max_output_bytes(100);
        uc.register(DocumentKind::Docx, Arc::new(FakeWriter { bytes: vec![1] }))
            .unwrap();
        uc.register(DocumentKind::Rtf, Arc::new(FakeWriter { bytes: vec![2] }))
            .unwrap();
        assert_eq!(uc.write(&spec(DocumentKind::Docx)).unwrap(), vec![1]);
        assert_eq!(uc.write(&spec(DocumentKind::Rtf)).unwrap(), vec![2]);
    }

    #[test]
    fn output_exact_cap_passes() {
        // Exactly MAX_OUTPUT_BYTES passes; only strictly-over is rejected.
        // Kills the `> -> >=` mutant on the output cap.
        let mut uc = CreateDocumentUseCase::with_max_output_bytes(3);
        uc.register(
            DocumentKind::Docx,
            Arc::new(FakeWriter {
                bytes: vec![1, 2, 3],
            }),
        )
        .unwrap();
        assert_eq!(uc.write(&spec(DocumentKind::Docx)).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn output_over_cap_is_resource_limit() {
        let mut uc = CreateDocumentUseCase::with_max_output_bytes(3);
        uc.register(
            DocumentKind::Docx,
            Arc::new(FakeWriter {
                bytes: vec![1, 2, 3, 4],
            }),
        )
        .unwrap();
        let err = uc.write(&spec(DocumentKind::Docx)).unwrap_err();
        assert!(matches!(err, ExtractionError::ResourceLimit(_)));
    }

    #[test]
    fn writer_error_passthrough() {
        let cases = [
            ExtractionError::Io("io".into()),
            ExtractionError::ResourceLimit("r".into()),
            ExtractionError::Malformed("m".into()),
        ];
        for e in cases {
            let mut uc = CreateDocumentUseCase::with_max_output_bytes(100);
            uc.register(DocumentKind::Docx, Arc::new(ErrWriter(e.clone())))
                .unwrap();
            assert_eq!(uc.write(&spec(DocumentKind::Docx)).unwrap_err(), e);
        }
    }

    #[test]
    fn writable_kind_set_is_stable() {
        // Literal assertions independent of the function so a mutant cannot
        // hide behind a self-referential check.
        for k in [
            DocumentKind::Docx,
            DocumentKind::Xlsx,
            DocumentKind::Pptx,
            DocumentKind::Rtf,
            DocumentKind::Pdf,
        ] {
            assert!(is_writable_kind(k), "{k:?} should be writable");
        }
        for k in [
            DocumentKind::Doc,
            DocumentKind::Xls,
            DocumentKind::Ppt,
            DocumentKind::Odt,
            DocumentKind::Ods,
            DocumentKind::Odp,
            DocumentKind::Epub,
            DocumentKind::Csv,
            DocumentKind::Unknown,
        ] {
            assert!(!is_writable_kind(k), "{k:?} should be unwritable");
        }
    }

    #[test]
    fn default_use_case_builds_from_env() {
        // Exercise the `Default` impl (reads MAX_OUTPUT_BYTES from env).
        let _g = crate::config::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let uc = CreateDocumentUseCase::default();
        let err = uc.write(&spec(DocumentKind::Docx)).unwrap_err();
        assert!(matches!(
            err,
            ExtractionError::Unsupported(DocumentKind::Docx)
        ));
    }

    #[test]
    fn counting_writer_is_dispatched_to() {
        // Exercise CountingWriter::write so the dispatch really calls it.
        let mut uc = CreateDocumentUseCase::with_max_output_bytes(100);
        let calls = Arc::new(AtomicUsize::new(0));
        uc.register(
            DocumentKind::Docx,
            Arc::new(CountingWriter {
                calls: calls.clone(),
            }),
        )
        .unwrap();
        assert_eq!(
            uc.write(&spec(DocumentKind::Docx)).unwrap(),
            Vec::<u8>::new()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
