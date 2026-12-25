//! `DocxWriter` — renders a `DocumentSpec` to a `.docx` (WordprocessingML)
//! package using `docx-rs`.
//!
//! `docx-rs` lives **only** here (infrastructure); the domain/application
//! layers never import it. `docx-rs` XML-escapes run text, so generated
//! content is data-only (S18).

use crate::domain::document::DocumentKind;
use crate::domain::error::ExtractionError;
use crate::domain::write::{DocumentContent, DocumentSpec, DocumentWriter, WriteOptions};
use crate::infrastructure::error_map::map_write_error;

use super::catch_unwind_write;

use docx_rs::{Docx, Paragraph, Run};

/// Writes `DocumentSpec`s whose kind is `Docx` to `.docx` bytes.
pub struct DocxWriter;

impl DocumentWriter for DocxWriter {
    fn write(&self, spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError> {
        if spec.kind != DocumentKind::Docx {
            return Err(ExtractionError::Unsupported(spec.kind));
        }
        let content = match &spec.content {
            DocumentContent::Prose(text) => text,
            // docx_create only accepts prose content; other content shapes
            // are rejected.
            _ => return Err(ExtractionError::Unsupported(spec.kind)),
        };
        catch_unwind_write(|| render_docx(content, &spec.options))
    }
}

/// Render prose content + options into a `.docx` byte vector.
fn render_docx(text: &str, options: &WriteOptions) -> Result<Vec<u8>, ExtractionError> {
    let mut docx = Docx::new();
    if let Some(title) = &options.title {
        docx = docx.custom_property("title", title.clone());
    }
    if let Some(author) = &options.author {
        docx = docx.custom_property("author", author.clone());
    }
    // Split on newlines so line breaks become separate paragraphs.
    for line in text.split('\n') {
        docx = docx.add_paragraph(Paragraph::new().add_run(Run::new().add_text(line)));
    }
    let xml = docx.build();
    let mut cursor = std::io::Cursor::new(Vec::new());
    xml.pack(&mut cursor)
        .map_err(|e| map_write_error(format!("docx pack failed: {e}")))?;
    Ok(cursor.into_inner())
}
