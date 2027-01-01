//! MCP tool parameter types and result/error formatting helpers.
//!
//! Also centralizes source construction + validation (input-size limit and
//! `ALLOW_ROOT_DIR`), so every tool enforces the same constraints.

use rmcp::model::{CallToolResult, ContentBlock};

use crate::config::max_input_bytes;
use crate::domain::error::ExtractionError;
use crate::domain::result::Source;
use crate::infrastructure::validate_source;

/// Common `path` + optional base64 `bytes` fields shared by every tool.
macro_rules! source_params {
    ($(#[$meta:meta])* $name:ident { $($extra:tt)* }) => {
        $(#[$meta])*
        #[derive(Debug, rmcp::serde::Deserialize, rmcp::schemars::JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            /// Path to the document file.
            pub path: String,
            /// Optional base64-encoded document content (used when the client
            /// passes the file bytes to the model instead of a path). Takes
            /// precedence over `path` when present.
            #[serde(default)]
            #[schemars(description = "Optional base64-encoded document bytes")]
            pub bytes: Option<String>,
            $($extra)*
        }
    };
}

source_params! {
    /// Parameters for `classify_document`.
    ClassifyParams {}
}

source_params! {
    /// Parameters for `pdf_info`.
    PdfInfoParams {}
}

source_params! {
    /// Parameters for `pdf_extract_markdown` (0-based page range, end exclusive).
    PdfExtractParams {
        /// First page (0-based) to include. Defaults to the first page.
        #[serde(default)]
        pub page_from: Option<usize>,
        /// Page after the last one (0-based, exclusive) to include. Defaults to
        /// the page after the last page.
        #[serde(default)]
        pub page_to: Option<usize>,
    }
}

source_params! {
    /// Parameters for `doc_info` / `docx_info` / `rtf_info`.
    TextInfoParams {}
}

source_params! {
    /// Parameters for `doc_extract_markdown` / `docx_extract_markdown` /
    /// `rtf_extract_markdown` (0-based word range, end exclusive).
    TextExtractParams {
        /// First word (0-based) to include. Defaults to the first word.
        #[serde(default)]
        pub word_from: Option<usize>,
        /// Word after the last one (0-based, exclusive) to include. Defaults to
        /// the word after the last word.
        #[serde(default)]
        pub word_to: Option<usize>,
    }
}

source_params! {
    /// Parameters for `xls_info` / `xlsx_info`.
    SpreadsheetInfoParams {}
}

source_params! {
    /// Parameters for `xls_extract_markdown` / `xlsx_extract_markdown`.
    SpreadsheetExtractParams {
        /// Sheet name to extract. Defaults to the first sheet.
        #[serde(default)]
        pub sheet: Option<String>,
        /// First row (0-based) to include. Defaults to the first row.
        #[serde(default)]
        pub row_from: Option<usize>,
        /// Row after the last one (0-based, exclusive) to include. Defaults to
        /// the row after the last row.
        #[serde(default)]
        pub row_to: Option<usize>,
    }
}

source_params! {
    /// Parameters for `ppt_info` / `pptx_info`.
    PresentationInfoParams {}
}

source_params! {
    /// Parameters for `ppt_extract_markdown` / `pptx_extract_markdown`
    /// (0-based slide range, end exclusive).
    PresentationExtractParams {
        /// First slide (0-based) to include. Defaults to the first slide.
        #[serde(default)]
        pub slide_from: Option<usize>,
        /// Slide after the last one (0-based, exclusive) to include. Defaults to
        /// the slide after the last slide.
        #[serde(default)]
        pub slide_to: Option<usize>,
    }
}

source_params! {
    /// Parameters for `csv_info`.
    CsvInfoParams {}
}

source_params! {
    /// Parameters for `csv_extract_markdown` (0-based row range over data rows,
    /// end exclusive; the header row is always shown).
    CsvExtractParams {
        /// First data row (0-based) to include. Defaults to the first data row.
        #[serde(default)]
        pub row_from: Option<usize>,
        /// Data row after the last one (0-based, exclusive) to include. Defaults
        /// to the row after the last data row.
        #[serde(default)]
        pub row_to: Option<usize>,
    }
}

/// Common params for the `*_create` tools: destination `path` (within
/// `ALLOW_WRITE_DIR`), the content, optional title/author metadata and an
/// `overwrite` flag.
macro_rules! create_params {
    ($(#[$meta:meta])* $name:ident { $($extra:tt)* }) => {
        $(#[$meta])*
        #[derive(Debug, rmcp::serde::Deserialize, rmcp::schemars::JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            /// Destination path within ALLOW_WRITE_DIR.
            pub path: String,
            /// Content to generate (Markdown prose for docx_create).
            pub content: String,
            /// Optional document title metadata.
            #[serde(default)]
            #[schemars(description = "Optional document title")]
            pub title: Option<String>,
            /// Optional document author metadata.
            #[serde(default)]
            #[schemars(description = "Optional document author")]
            pub author: Option<String>,
            /// Whether to overwrite an existing destination file. Defaults to
            /// false (an existing file is never replaced without this).
            #[serde(default)]
            #[schemars(description = "Overwrite an existing file (default false)")]
            pub overwrite: bool,
            $($extra)*
        }
    };
}

create_params! {
    /// Parameters for `docx_create`.
    DocxCreateParams {}
}

/// Build a [`Source`] from the tool params: prefer base64 `bytes` if present
/// (decoding them), otherwise fall back to the file `path`.
///
/// Applies `MAX_INPUT_BYTES` **before** base64 decode (via a decoded-size
/// estimate) and `ALLOW_ROOT_DIR` validation + canonicalization for paths.
pub fn source_from_params(path: &str, bytes: Option<&str>) -> Result<Source, ExtractionError> {
    let source = match bytes {
        Some(b64) => {
            let trimmed = b64.trim();
            // Pre-decode guard: 4 base64 chars -> up to 3 bytes. Prevent a
            // giant decode allocation before we even decode.
            if (trimmed.len() / 4) * 3 > max_input_bytes() {
                return Err(ExtractionError::ResourceLimit(format!(
                    "base64 input decodes to more than MAX_INPUT_BYTES={}",
                    max_input_bytes()
                )));
            }
            use base64::Engine as _;
            let data = base64::engine::general_purpose::STANDARD
                .decode(trimmed)
                .map_err(|e| ExtractionError::Malformed(format!("invalid base64 bytes: {e}")))?;
            Source::Bytes(data)
        }
        None => Source::Path(crate::config::expand_tilde(path)),
    };
    // Validate the input size and (for paths) ALLOW_ROOT_DIR; canonicalize paths.
    validate_source(&source)
}

/// Format a successful tool result from plain text.
pub fn text_result(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text.into())])
}

/// Format a JSON-serializable payload as a successful tool result.
///
/// The value travels over the MCP-native structured transport (S15/N49): it is
/// placed in `structuredContent` and a pretty-printed text copy is kept in
/// `content` for clients that only consume text content (and for readability).
pub fn json_result(value: impl serde::Serialize) -> CallToolResult {
    let value = rmcp::serde_json::to_value(&value).unwrap_or_else(|_| rmcp::serde_json::json!({}));
    let text = rmcp::serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    result.structured_content = Some(value);
    result
}

/// Turn a domain [`ExtractionError`] into a **tool-level** error result (the
/// caller sees a readable message). Bad *document data* belongs here, as
/// opposed to a protocol error for malformed invocations.
pub fn tool_error(e: &ExtractionError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!("{e}"))])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ENV_LOCK;
    use crate::domain::document::DocumentKind;

    #[test]
    fn text_result_is_success() {
        let r = text_result("hello");
        assert_eq!(r.is_error, Some(false));
        assert_eq!(r.content.len(), 1);
    }

    #[test]
    fn json_result_serializes() {
        let r = json_result(rmcp::serde_json::json!({"a": 1}));
        assert_eq!(r.is_error, Some(false));
        assert!(r.content[0].as_text().is_some());
    }

    #[test]
    fn json_result_populates_structured_content() {
        // S15/N49: structured data travels on the native structuredContent
        // transport, not just as an opaque text string.
        let value = rmcp::serde_json::json!({"kind": "docx", "word_count": 3});
        let r = json_result(value.clone());
        let sc = r
            .structured_content
            .as_ref()
            .expect("structured_content set");
        assert_eq!(
            sc, &value,
            "structured_content must carry the full JSON value"
        );
        // The pretty-printed text block is retained for text-only clients.
        let text = r.content[0].as_text().unwrap().text.clone();
        assert!(
            text.contains("\"kind\": \"docx\""),
            "pretty text kept: {text}"
        );
    }

    #[test]
    fn tool_error_is_error_result() {
        let r = tool_error(&ExtractionError::Unsupported(DocumentKind::Pdf));
        assert_eq!(r.is_error, Some(true));
    }

    #[test]
    fn source_from_params_decodes_base64_bytes() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s = source_from_params("/tmp/x.pdf", Some("JVBERi0xLjQgdGVzdA==")).unwrap();
        match s {
            Source::Bytes(data) => assert_eq!(data, b"%PDF-1.4 test"),
            _ => panic!("expected Bytes"),
        }
    }

    #[test]
    fn source_from_params_invalid_base64_is_malformed() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let e = source_from_params("/tmp/x.pdf", Some("!!!not-base64!!!")).unwrap_err();
        assert!(matches!(e, ExtractionError::Malformed(_)));
    }

    #[test]
    fn source_from_params_enforces_size_before_decode() {
        use base64::Engine as _;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::set_var("MAX_INPUT_BYTES", "10") };
        // base64 of >10 bytes decoded.
        let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 100]);
        let err = source_from_params("/tmp/x.pdf", Some(&big)).unwrap_err();
        unsafe { std::env::remove_var("MAX_INPUT_BYTES") };
        assert!(matches!(err, ExtractionError::ResourceLimit(_)));
    }

    #[test]
    fn source_from_params_validates_missing_path() {
        let err = source_from_params("/definitely/missing/x.pdf", None).unwrap_err();
        assert!(matches!(err, ExtractionError::Io(_)));
    }

    #[test]
    fn source_from_params_exact_limit_passes() {
        use base64::Engine as _;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // A payload that decodes to exactly MAX_INPUT_BYTES must pass the
        // pre-decode estimate `(len/4)*3 > max` (9 > 9 is false). Kills the
        // `>` -> `>=` / `==` mutants on the base64 size estimate.
        let payload = vec![7u8; 9]; // 9 bytes, multiple of 3
        let b64 = base64::engine::general_purpose::STANDARD.encode(&payload);
        unsafe { std::env::set_var("MAX_INPUT_BYTES", "9") };
        let s = source_from_params("/tmp/x.pdf", Some(&b64)).unwrap();
        unsafe { std::env::remove_var("MAX_INPUT_BYTES") };
        match s {
            Source::Bytes(data) => assert_eq!(data, payload),
            _ => panic!("expected Bytes"),
        }
    }

    #[test]
    fn docx_create_params_reject_wrong_content_shape() {
        // A malformed invocation — `content` sent as a non-string — is rejected
        // at the schema layer, i.e. a protocol error (rmcp refuses to
        // deserialize before the handler runs).
        let err = rmcp::serde_json::from_str::<DocxCreateParams>(r#"{"path":"x","content":123}"#);
        assert!(err.is_err());

        // Overwrite defaults to false when omitted.
        let ok: DocxCreateParams =
            rmcp::serde_json::from_str(r#"{"path":"x","content":"hi"}"#).unwrap();
        assert!(!ok.overwrite);
    }

    #[test]
    fn params_reject_unknown_fields() {
        // F7: `deny_unknown_fields` — an unknown field on any param struct is a
        // deserialization error (protocol-level), while valid params still work.
        let err = rmcp::serde_json::from_str::<DocxCreateParams>(
            r#"{"path":"x","content":"hi","bogus":1}"#,
        );
        assert!(
            err.is_err(),
            "docx_create params must reject unknown fields"
        );

        let err = rmcp::serde_json::from_str::<PdfInfoParams>(r#"{"path":"x","bogus":1}"#);
        assert!(err.is_err(), "source params must reject unknown fields");

        // Valid params still deserialize for both macro families.
        let ok: DocxCreateParams =
            rmcp::serde_json::from_str(r#"{"path":"x","content":"hi"}"#).unwrap();
        assert!(!ok.overwrite);
        let ok: PdfInfoParams = rmcp::serde_json::from_str(r#"{"path":"x"}"#).unwrap();
        assert_eq!(ok.path, "x");
    }

    #[test]
    fn every_param_struct_rejects_unknown_fields() {
        // F7: every `source_params!` / `create_params!` struct carries
        // `deny_unknown_fields`; an unknown key is a protocol-level
        // deserialization error for EACH generated struct (not just the two
        // sampled above), while valid minimal params still deserialize.
        let src = r#"{"path":"x","bogus":1}"#;
        assert!(
            rmcp::serde_json::from_str::<ClassifyParams>(src).is_err(),
            "ClassifyParams must reject unknown fields"
        );
        assert!(rmcp::serde_json::from_str::<PdfInfoParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<PdfExtractParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<TextInfoParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<TextExtractParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<SpreadsheetInfoParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<SpreadsheetExtractParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<PresentationInfoParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<PresentationExtractParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<CsvInfoParams>(src).is_err());
        assert!(rmcp::serde_json::from_str::<CsvExtractParams>(src).is_err());
        let create = r#"{"path":"x","content":"hi","bogus":1}"#;
        assert!(rmcp::serde_json::from_str::<DocxCreateParams>(create).is_err());

        // Valid minimal params still deserialize for a spread of the families.
        assert!(rmcp::serde_json::from_str::<CsvExtractParams>(r#"{"path":"x"}"#).is_ok());
        assert!(rmcp::serde_json::from_str::<SpreadsheetExtractParams>(r#"{"path":"x"}"#).is_ok());
    }
}
