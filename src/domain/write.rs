//! Document creation (write) domain types: the neutral content spec, write
//! options, and the `DocumentWriter` port.
//!
//! This layer is **library-agnostic** — no writer crate (e.g. `docx-rs`) is
//! referenced here; adapters in `infrastructure/write/` implement the port.

use crate::domain::document::DocumentKind;
use crate::domain::error::ExtractionError;

/// The full specification for generating a document of a given kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSpec {
    /// The kind of document to generate (from the writable set).
    pub kind: DocumentKind,
    /// The neutral, format-agnostic content to render.
    pub content: DocumentContent,
    /// Write-time metadata (title / author).
    pub options: WriteOptions,
}

/// Neutral content carried by a [`DocumentSpec`], rendered by each format
/// adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentContent {
    /// Prose / Markdown text (docx / rtf / pdf).
    Prose(String),
    /// A structured table (xlsx): a header plus data rows.
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// Slides, one title/bullet block per entry (pptx).
    Slides(Vec<String>),
}

/// Write-time metadata applied to the generated document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WriteOptions {
    /// Optional document title.
    pub title: Option<String>,
    /// Optional document author.
    pub author: Option<String>,
}

/// Pure in-memory render of a [`DocumentSpec`] to file bytes. No filesystem
/// access. Implemented by infrastructure adapters (one per writable format).
pub trait DocumentWriter: Send + Sync {
    /// Render the spec to the file's bytes, or a domain [`ExtractionError`].
    fn write(&self, spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError>;
}
