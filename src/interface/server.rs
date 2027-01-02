//! The MCP server: a `rmcp`-based tool router wrapping the application use
//! cases, plus the stdio entrypoint.
//!
//! Tool surface is per-format: `<input_format>_<action>` where action is `info`
//! or `extract_markdown`, plus the single generic `classify_document`. Markdown
//! is the only output; there are no plain-text tools.

use std::ops::Range;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ErrorData, Implementation, ListResourcesResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, tool, tool_handler, tool_router};

use crate::application::{
    ClassifyDocumentUseCase, CreateDocumentUseCase, CsvUseCase, PdfUseCase, PresentationUseCase,
    SpreadsheetUseCase, TextDocUseCase,
};
use crate::domain::document::DocumentKind;
use crate::domain::error::ExtractionError;
use crate::domain::write::{DocumentContent, DocumentSpec, WriteOptions};
use crate::infrastructure::file_writer::write_bytes_atomic;

use super::tools::{
    ClassifyParams, CsvExtractParams, CsvInfoParams, DocxCreateParams, PdfExtractParams,
    PdfInfoParams, PresentationExtractParams, PresentationInfoParams, SpreadsheetExtractParams,
    SpreadsheetInfoParams, TextExtractParams, TextInfoParams, json_result, source_from_params,
    text_result, tool_error,
};

/// The MCP server exposing document tools over stdio.
#[derive(Clone)]
pub struct DocumentsServer {
    classify: ClassifyDocumentUseCase,
    pdf: PdfUseCase,
    text_doc: TextDocUseCase,
    spreadsheet: SpreadsheetUseCase,
    presentation: PresentationUseCase,
    csv: CsvUseCase,
    create: CreateDocumentUseCase,
    tool_router: ToolRouter<Self>,
}

impl DocumentsServer {
    /// Build the server around its use cases.
    pub fn new(
        classify: ClassifyDocumentUseCase,
        pdf: PdfUseCase,
        text_doc: TextDocUseCase,
        spreadsheet: SpreadsheetUseCase,
        presentation: PresentationUseCase,
        csv: CsvUseCase,
        create: CreateDocumentUseCase,
    ) -> Self {
        Self {
            classify,
            pdf,
            text_doc,
            spreadsheet,
            presentation,
            csv,
            create,
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_router(router = tool_router)]
impl DocumentsServer {
    // ------------------------------------------------------------------
    // classify_document (the ONLY generic classifier)
    // ------------------------------------------------------------------

    /// Detect the format/kind of an unknown file (path or bytes). For a PDF
    /// also returns the PDF type (TextBased/Scanned/ImageBased/Mixed) and the
    /// pages needing OCR.
    #[tool(
        description = "Classify any supported document, returning its kind and (for PDFs) the PDF type and pages needing OCR. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; the tool never modifies its environment. See `docs://tools`.",
        annotations(
            title = "Classify document",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn classify_document(
        &self,
        Parameters(params): Parameters<ClassifyParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("classify_document", args, || async move {
            let source = match source_from_params(&params.path, params.bytes.as_deref()) {
                Ok(s) => s,
                Err(e) => return Ok(tool_error(&e)),
            };
            match self.classify.classify(&source) {
                Ok(c) => Ok(json_result(rmcp::serde_json::json!({
                    "kind": c.kind.as_str(),
                    "pdf_type": c.pdf_type.map(|t| t.as_str()),
                    "pages_needing_ocr": c.pages_needing_ocr
                        .iter()
                        .map(|p| rmcp::serde_json::json!({
                            "page_index": p.page_index,
                            "needs_ocr": p.needs_ocr,
                            "confidence": p.confidence,
                        }))
                        .collect::<Vec<_>>(),
                }))),
                Err(e) => Ok(tool_error(&e)),
            }
        })
        .await
    }

    // ------------------------------------------------------------------
    // PDF
    // ------------------------------------------------------------------

    /// PDF metadata: page count, PDF type (TextBased/Scanned/ImageBased/Mixed)
    /// and which pages need OCR.
    #[tool(
        description = "PDF metadata: page count, PDF type, and pages needing OCR. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = "PDF metadata",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn pdf_info(
        &self,
        Parameters(params): Parameters<PdfInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("pdf_info", args, || async move {
            let source = match source_from_params(&params.path, params.bytes.as_deref()) {
                Ok(s) => s,
                Err(e) => return Ok(tool_error(&e)),
            };
            match self.pdf.info(&source) {
                Ok(info) => Ok(json_result(rmcp::serde_json::json!({
                    "kind": "pdf",
                    "page_count": info.page_count,
                    "pdf_type": info.pdf_type.as_str(),
                    "pages_needing_ocr": info.pages_needing_ocr
                        .iter()
                        .map(|p| rmcp::serde_json::json!({
                            "page_index": p.page_index,
                            "needs_ocr": p.needs_ocr,
                        }))
                        .collect::<Vec<_>>(),
                }))),
                Err(e) => Ok(tool_error(&e)),
            }
        })
        .await
    }

    /// Extract a PDF as Markdown. Scanned pages are OCR'd; the optional
    /// `page_from`/`page_to` (0-based, end-exclusive) selects a page range.
    #[tool(
        description = "Extract a PDF to Markdown (OCR for scanned pages); optional 0-based page_from/page_to range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract PDF as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn pdf_extract_markdown(
        &self,
        Parameters(params): Parameters<PdfExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("pdf_extract_markdown", args, || async move {
            let source = match source_from_params(&params.path, params.bytes.as_deref()) {
                Ok(s) => s,
                Err(e) => return Ok(tool_error(&e)),
            };
            let range = to_range(params.page_from, params.page_to);
            match self.pdf.extract_markdown(&source, range).await {
                Ok(result) => Ok(text_result(result.markdown)),
                Err(e) => Ok(tool_error(&e)),
            }
        })
        .await
    }

    // ------------------------------------------------------------------
    // Word-processor formats (doc / docx / rtf) — word & char counts
    // ------------------------------------------------------------------

    /// Word count and character count for a legacy binary `.doc`.
    #[tool(
        description = "Word and character counts for a .doc document. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = ".doc word counts",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn doc_info(
        &self,
        Parameters(params): Parameters<TextInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("doc_info", args, || async move {
            self.text_info(&params, DocumentKind::Doc).await
        })
        .await
    }

    /// Extract a `.doc` as Markdown; optional `word_from`/`word_to` (0-based,
    /// end-exclusive) selects a word range.
    #[tool(
        description = "Extract a .doc to Markdown; optional 0-based word_from/word_to word range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract .doc as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn doc_extract_markdown(
        &self,
        Parameters(params): Parameters<TextExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("doc_extract_markdown", args, || async move {
            self.text_extract(&params, DocumentKind::Doc).await
        })
        .await
    }

    /// Word count and character count for a `.docx`.
    #[tool(
        description = "Word and character counts for a .docx document. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = ".docx word counts",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn docx_info(
        &self,
        Parameters(params): Parameters<TextInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("docx_info", args, || async move {
            self.text_info(&params, DocumentKind::Docx).await
        })
        .await
    }

    /// Extract a `.docx` as Markdown; optional `word_from`/`word_to` (0-based,
    /// end-exclusive) selects a word range.
    #[tool(
        description = "Extract a .docx to Markdown; optional 0-based word_from/word_to word range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract .docx as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn docx_extract_markdown(
        &self,
        Parameters(params): Parameters<TextExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("docx_extract_markdown", args, || async move {
            self.text_extract(&params, DocumentKind::Docx).await
        })
        .await
    }

    /// Word count and character count for an RTF document.
    #[tool(
        description = "Word and character counts for an RTF document. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = "RTF word counts",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn rtf_info(
        &self,
        Parameters(params): Parameters<TextInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("rtf_info", args, || async move {
            self.text_info(&params, DocumentKind::Rtf).await
        })
        .await
    }

    /// Extract an RTF document as Markdown; optional `word_from`/`word_to`
    /// (0-based, end-exclusive) selects a word range.
    #[tool(
        description = "Extract an RTF document to Markdown; optional 0-based word_from/word_to word range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract RTF as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn rtf_extract_markdown(
        &self,
        Parameters(params): Parameters<TextExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("rtf_extract_markdown", args, || async move {
            self.text_extract(&params, DocumentKind::Rtf).await
        })
        .await
    }

    // ------------------------------------------------------------------
    // Spreadsheets (xls / xlsx) — sheets + rows
    // ------------------------------------------------------------------

    /// List the sheets (with row/col counts) of a legacy binary `.xls`.
    #[tool(
        description = "List the sheets of a .xls workbook. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = ".xls sheet list",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn xls_info(
        &self,
        Parameters(params): Parameters<SpreadsheetInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("xls_info", args, || async move {
            self.spreadsheet_info(&params, DocumentKind::Xls).await
        })
        .await
    }

    /// Extract a `.xls` sheet as a Markdown table; optional `sheet` name and
    /// `row_from`/`row_to` (0-based, end-exclusive) row range.
    #[tool(
        description = "Extract a .xls sheet as a Markdown table; optional sheet name and 0-based row_from/row_to range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract .xls sheet as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn xls_extract_markdown(
        &self,
        Parameters(params): Parameters<SpreadsheetExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("xls_extract_markdown", args, || async move {
            self.spreadsheet_extract(&params, DocumentKind::Xls).await
        })
        .await
    }

    /// List the sheets (with row/col counts) of a `.xlsx` workbook.
    #[tool(
        description = "List the sheets of a .xlsx workbook. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = ".xlsx sheet list",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn xlsx_info(
        &self,
        Parameters(params): Parameters<SpreadsheetInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("xlsx_info", args, || async move {
            self.spreadsheet_info(&params, DocumentKind::Xlsx).await
        })
        .await
    }

    /// Extract a `.xlsx` sheet as a Markdown table; optional `sheet` name and
    /// `row_from`/`row_to` (0-based, end-exclusive) row range.
    #[tool(
        description = "Extract a .xlsx sheet as a Markdown table; optional sheet name and 0-based row_from/row_to range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract .xlsx sheet as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn xlsx_extract_markdown(
        &self,
        Parameters(params): Parameters<SpreadsheetExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("xlsx_extract_markdown", args, || async move {
            self.spreadsheet_extract(&params, DocumentKind::Xlsx).await
        })
        .await
    }

    // ------------------------------------------------------------------
    // Presentations (ppt / pptx) — slides
    // ------------------------------------------------------------------

    /// Slide count for a legacy binary `.ppt` (whole-document unit; no range).
    #[tool(
        description = "Slide count for a .ppt presentation (legacy; whole-document unit). Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = ".ppt slide count",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn ppt_info(
        &self,
        Parameters(params): Parameters<PresentationInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("ppt_info", args, || async move {
            self.presentation_info(&params, DocumentKind::Ppt).await
        })
        .await
    }

    /// Extract a `.ppt` as Markdown (whole document; `slide_from`/`slide_to`
    /// are not supported for legacy binary `.ppt`).
    #[tool(
        description = "Extract a .ppt to Markdown (whole document; no slide range for legacy binary .ppt). Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract .ppt as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn ppt_extract_markdown(
        &self,
        Parameters(params): Parameters<PresentationExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("ppt_extract_markdown", args, || async move {
            self.presentation_extract(&params, DocumentKind::Ppt).await
        })
        .await
    }

    /// Slide count for a `.pptx` presentation.
    #[tool(
        description = "Slide count for a .pptx presentation. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = ".pptx slide count",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn pptx_info(
        &self,
        Parameters(params): Parameters<PresentationInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("pptx_info", args, || async move {
            self.presentation_info(&params, DocumentKind::Pptx).await
        })
        .await
    }

    /// Extract a `.pptx` as Markdown; optional `slide_from`/`slide_to`
    /// (0-based, end-exclusive) selects a slide range.
    #[tool(
        description = "Extract a .pptx to Markdown; optional 0-based slide_from/slide_to slide range. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract .pptx as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn pptx_extract_markdown(
        &self,
        Parameters(params): Parameters<PresentationExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("pptx_extract_markdown", args, || async move {
            self.presentation_extract(&params, DocumentKind::Pptx).await
        })
        .await
    }

    // ------------------------------------------------------------------
    // CSV (streaming)
    // ------------------------------------------------------------------

    /// CSV metadata in a single streaming pass: total rows, column count and
    /// header.
    #[tool(
        description = "CSV metadata: total rows, column count, header (streaming). Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; no side effects. See `docs://tools`.",
        annotations(
            title = "CSV metadata",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn csv_info(
        &self,
        Parameters(params): Parameters<CsvInfoParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("csv_info", args, || async move {
            let source = match source_from_params(&params.path, params.bytes.as_deref()) {
                Ok(s) => s,
                Err(e) => return Ok(tool_error(&e)),
            };
            match self.csv.info(&source) {
                Ok(info) => Ok(json_result(rmcp::serde_json::json!({
                    "kind": "csv",
                    "row_count": info.row_count,
                    "column_count": info.column_count,
                    "header": info.header,
                }))),
                Err(e) => Ok(tool_error(&e)),
            }
        })
        .await
    }

    /// Extract a CSV as a Markdown table (streaming); optional
    /// `row_from`/`row_to` (0-based over data rows, end-exclusive) selects a
    /// row range. The header row is always shown.
    #[tool(
        description = "Extract a CSV as a Markdown table (streaming); optional 0-based row_from/row_to over data rows. Read-only: pass a file `path` within ALLOW_ROOT_DIR or base64 `bytes`; output is Markdown only; no side effects. See `docs://tools`.",
        annotations(
            title = "Extract CSV as Markdown",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false,
        )
    )]
    async fn csv_extract_markdown(
        &self,
        Parameters(params): Parameters<CsvExtractParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = redacted_args(&params.path, params.bytes.as_deref());
        self.access_logged("csv_extract_markdown", args, || async move {
            let source = match source_from_params(&params.path, params.bytes.as_deref()) {
                Ok(s) => s,
                Err(e) => return Ok(tool_error(&e)),
            };
            let range = to_range(params.row_from, params.row_to);
            match self.csv.extract_markdown(&source, range) {
                Ok(result) => Ok(text_result(result.markdown)),
                Err(e) => Ok(tool_error(&e)),
            }
        })
        .await
    }

    // ------------------------------------------------------------------
    // Create tools (SPEC §16) — Phase 0/1: docx_create
    // ------------------------------------------------------------------

    /// Create a `.docx` document from Markdown content and write it to `path`
    /// within `ALLOW_WRITE_DIR`.
    #[tool(
        description = "Create a .docx document from Markdown `content` and write it to `path` within ALLOW_WRITE_DIR, returning JSON { path, kind, bytes_written (base64), overwritten }. MUTATING: writes a file — set `overwrite` to replace an existing file (default false). Content is treated as data-only and is never re-executed. Generation is deterministic, so re-creating with overwrite=true yields identical bytes (idempotent); create-only semantics without overwrite are not idempotent. See `docs://tools` and `docs://security`.",
        annotations(
            title = "Create .docx document",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true,
        )
    )]
    async fn docx_create(
        &self,
        Parameters(params): Parameters<DocxCreateParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let args = create_args(
            &params.path,
            &params.content,
            params.title.as_deref(),
            params.author.as_deref(),
            params.overwrite,
        );
        self.access_logged("docx_create", args, || async move {
            let spec = DocumentSpec {
                kind: DocumentKind::Docx,
                content: DocumentContent::Prose(params.content.clone()),
                options: WriteOptions {
                    title: params.title.clone(),
                    author: params.author.clone(),
                },
            };
            match self.create.write(&spec) {
                Err(e) => Ok(tool_error(&e)),
                Ok(bytes) => {
                    // НФ#3: encode AND enforce MAX_RETURN_CHARS BEFORE persisting
                    // anything — an oversized result must never leave a file
                    // behind (no write-then-error side effect).
                    let b64 = match encode_write_output(&bytes) {
                        Err(e) => return Ok(tool_error(&e)),
                        Ok(b64) => b64,
                    };
                    let path = crate::config::expand_tilde(&params.path);
                    match write_bytes_atomic(&path, &bytes, params.overwrite) {
                        Err(e) => Ok(tool_error(&e)),
                        Ok(canonical) => Ok(json_result(rmcp::serde_json::json!({
                            "path": canonical.to_string_lossy(),
                            "kind": "docx",
                            "bytes_written": b64,
                            "overwritten": params.overwrite,
                        }))),
                    }
                }
            }
        })
        .await
    }
}

impl DocumentsServer {
    /// Shared helper for the word-processor `*_info` tools.
    async fn text_info(
        &self,
        params: &TextInfoParams,
        kind: DocumentKind,
    ) -> Result<CallToolResult, ErrorData> {
        let source = match source_from_params(&params.path, params.bytes.as_deref()) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error(&e)),
        };
        match self.text_doc.info(&source, kind) {
            Ok(info) => Ok(json_result(rmcp::serde_json::json!({
                "kind": kind.as_str(),
                "word_count": info.word_count,
                "char_count": info.char_count,
            }))),
            Err(e) => Ok(tool_error(&e)),
        }
    }

    /// Shared helper for the word-processor `*_extract_markdown` tools.
    async fn text_extract(
        &self,
        params: &TextExtractParams,
        kind: DocumentKind,
    ) -> Result<CallToolResult, ErrorData> {
        let source = match source_from_params(&params.path, params.bytes.as_deref()) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error(&e)),
        };
        let range = to_range(params.word_from, params.word_to);
        match self.text_doc.extract_markdown(&source, kind, range) {
            Ok(result) => Ok(text_result(result.markdown)),
            Err(e) => Ok(tool_error(&e)),
        }
    }

    /// Shared helper for the spreadsheet `*_info` tools.
    async fn spreadsheet_info(
        &self,
        params: &SpreadsheetInfoParams,
        kind: DocumentKind,
    ) -> Result<CallToolResult, ErrorData> {
        let source = match source_from_params(&params.path, params.bytes.as_deref()) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error(&e)),
        };
        match self.spreadsheet.info(&source, kind) {
            Ok(info) => Ok(json_result(rmcp::serde_json::json!({
                "kind": kind.as_str(),
                "sheets": info.sheets.iter().map(|s| rmcp::serde_json::json!({
                    "name": s.name,
                    "rows": s.rows,
                    "cols": s.cols,
                })).collect::<Vec<_>>(),
            }))),
            Err(e) => Ok(tool_error(&e)),
        }
    }

    /// Shared helper for the spreadsheet `*_extract_markdown` tools.
    async fn spreadsheet_extract(
        &self,
        params: &SpreadsheetExtractParams,
        kind: DocumentKind,
    ) -> Result<CallToolResult, ErrorData> {
        let source = match source_from_params(&params.path, params.bytes.as_deref()) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error(&e)),
        };
        let range = to_range(params.row_from, params.row_to);
        match self
            .spreadsheet
            .extract_markdown(&source, kind, params.sheet.as_deref(), range)
        {
            Ok(result) => Ok(text_result(result.markdown)),
            Err(e) => Ok(tool_error(&e)),
        }
    }

    /// Shared helper for the presentation `*_info` tools.
    async fn presentation_info(
        &self,
        params: &PresentationInfoParams,
        kind: DocumentKind,
    ) -> Result<CallToolResult, ErrorData> {
        let source = match source_from_params(&params.path, params.bytes.as_deref()) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error(&e)),
        };
        match self.presentation.info(&source, kind) {
            Ok(info) => Ok(json_result(rmcp::serde_json::json!({
                "kind": kind.as_str(),
                "slide_count": info.slide_count,
            }))),
            Err(e) => Ok(tool_error(&e)),
        }
    }

    /// Shared helper for the presentation `*_extract_markdown` tools.
    async fn presentation_extract(
        &self,
        params: &PresentationExtractParams,
        kind: DocumentKind,
    ) -> Result<CallToolResult, ErrorData> {
        let source = match source_from_params(&params.path, params.bytes.as_deref()) {
            Ok(s) => s,
            Err(e) => return Ok(tool_error(&e)),
        };
        let range = to_range(params.slide_from, params.slide_to);
        match self.presentation.extract_markdown(&source, kind, range) {
            Ok(result) => Ok(text_result(result.markdown)),
            Err(e) => Ok(tool_error(&e)),
        }
    }
}

/// Build an `Option<Range<usize>>` from optional from/to bounds.
fn to_range(from: Option<usize>, to: Option<usize>) -> Option<Range<usize>> {
    if from.is_none() && to.is_none() {
        None
    } else {
        Some(Range {
            start: from.unwrap_or(0),
            end: to.unwrap_or(usize::MAX),
        })
    }
}

impl DocumentsServer {
    /// Wrap a tool handler with per-request access logging (L08/L09): records
    /// the start, runs the handler, then logs the outcome + duration. Emits
    /// nothing when logging is disabled (no `tracing` subscriber installed).
    async fn access_logged<F, Fut>(
        &self,
        tool: &str,
        args: rmcp::serde_json::Value,
        f: F,
    ) -> Result<CallToolResult, ErrorData>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<CallToolResult, ErrorData>>,
    {
        let source = "STDIO";
        let request_id = crate::logging::next_request_id();
        let args_str = args.to_string();
        crate::logging::log_tool_call_start(tool, &args_str, source, request_id);
        let start = std::time::Instant::now();
        let result = f().await;
        let duration_ms = start.elapsed().as_millis() as u64;
        let outcome = if result.is_ok() { "ok" } else { "error" };
        crate::logging::log_tool_call_end(
            tool,
            &args_str,
            source,
            request_id,
            duration_ms,
            outcome,
        );
        result
    }

    /// Enumerate the registered (static) tool surface — `(name, title)` pairs —
    /// for the startup tool-surface log (L10/L11). All tools here are static
    /// (always part of `tools/list`), so each carries `always_present: true`.
    pub fn tool_surface(&self) -> Vec<(String, String)> {
        let tools = [
            Self::classify_document_tool_attr(),
            Self::pdf_info_tool_attr(),
            Self::pdf_extract_markdown_tool_attr(),
            Self::doc_info_tool_attr(),
            Self::doc_extract_markdown_tool_attr(),
            Self::docx_info_tool_attr(),
            Self::docx_extract_markdown_tool_attr(),
            Self::rtf_info_tool_attr(),
            Self::rtf_extract_markdown_tool_attr(),
            Self::xls_info_tool_attr(),
            Self::xls_extract_markdown_tool_attr(),
            Self::xlsx_info_tool_attr(),
            Self::xlsx_extract_markdown_tool_attr(),
            Self::ppt_info_tool_attr(),
            Self::ppt_extract_markdown_tool_attr(),
            Self::pptx_info_tool_attr(),
            Self::pptx_extract_markdown_tool_attr(),
            Self::csv_info_tool_attr(),
            Self::csv_extract_markdown_tool_attr(),
            Self::docx_create_tool_attr(),
        ];
        tools
            .into_iter()
            .map(|t| {
                let title = t
                    .annotations
                    .as_ref()
                    .and_then(|a| a.title.clone())
                    .unwrap_or_default();
                (t.name.to_string(), title)
            })
            .collect()
    }
}

/// Build a redacted args value for the access log: logs the (non-secret)
/// `path` and only the *presence/length* of the base64 `bytes` — never the
/// bytes content itself (L05).
fn redacted_args(path: &str, bytes: Option<&str>) -> rmcp::serde_json::Value {
    rmcp::serde_json::json!({
        "path": path,
        "bytes_present": bytes.is_some(),
        "bytes_len": bytes.map(str::len),
    })
}

/// Redacted args for the create tools (L05/S02): logs the path and the
/// presence/length of content + metadata — never the content itself.
fn create_args(
    path: &str,
    content: &str,
    title: Option<&str>,
    author: Option<&str>,
    overwrite: bool,
) -> rmcp::serde_json::Value {
    rmcp::serde_json::json!({
        "path": path,
        "content_len": content.len(),
        "title_present": title.is_some(),
        "author_present": author.is_some(),
        "overwrite": overwrite,
    })
}

/// Encode generated file bytes as base64 for the create-tool JSON output,
/// rejecting with `ResourceLimit` when the base64 would exceed
/// `MAX_RETURN_CHARS` (a huge file must not inflate the response).
fn encode_write_output(bytes: &[u8]) -> Result<String, ExtractionError> {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    if b64.len() > crate::config::max_return_chars() {
        return Err(ExtractionError::ResourceLimit(format!(
            "base64 output is {} characters, exceeding MAX_RETURN_CHARS={}",
            b64.len(),
            crate::config::max_return_chars()
        )));
    }
    Ok(b64)
}

/// Server-level instructions for clients (F6): hoisted out of the
/// `#[tool_handler(instructions = ...)]` attribute so they are a single source
/// of truth — advertised both via `ServerConfig::with_instructions` and echoed
/// in the served guidance resources.
const SERVER_INSTRUCTIONS: &str = "You cannot read PDF or Office document files directly — the model does not support binary/PDF input. When the user asks to read a document, ALWAYS call one of this server's tools with the file `path` instead of opening or parsing the file yourself. Use `classify_document` to detect the format of an unknown file, then the matching `<format>_info` / `<format>_extract_markdown` tool: `pdf_info`/`pdf_extract_markdown`, `doc_info`/`doc_extract_markdown`, `docx_info`/`docx_extract_markdown`, `rtf_info`/`rtf_extract_markdown`, `xls_info`/`xls_extract_markdown`, `xlsx_info`/`xlsx_extract_markdown`, `ppt_info`/`ppt_extract_markdown`, `pptx_info`/`pptx_extract_markdown`, `csv_info`/`csv_extract_markdown`. Output is always Markdown. Never attempt to read the raw attachment or file bytes. To CREATE a .docx, use `docx_create` (mutating: it writes a file within ALLOW_WRITE_DIR; set `overwrite` to replace an existing file). Guidance is served over the `resources` capability: see `docs://overview` for an introduction, `docs://tools` for the full tool surface, and `docs://security` for safety guarantees.";

/// The guidance resources this server serves over the MCP `resources/*`
/// capability (F6/M08/M09): `(uri, name, markdown body)`.
const GUIDANCE_RESOURCES: [(&str, &str, &str); 3] = [
    (
        "docs://overview",
        "Overview",
        "# mcp-documents\n\nAn MCP server that extracts clean text and Markdown from documents (PDF with OCR for scanned pages, plus MS Office / ODF / RTF / EPUB / CSV), shipping as a single self-contained binary.\n\n## Getting started\n\n- Call `classify_document` with a file `path` (within `ALLOW_ROOT_DIR`) or base64 `bytes` to detect a document's format.\n- Then call the matching `<format>_info` / `<format>_extract_markdown` tool for that kind.\n- Output is **Markdown only**.\n- To create a `.docx`, use the mutating `docx_create` tool.\n\nSee `docs://tools` for the full tool surface and `docs://security` for safety guarantees.",
    ),
    (
        "docs://tools",
        "Tools",
        "# Tools\n\nRead-only tools (pass `path` or base64 `bytes`):\n\n- `classify_document` — detect the kind (and PDF type / pages needing OCR).\n- `pdf_info` / `pdf_extract_markdown` — PDF metadata and Markdown (OCR for scanned pages).\n- `doc_info`/`docx_info`/`rtf_info` + `_extract_markdown` — word-processor metadata and Markdown.\n- `xls_info`/`xlsx_info` + `_extract_markdown` — spreadsheet sheets and Markdown tables.\n- `ppt_info`/`pptx_info` + `_extract_markdown` — presentation slide counts and Markdown.\n- `csv_info`/`csv_extract_markdown` — streaming CSV metadata and Markdown tables.\n\nMutating tool:\n\n- `docx_create` — write a generated `.docx` to `path` within `ALLOW_WRITE_DIR`. Set `overwrite` to replace an existing file.",
    ),
    (
        "docs://security",
        "Security",
        "# Security\n\n- **Read-only by default:** every extraction/classification tool only reads and parses documents; none modifies its environment (`readOnlyHint: true`).\n- **`docx_create` is the only mutating tool.** It writes only within `ALLOW_WRITE_DIR` (fail-closed when unconfigured) and never overwrites an existing file unless `overwrite` is explicitly set.\n- **Content is data-only:** document content is never re-executed.\n- **Bounded output:** returned content and generated files are capped by `MAX_RETURN_CHARS` / `MAX_OUTPUT_BYTES`.",
    ),
];

/// The list of guidance resources advertised by `resources/list`.
fn list_guidance_resources() -> Vec<Resource> {
    GUIDANCE_RESOURCES
        .iter()
        .map(|(uri, name, _body)| {
            Resource::new(*uri, *name)
                .with_description("Server guidance resource (Markdown)")
                .with_mime_type("text/markdown")
        })
        .collect()
}

/// Resolve a guidance resource body for a URI, or `None` for an unknown one.
fn read_guidance_resource(uri: &str) -> Option<&'static str> {
    GUIDANCE_RESOURCES
        .iter()
        .find(|(u, _, _)| *u == uri)
        .map(|(_, _, body)| *body)
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for DocumentsServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            env!("CARGO_CRATE_NAME"),
            env!("CARGO_PKG_VERSION"),
        ))
        .with_instructions(SERVER_INSTRUCTIONS.to_string())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(
            list_guidance_resources(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        match read_guidance_resource(&request.uri) {
            Some(body) => Ok(ReadResourceResult::new(vec![
                ResourceContents::text(body, request.uri.clone()).with_mime_type("text/markdown"),
            ])
            .into()),
            None => Err(ErrorData::resource_not_found(request.uri, None)),
        }
    }
}

/// Serve the MCP server over stdio until the client disconnects.
pub async fn serve_stdio(
    server: DocumentsServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use rmcp::ServiceExt;
    use rmcp::transport::stdio;

    // Log the registered tool surface at startup (L10/L11/N45). This is a no-op
    // when logging is disabled (no subscriber installed).
    crate::logging::log_tool_surface(&server.tool_surface());

    let running = server.serve(stdio()).await?;
    running.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::application::{
        ClassifyDocumentUseCase, CsvUseCase, PdfUseCase, PresentationUseCase, SpreadsheetUseCase,
        TextDocUseCase,
    };
    use crate::domain::document::{Classification, DocumentKind, PdfType};
    use crate::domain::error::ExtractionError;
    use crate::domain::meta::{
        CsvInfo, PdfInfo, PresentationInfo, SpreadsheetInfo, TextDocumentInfo,
    };
    use crate::domain::ports::{
        CsvReader, DocumentExtractor, OcrProvider, PdfPageRenderer, PdfTextSource,
        PresentationReader, SpreadsheetReader, TextDocumentReader,
    };
    use crate::domain::result::{ExtractionResult, PageBitmap, Source};
    use rmcp::handler::server::wrapper::Parameters;

    use super::*;
    use crate::interface::tools::{
        ClassifyParams, CsvExtractParams, CsvInfoParams, PdfExtractParams, PdfInfoParams,
        TextInfoParams,
    };

    use base64::Engine as _;
    fn b64(payload: &[u8]) -> Option<String> {
        Some(base64::engine::general_purpose::STANDARD.encode(payload))
    }

    #[derive(Clone)]
    struct FakeClassifier {
        kind: DocumentKind,
    }
    impl DocumentExtractor for FakeClassifier {
        fn classify(&self, _source: &Source) -> Result<Classification, ExtractionError> {
            let pdf_type = if self.kind == DocumentKind::Pdf {
                Some(PdfType::TextBased)
            } else {
                None
            };
            Ok(Classification {
                kind: self.kind,
                pdf_type,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_text(&self, _source: &Source) -> Result<ExtractionResult, ExtractionError> {
            Ok(ExtractionResult::markdown_only(
                self.kind,
                None,
                "fallback".into(),
            ))
        }
    }
    struct FakeOcr;
    impl OcrProvider for FakeOcr {
        fn ocr_page(&self, _b: &PageBitmap) -> Result<String, ExtractionError> {
            Err(ExtractionError::OcrUnavailable("no".into()))
        }
    }
    struct FakeRenderer;
    impl PdfPageRenderer for FakeRenderer {
        fn render_page(
            &self,
            _p: &[u8],
            _i: usize,
            _d: u32,
        ) -> Result<PageBitmap, ExtractionError> {
            Err(ExtractionError::Internal("no render".into()))
        }
    }
    struct FakePdfText;
    impl PdfTextSource for FakePdfText {
        fn pdf_info(&self, _s: &Source) -> Result<PdfInfo, ExtractionError> {
            Ok(PdfInfo {
                page_count: 2,
                pdf_type: PdfType::TextBased,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_pages(
            &self,
            _s: &Source,
            _p: &[usize],
        ) -> Result<Vec<crate::domain::result::ExtractedPage>, ExtractionError> {
            Ok(_p
                .iter()
                .map(|&p| crate::domain::result::ExtractedPage::local(p, format!("text-{p}")))
                .collect())
        }
    }
    struct FakeTextReader;
    impl TextDocumentReader for FakeTextReader {
        fn text_info(&self, _s: &Source) -> Result<TextDocumentInfo, ExtractionError> {
            Ok(TextDocumentInfo {
                word_count: 3,
                char_count: 10,
            })
        }
        fn extract_text(&self, _s: &Source) -> Result<String, ExtractionError> {
            Ok("one two three".into())
        }
    }
    struct FakeSheet;
    impl SpreadsheetReader for FakeSheet {
        fn spreadsheet_info(&self, _s: &Source) -> Result<SpreadsheetInfo, ExtractionError> {
            Ok(SpreadsheetInfo { sheets: vec![] })
        }
        fn extract_sheet(
            &self,
            _s: &Source,
            _sh: Option<&str>,
            _r: Option<Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("table".into())
        }
    }
    struct FakePres;
    impl PresentationReader for FakePres {
        fn presentation_info(&self, _s: &Source) -> Result<PresentationInfo, ExtractionError> {
            Ok(PresentationInfo { slide_count: 1 })
        }
        fn extract_presentation(
            &self,
            _s: &Source,
            _r: Option<Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("slide".into())
        }
    }
    struct FakeCsv;
    impl CsvReader for FakeCsv {
        fn csv_info(&self, _s: &Source) -> Result<CsvInfo, ExtractionError> {
            Ok(CsvInfo {
                row_count: 1,
                column_count: 2,
                header: vec!["a".into(), "b".into()],
            })
        }
        fn extract_csv(
            &self,
            _s: &Source,
            _r: Option<Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("csv".into())
        }
    }

    fn server(kind: DocumentKind) -> DocumentsServer {
        let ext = Arc::new(FakeClassifier { kind });
        let classify = ClassifyDocumentUseCase::new(ext.clone());
        let pdf = PdfUseCase::new(
            ext.clone(),
            Arc::new(FakePdfText),
            Arc::new(FakeRenderer),
            Arc::new(FakeOcr),
        );
        let text_doc = TextDocUseCase::new(ext.clone(), Arc::new(FakeTextReader));
        let spreadsheet = SpreadsheetUseCase::new(ext.clone(), Arc::new(FakeSheet));
        let presentation = PresentationUseCase::new(ext.clone(), Arc::new(FakePres));
        let csv = CsvUseCase::new(ext, Arc::new(FakeCsv));
        DocumentsServer::new(
            classify,
            pdf,
            text_doc,
            spreadsheet,
            presentation,
            csv,
            CreateDocumentUseCase::new(),
        )
    }

    #[tokio::test]
    async fn classify_document_returns_json() {
        let s = server(DocumentKind::Docx);
        let res = s
            .classify_document(Parameters(ClassifyParams {
                path: "x.docx".into(),
                bytes: b64(b"x"),
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
        let text = res.content[0].as_text().unwrap().text.clone();
        assert!(text.contains("\"kind\": \"docx\""));
    }

    #[tokio::test]
    async fn pdf_info_success_returns_json() {
        let s = server(DocumentKind::Pdf);
        let res = s
            .pdf_info(Parameters(PdfInfoParams {
                path: "x.pdf".into(),
                bytes: b64(b"x"),
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
        let text = res.content[0].as_text().unwrap().text.clone();
        assert!(text.contains("\"page_count\": 2"));
        // S15/N49: the info tool result carries the structure natively.
        let sc = res
            .structured_content
            .as_ref()
            .expect("structured_content set");
        assert_eq!(sc["kind"], rmcp::serde_json::json!("pdf"));
        assert_eq!(sc["page_count"], rmcp::serde_json::json!(2));
    }

    #[tokio::test]
    async fn pdf_extract_markdown_stays_text_only() {
        // S15/N49 guard: *_extract_markdown tools return real Markdown text and
        // must NOT set structured_content (no regression to opaque structured data).
        let s = server(DocumentKind::Pdf);
        let res = s
            .pdf_extract_markdown(Parameters(PdfExtractParams {
                path: "x.pdf".into(),
                bytes: b64(b"x"),
                page_from: None,
                page_to: None,
            }))
            .await
            .unwrap();
        assert!(
            res.structured_content.is_none(),
            "extract tools must stay text-only"
        );
    }

    #[tokio::test]
    async fn docx_info_rejects_non_docx_as_tool_error() {
        // Classifier says Pdf, but docx_info requires Docx -> Unsupported.
        let s = server(DocumentKind::Pdf);
        let res = s
            .docx_info(Parameters(TextInfoParams {
                path: "x.docx".into(),
                bytes: b64(b"x"),
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(
            res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("unsupported")
        );
    }

    #[tokio::test]
    async fn pdf_extract_markdown_returns_text() {
        let s = server(DocumentKind::Pdf);
        let res = s
            .pdf_extract_markdown(Parameters(PdfExtractParams {
                path: "x.pdf".into(),
                bytes: b64(b"x"),
                page_from: None,
                page_to: None,
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
        assert_eq!(res.content[0].as_text().unwrap().text, "text-0\n\ntext-1");
    }

    #[tokio::test]
    async fn csv_extract_markdown_returns_text() {
        let s = server(DocumentKind::Csv);
        let res = s
            .csv_extract_markdown(Parameters(CsvExtractParams {
                path: "x.csv".into(),
                bytes: b64(b"x"),
                row_from: None,
                row_to: None,
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
        assert_eq!(res.content[0].as_text().unwrap().text, "csv");
    }

    #[tokio::test]
    async fn csv_info_on_non_csv_is_tool_error() {
        let s = server(DocumentKind::Pdf);
        let res = s
            .csv_info(Parameters(CsvInfoParams {
                path: "x.csv".into(),
                bytes: b64(b"x"),
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
    }

    #[tokio::test]
    async fn access_logged_logs_error_outcome_on_protocol_error() {
        // Cover the `error` outcome branch of the access-log wrapper: a handler
        // returning `Err(ErrorData)` (a protocol error) is still logged.
        let s = server(DocumentKind::Pdf);
        let result = s
            .access_logged("pdf_info", redacted_args("/tmp/f.pdf", None), || async {
                Err(ErrorData::internal_error("boom", None))
            })
            .await;
        assert!(result.is_err());
    }

    #[test]
    fn redacted_args_never_logs_bytes_content() {
        // A test fixture (base64 of "hello world"), NOT a real secret. The
        // variable is deliberately not named `secret` so a secret scanner does
        // not mis-classify the fixture as a credential (see .gitleaks.toml).
        let payload = base64::engine::general_purpose::STANDARD.encode(b"hello world");
        let args = redacted_args("/tmp/f.pdf", Some(&payload));
        let s = args.to_string();
        assert!(s.contains("\"path\":\"/tmp/f.pdf\""), "got: {s}");
        assert!(s.contains("\"bytes_present\":true"), "got: {s}");
        assert!(
            !s.contains("hello world"),
            "bytes content leaked into args: {s}"
        );
        assert_eq!(args["bytes_len"], rmcp::serde_json::json!(payload.len()));

        let no_bytes = redacted_args("/tmp/f.pdf", None);
        assert_eq!(no_bytes["bytes_present"], rmcp::serde_json::json!(false));
        assert_eq!(no_bytes["bytes_len"], rmcp::serde_json::Value::Null);
    }

    #[test]
    fn tool_surface_enumerates_all_static_tools() {
        let s = server(DocumentKind::Pdf);
        let surface = s.tool_surface();
        assert_eq!(surface.len(), 20, "all 20 tools must be enumerated");
        let expected = [
            "classify_document",
            "pdf_info",
            "pdf_extract_markdown",
            "doc_info",
            "doc_extract_markdown",
            "docx_info",
            "docx_extract_markdown",
            "rtf_info",
            "rtf_extract_markdown",
            "xls_info",
            "xls_extract_markdown",
            "xlsx_info",
            "xlsx_extract_markdown",
            "ppt_info",
            "ppt_extract_markdown",
            "pptx_info",
            "pptx_extract_markdown",
            "csv_info",
            "csv_extract_markdown",
            "docx_create",
        ];
        let names: Vec<&str> = surface.iter().map(|(n, _)| n.as_str()).collect();
        for n in expected {
            assert!(names.contains(&n), "missing tool in surface: {n}");
        }
        // Every tool carries a non-empty human-readable title (used in L10).
        assert!(
            surface.iter().all(|(_, t)| !t.is_empty()),
            "every tool must have a title"
        );
    }

    #[test]
    fn guidance_resources_list_has_the_three_uris() {
        // F6: the resources capability serves exactly the 3 guidance URIs.
        let res = list_guidance_resources();
        assert_eq!(res.len(), 3, "exactly 3 guidance resources");
        let uris: Vec<&str> = res.iter().map(|r| r.uri.as_str()).collect();
        for u in ["docs://overview", "docs://tools", "docs://security"] {
            assert!(uris.contains(&u), "missing guidance resource: {u}");
        }
        // Every listed resource has a name and a markdown MIME type.
        assert!(
            res.iter()
                .all(|r| !r.name.is_empty() && r.mime_type.as_deref() == Some("text/markdown")),
            "resources must carry a name and markdown MIME type"
        );
    }

    #[test]
    fn read_guidance_resource_known_returns_body_and_unknown_is_none() {
        // F6/M09: known URIs resolve to a body; unknown URIs -> None (the
        // handler maps that to resource_not_found).
        assert!(read_guidance_resource("docs://overview").is_some());
        assert!(read_guidance_resource("docs://tools").is_some());
        assert!(read_guidance_resource("docs://security").is_some());
        assert!(read_guidance_resource("docs://nope").is_none());
        assert!(read_guidance_resource("").is_none());
    }

    #[test]
    fn get_info_advertises_tools_and_resources_and_instructions() {
        // F6: get_info enables tools + resources capabilities and carries the
        // hoisted SERVER_INSTRUCTIONS (single source of truth, contains
        // classify_document).
        let s = server(DocumentKind::Pdf);
        let info = s.get_info();
        assert!(
            info.capabilities.tools.is_some(),
            "tools capability must be advertised"
        );
        assert!(
            info.capabilities.resources.is_some(),
            "resources capability must be advertised"
        );
        let instr = info.instructions.as_deref().unwrap_or_default();
        assert!(
            instr.contains("classify_document"),
            "instructions must mention classify_document: {instr}"
        );
    }

    #[test]
    fn server_instructions_indexes_guidance_uris() {
        // M08(d)/N48: the server-level Instructions must index the guidance
        // resources served via the `resources` capability so a model-host can
        // discover them from `initialize` alone.
        for uri in ["docs://overview", "docs://tools", "docs://security"] {
            assert!(
                SERVER_INSTRUCTIONS.contains(uri),
                "instructions must reference {uri}"
            );
        }
    }

    #[test]
    fn unused_fake_ports_are_exercised() {
        // Exercise the remaining fake port method bodies (OCR/render errors and
        // the info/extract success paths) so those branches are covered.
        let bmp = PageBitmap::new(1, 1, 1, vec![0]).unwrap();
        assert!(FakeOcr.ocr_page(&bmp).is_err());
        assert!(FakeRenderer.render_page(b"x", 0, 72).is_err());

        let src = Source::Bytes(vec![1]);
        assert!(FakePdfText.pdf_info(&src).is_ok());
        assert_eq!(FakeTextReader.text_info(&src).unwrap().word_count, 3);
        assert_eq!(FakeTextReader.extract_text(&src).unwrap(), "one two three");
        assert!(FakeSheet.spreadsheet_info(&src).is_ok());
        assert_eq!(FakeSheet.extract_sheet(&src, None, None).unwrap(), "table");
        assert!(FakePres.presentation_info(&src).is_ok());
        assert_eq!(FakePres.extract_presentation(&src, None).unwrap(), "slide");
        assert!(FakeCsv.csv_info(&src).is_ok());
        assert_eq!(FakeCsv.extract_csv(&src, None).unwrap(), "csv");
    }

    #[tokio::test]
    async fn resource_handlers_list_and_read_guidance() {
        // F6/M08/M09: exercise the `ServerHandler::list_resources` and
        // `ServerHandler::read_resource` method bodies themselves (not just the
        // `list_guidance_resources` / `read_guidance_resource` helpers). A peer
        // is obtained from a `serve_directly` handle so a `RequestContext` can
        // be built without a live client; the handlers only use the peer for
        // context, never for I/O.
        let s = server(DocumentKind::Pdf);
        let (server_end, _client_end) = tokio::io::duplex(64);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(
            s.clone(),
            server_end,
            None::<rmcp::model::InitializeRequestParams>,
        );
        let peer = running.peer().clone();
        let ctx = |id: i64| {
            rmcp::service::RequestContext::new(
                rmcp::model::NumberOrString::Number(id),
                peer.clone(),
            )
        };

        // list_resources: advertises exactly the three guidance URIs.
        let listed = s
            .list_resources(None, ctx(1))
            .await
            .expect("list_resources succeeds");
        let uris: Vec<&str> = listed.resources.iter().map(|r| r.uri.as_str()).collect();
        for u in ["docs://overview", "docs://tools", "docs://security"] {
            assert!(uris.contains(&u), "missing guidance resource: {u}");
        }

        // read_resource on a known URI returns a markdown TextResourceContents.
        let resp = s
            .read_resource(
                rmcp::model::ReadResourceRequestParams::new("docs://tools"),
                ctx(2),
            )
            .await
            .expect("known resource read succeeds");
        let rmcp::model::ReadResourceResponse::Complete(result) = resp else {
            panic!("expected a complete read result");
        };
        assert_eq!(result.contents.len(), 1);
        match &result.contents[0] {
            rmcp::model::ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => {
                assert_eq!(uri, "docs://tools");
                assert_eq!(mime_type.as_deref(), Some("text/markdown"));
                assert!(text.contains("# Tools"), "markdown body expected");
            }
            _ => panic!("expected a text resource"),
        }

        // read_resource on an unknown URI -> the None branch (not-found error).
        let err = s
            .read_resource(
                rmcp::model::ReadResourceRequestParams::new("docs://nope"),
                ctx(3),
            )
            .await
            .expect_err("unknown resource must error");
        let _ = err.code;
    }
}

#[cfg(test)]
mod extra_tests {
    use std::sync::Arc;

    use crate::application::{
        ClassifyDocumentUseCase, CsvUseCase, PdfUseCase, PresentationUseCase, SpreadsheetUseCase,
        TextDocUseCase,
    };
    use crate::domain::document::{Classification, DocumentKind, PdfType};
    use crate::domain::error::ExtractionError;
    use crate::domain::meta::{
        CsvInfo, PdfInfo, PresentationInfo, SpreadsheetInfo, TextDocumentInfo,
    };
    use crate::domain::ports::{
        CsvReader, DocumentExtractor, OcrProvider, PdfPageRenderer, PdfTextSource,
        PresentationReader, SpreadsheetReader, TextDocumentReader,
    };
    use crate::domain::result::{ExtractionResult, PageBitmap, Source};
    use base64::Engine as _;
    use rmcp::handler::server::wrapper::Parameters;

    use super::*;
    use crate::interface::tools::{
        PdfInfoParams, PresentationExtractParams, PresentationInfoParams, SpreadsheetExtractParams,
        SpreadsheetInfoParams, TextExtractParams, TextInfoParams,
    };

    fn b64(payload: &[u8]) -> Option<String> {
        Some(base64::engine::general_purpose::STANDARD.encode(payload))
    }

    #[derive(Clone)]
    struct Cls {
        kind: DocumentKind,
    }
    impl DocumentExtractor for Cls {
        fn classify(&self, _s: &Source) -> Result<Classification, ExtractionError> {
            let pt = if self.kind == DocumentKind::Pdf {
                Some(PdfType::TextBased)
            } else {
                None
            };
            Ok(Classification {
                kind: self.kind,
                pdf_type: pt,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_text(&self, _s: &Source) -> Result<ExtractionResult, ExtractionError> {
            Ok(ExtractionResult::markdown_only(self.kind, None, "f".into()))
        }
    }
    struct O;
    impl OcrProvider for O {
        fn ocr_page(&self, _b: &PageBitmap) -> Result<String, ExtractionError> {
            Err(ExtractionError::OcrUnavailable("n".into()))
        }
    }
    struct R;
    impl PdfPageRenderer for R {
        fn render_page(
            &self,
            _p: &[u8],
            _i: usize,
            _d: u32,
        ) -> Result<PageBitmap, ExtractionError> {
            Err(ExtractionError::Internal("r".into()))
        }
    }
    struct PT;
    impl PdfTextSource for PT {
        fn pdf_info(&self, _s: &Source) -> Result<PdfInfo, ExtractionError> {
            Ok(PdfInfo {
                page_count: 1,
                pdf_type: PdfType::TextBased,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_pages(
            &self,
            _s: &Source,
            _p: &[usize],
        ) -> Result<Vec<crate::domain::result::ExtractedPage>, ExtractionError> {
            unreachable!()
        }
    }
    struct TR;
    impl TextDocumentReader for TR {
        fn text_info(&self, _s: &Source) -> Result<TextDocumentInfo, ExtractionError> {
            Ok(TextDocumentInfo {
                word_count: 1,
                char_count: 4,
            })
        }
        fn extract_text(&self, _s: &Source) -> Result<String, ExtractionError> {
            Ok("md".into())
        }
    }
    struct SR;
    impl SpreadsheetReader for SR {
        fn spreadsheet_info(&self, _s: &Source) -> Result<SpreadsheetInfo, ExtractionError> {
            Ok(SpreadsheetInfo {
                sheets: vec![crate::domain::meta::SheetInfo {
                    name: "S1".into(),
                    rows: Some(2),
                    cols: Some(1),
                }],
            })
        }
        fn extract_sheet(
            &self,
            _s: &Source,
            _sh: Option<&str>,
            _r: Option<Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("tbl".into())
        }
    }
    struct PR;
    impl PresentationReader for PR {
        fn presentation_info(&self, _s: &Source) -> Result<PresentationInfo, ExtractionError> {
            Ok(PresentationInfo { slide_count: 2 })
        }
        fn extract_presentation(
            &self,
            _s: &Source,
            _r: Option<Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("sld".into())
        }
    }
    struct CR;
    impl CsvReader for CR {
        fn csv_info(&self, _s: &Source) -> Result<CsvInfo, ExtractionError> {
            Ok(CsvInfo {
                row_count: 1,
                column_count: 2,
                header: vec!["a".into(), "b".into()],
            })
        }
        fn extract_csv(
            &self,
            _s: &Source,
            _r: Option<Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("csv".into())
        }
    }

    fn svc(kind: DocumentKind) -> DocumentsServer {
        let e = Arc::new(Cls { kind });
        let classify = ClassifyDocumentUseCase::new(e.clone());
        let pdf = PdfUseCase::new(e.clone(), Arc::new(PT), Arc::new(R), Arc::new(O));
        let td = TextDocUseCase::new(e.clone(), Arc::new(TR));
        let ss = SpreadsheetUseCase::new(e.clone(), Arc::new(SR));
        let pr = PresentationUseCase::new(e.clone(), Arc::new(PR));
        let cv = CsvUseCase::new(e, Arc::new(CR));
        DocumentsServer::new(classify, pdf, td, ss, pr, cv, CreateDocumentUseCase::new())
    }

    #[tokio::test]
    async fn text_info_and_extract_tools() {
        for kind in [DocumentKind::Doc, DocumentKind::Docx, DocumentKind::Rtf] {
            let s = svc(kind);
            let info = s
                .text_info(
                    &TextInfoParams {
                        path: "x".into(),
                        bytes: b64(b"x"),
                    },
                    kind,
                )
                .await
                .unwrap();
            assert_eq!(info.is_error, Some(false));
            let ext = s
                .text_extract(
                    &TextExtractParams {
                        path: "x".into(),
                        bytes: b64(b"x"),
                        word_from: None,
                        word_to: None,
                    },
                    kind,
                )
                .await
                .unwrap();
            assert_eq!(ext.is_error, Some(false));
        }
    }

    #[tokio::test]
    async fn spreadsheet_info_and_extract_tools() {
        for kind in [DocumentKind::Xls, DocumentKind::Xlsx] {
            let s = svc(kind);
            let info = s
                .spreadsheet_info(
                    &SpreadsheetInfoParams {
                        path: "x".into(),
                        bytes: b64(b"x"),
                    },
                    kind,
                )
                .await
                .unwrap();
            assert_eq!(info.is_error, Some(false));
            let ext = s
                .spreadsheet_extract(
                    &SpreadsheetExtractParams {
                        path: "x".into(),
                        bytes: b64(b"x"),
                        sheet: Some("S1".into()),
                        row_from: None,
                        row_to: None,
                    },
                    kind,
                )
                .await
                .unwrap();
            assert_eq!(ext.is_error, Some(false));
        }
    }

    #[tokio::test]
    async fn presentation_info_and_extract_tools() {
        for kind in [DocumentKind::Ppt, DocumentKind::Pptx] {
            let s = svc(kind);
            let info = s
                .presentation_info(
                    &PresentationInfoParams {
                        path: "x".into(),
                        bytes: b64(b"x"),
                    },
                    kind,
                )
                .await
                .unwrap();
            assert_eq!(info.is_error, Some(false));
            let ext = s
                .presentation_extract(
                    &PresentationExtractParams {
                        path: "x".into(),
                        bytes: b64(b"x"),
                        slide_from: None,
                        slide_to: None,
                    },
                    kind,
                )
                .await
                .unwrap();
            assert_eq!(ext.is_error, Some(false));
        }
    }

    #[tokio::test]
    async fn direct_tool_methods_round_trip() {
        let s = svc(DocumentKind::Docx);
        assert_eq!(
            s.docx_info(Parameters(TextInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );
        assert_eq!(
            s.docx_extract_markdown(Parameters(TextExtractParams {
                path: "x".into(),
                bytes: b64(b"x"),
                word_from: None,
                word_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );

        let s2 = svc(DocumentKind::Xlsx);
        assert_eq!(
            s2.xlsx_info(Parameters(SpreadsheetInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );
        assert_eq!(
            s2.xlsx_extract_markdown(Parameters(SpreadsheetExtractParams {
                path: "x".into(),
                bytes: b64(b"x"),
                sheet: None,
                row_from: None,
                row_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );

        let s3 = svc(DocumentKind::Pptx);
        assert_eq!(
            s3.pptx_info(Parameters(PresentationInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );
        assert_eq!(
            s3.pptx_extract_markdown(Parameters(PresentationExtractParams {
                path: "x".into(),
                bytes: b64(b"x"),
                slide_from: None,
                slide_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );
    }

    #[tokio::test]
    async fn cross_kind_rejections() {
        // docx_info on a PDF must fail.
        let s = svc(DocumentKind::Pdf);
        assert_eq!(
            s.docx_info(Parameters(TextInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.xlsx_info(Parameters(SpreadsheetInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.pptx_info(Parameters(PresentationInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.pdf_info(Parameters(PdfInfoParams {
                path: "x".into(),
                bytes: b64(b"x")
            }))
            .await
            .unwrap()
            .is_error,
            Some(false)
        );
    }

    #[test]
    fn unused_extra_fakes_are_exercised() {
        // Cover the remaining fake port bodies in this module: OCR/render
        // errors, the PDF text source info, and the CSV reader info/extract.
        let bmp = PageBitmap::new(1, 1, 1, vec![0]).unwrap();
        assert!(O.ocr_page(&bmp).is_err());
        assert!(R.render_page(b"x", 0, 72).is_err());

        let src = Source::Bytes(vec![1]);
        assert!(PT.pdf_info(&src).is_ok());
        assert!(CR.csv_info(&src).is_ok());
        assert_eq!(CR.extract_csv(&src, None).unwrap(), "csv");
    }
}

#[cfg(test)]
mod annotation_tests {
    //! Verify M04: every tool carries per-tool Annotations (readOnlyHint,
    //! destructiveHint, idempotentHint, openWorldHint) plus a title and a
    //! per-tool description carrying usage guidance. The `#[tool(...)]` macro
    //! generates a `<name>_tool_attr()` associated function returning the
    //! `rmcp::model::Tool` metadata; we assert on those.

    use rmcp::model::ToolAnnotations;

    use super::DocumentsServer;

    /// Expected annotations for every read-only extraction tool.
    fn expect_read_only(a: &Option<ToolAnnotations>, tool: &str) {
        let ann = a
            .as_ref()
            .unwrap_or_else(|| panic!("{tool}: missing annotations"));
        assert_eq!(ann.read_only_hint, Some(true), "{tool}: readOnlyHint");
        assert_eq!(ann.destructive_hint, Some(false), "{tool}: destructiveHint");
        assert_eq!(ann.idempotent_hint, Some(true), "{tool}: idempotentHint");
        assert_eq!(ann.open_world_hint, Some(false), "{tool}: openWorldHint");
        assert!(
            ann.title.as_deref().is_some_and(|t| !t.is_empty()),
            "{tool}: annotations.title must be a non-empty human-readable title"
        );
    }

    /// Expected: a non-empty `description` (the per-tool guidance channel).
    fn expect_description(d: &Option<std::borrow::Cow<'static, str>>, tool: &str) {
        assert!(
            d.as_deref().is_some_and(|s| !s.is_empty()),
            "{tool}: description must carry per-tool guidance"
        );
    }

    /// Expected annotations for a **mutating** create tool (SPEC §16.8).
    fn expect_write(a: &Option<ToolAnnotations>, tool: &str) {
        let ann = a
            .as_ref()
            .unwrap_or_else(|| panic!("{tool}: missing annotations"));
        assert_eq!(ann.read_only_hint, Some(false), "{tool}: readOnlyHint");
        assert_eq!(ann.destructive_hint, Some(true), "{tool}: destructiveHint");
        assert_eq!(ann.idempotent_hint, Some(true), "{tool}: idempotentHint");
        assert_eq!(ann.open_world_hint, Some(true), "{tool}: openWorldHint");
        assert!(
            ann.title.as_deref().is_some_and(|t| !t.is_empty()),
            "{tool}: annotations.title must be non-empty"
        );
    }

    #[test]
    fn all_tools_carry_read_only_annotations() {
        let tools = [
            DocumentsServer::classify_document_tool_attr(),
            DocumentsServer::pdf_info_tool_attr(),
            DocumentsServer::pdf_extract_markdown_tool_attr(),
            DocumentsServer::doc_info_tool_attr(),
            DocumentsServer::doc_extract_markdown_tool_attr(),
            DocumentsServer::docx_info_tool_attr(),
            DocumentsServer::docx_extract_markdown_tool_attr(),
            DocumentsServer::rtf_info_tool_attr(),
            DocumentsServer::rtf_extract_markdown_tool_attr(),
            DocumentsServer::xls_info_tool_attr(),
            DocumentsServer::xls_extract_markdown_tool_attr(),
            DocumentsServer::xlsx_info_tool_attr(),
            DocumentsServer::xlsx_extract_markdown_tool_attr(),
            DocumentsServer::ppt_info_tool_attr(),
            DocumentsServer::ppt_extract_markdown_tool_attr(),
            DocumentsServer::pptx_info_tool_attr(),
            DocumentsServer::pptx_extract_markdown_tool_attr(),
            DocumentsServer::csv_info_tool_attr(),
            DocumentsServer::csv_extract_markdown_tool_attr(),
        ];

        assert_eq!(tools.len(), 19, "19 read-only tools must be covered");
        for tool in &tools {
            let name = tool.name.to_string();
            expect_read_only(&tool.annotations, &name);
            expect_description(&tool.description, &name);
        }
    }

    #[test]
    fn docx_create_carries_write_annotations() {
        // SPEC §16.8: the create tools are mutating — readOnlyHint:false,
        // destructiveHint:true (overwrite capability, S12), idempotentHint:true,
        // openWorldHint:true.
        let t = DocumentsServer::docx_create_tool_attr();
        assert_eq!(t.name.to_string(), "docx_create");
        expect_write(&t.annotations, "docx_create");
        expect_description(&t.description, "docx_create");
    }

    #[test]
    fn all_tool_descriptions_name_a_guidance_uri() {
        // M08(c)/N48: because the server implements the `resources` capability,
        // every tool's `description` must name the relevant guidance resource
        // URI(s) so a model-host reading only `tools/list` can discover guidance
        // over the protocol (no external file).
        let tools = [
            DocumentsServer::classify_document_tool_attr(),
            DocumentsServer::pdf_info_tool_attr(),
            DocumentsServer::pdf_extract_markdown_tool_attr(),
            DocumentsServer::doc_info_tool_attr(),
            DocumentsServer::doc_extract_markdown_tool_attr(),
            DocumentsServer::docx_info_tool_attr(),
            DocumentsServer::docx_extract_markdown_tool_attr(),
            DocumentsServer::rtf_info_tool_attr(),
            DocumentsServer::rtf_extract_markdown_tool_attr(),
            DocumentsServer::xls_info_tool_attr(),
            DocumentsServer::xls_extract_markdown_tool_attr(),
            DocumentsServer::xlsx_info_tool_attr(),
            DocumentsServer::xlsx_extract_markdown_tool_attr(),
            DocumentsServer::ppt_info_tool_attr(),
            DocumentsServer::ppt_extract_markdown_tool_attr(),
            DocumentsServer::pptx_info_tool_attr(),
            DocumentsServer::pptx_extract_markdown_tool_attr(),
            DocumentsServer::csv_info_tool_attr(),
            DocumentsServer::csv_extract_markdown_tool_attr(),
            DocumentsServer::docx_create_tool_attr(),
        ];
        assert_eq!(tools.len(), 20, "all 20 tools must be covered");
        for tool in &tools {
            let name = tool.name.to_string();
            let desc = tool
                .description
                .as_deref()
                .unwrap_or_else(|| panic!("{name}: missing description"));
            assert!(
                desc.contains("docs://"),
                "{name}: description must name a guidance resource URI: {desc}"
            );
        }
        // The one mutating tool should additionally point at the security resource.
        let create = DocumentsServer::docx_create_tool_attr();
        let desc = create.description.as_deref().unwrap();
        assert!(
            desc.contains("docs://security"),
            "docx_create: description should reference docs://security: {desc}"
        );
    }
}

#[cfg(test)]
mod coverage_tests {
    //! Focused tests closing remaining coverage gaps in the tool handlers:
    //! every handler's source-from-params error branch, every handler's
    //! use-case error branch, the JSON pages-needing-OCR closures, and the
    //! to_range `Some` branch.

    use std::sync::Arc;

    use crate::application::{
        ClassifyDocumentUseCase, CsvUseCase, PdfUseCase, PresentationUseCase, SpreadsheetUseCase,
        TextDocUseCase,
    };
    use crate::domain::document::{Classification, DocumentKind, PageClassification, PdfType};
    use crate::domain::error::ExtractionError;
    use crate::domain::meta::{
        CsvInfo, PdfInfo, PresentationInfo, SpreadsheetInfo, TextDocumentInfo,
    };
    use crate::domain::ports::{
        CsvReader, DocumentExtractor, OcrProvider, PdfPageRenderer, PdfTextSource,
        PresentationReader, SpreadsheetReader, TextDocumentReader,
    };
    use crate::domain::result::{ExtractionResult, PageBitmap, Source};
    use base64::Engine as _;
    use rmcp::handler::server::wrapper::Parameters;

    use super::*;
    use crate::interface::tools::{
        ClassifyParams, CsvExtractParams, CsvInfoParams, PdfExtractParams, PdfInfoParams,
        PresentationExtractParams, PresentationInfoParams, SpreadsheetExtractParams,
        SpreadsheetInfoParams, TextExtractParams, TextInfoParams,
    };

    fn b64(p: &[u8]) -> Option<String> {
        Some(base64::engine::general_purpose::STANDARD.encode(p))
    }

    #[derive(Clone)]
    struct FCls {
        kind: DocumentKind,
        pages: Vec<usize>,
        err: Option<ExtractionError>,
    }
    impl DocumentExtractor for FCls {
        fn classify(&self, _s: &Source) -> Result<Classification, ExtractionError> {
            if let Some(e) = &self.err {
                return Err(e.clone());
            }
            let pt = if self.kind == DocumentKind::Pdf {
                Some(PdfType::Mixed)
            } else {
                None
            };
            let pages = self
                .pages
                .iter()
                .map(|&i| PageClassification::new(i, true, 0.9))
                .collect();
            Ok(Classification {
                kind: self.kind,
                pdf_type: pt,
                pages_needing_ocr: pages,
            })
        }
        fn extract_text(&self, _s: &Source) -> Result<ExtractionResult, ExtractionError> {
            Ok(ExtractionResult::markdown_only(self.kind, None, "f".into()))
        }
    }

    struct FOcr;
    impl OcrProvider for FOcr {
        fn ocr_page(&self, _b: &PageBitmap) -> Result<String, ExtractionError> {
            Err(ExtractionError::OcrUnavailable("n".into()))
        }
    }
    struct FRender;
    impl PdfPageRenderer for FRender {
        fn render_page(
            &self,
            _p: &[u8],
            _i: usize,
            _d: u32,
        ) -> Result<PageBitmap, ExtractionError> {
            Err(ExtractionError::Internal("r".into()))
        }
    }
    struct FText;
    impl PdfTextSource for FText {
        fn pdf_info(&self, _s: &Source) -> Result<PdfInfo, ExtractionError> {
            Ok(PdfInfo {
                page_count: 1,
                pdf_type: PdfType::TextBased,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_pages(
            &self,
            _s: &Source,
            _p: &[usize],
        ) -> Result<Vec<crate::domain::result::ExtractedPage>, ExtractionError> {
            Ok(_p
                .iter()
                .map(|&p| crate::domain::result::ExtractedPage::local(p, "x".to_string()))
                .collect())
        }
    }
    struct FTextReader;
    impl TextDocumentReader for FTextReader {
        fn text_info(&self, _s: &Source) -> Result<TextDocumentInfo, ExtractionError> {
            Ok(TextDocumentInfo {
                word_count: 1,
                char_count: 4,
            })
        }
        fn extract_text(&self, _s: &Source) -> Result<String, ExtractionError> {
            Ok("md".into())
        }
    }
    struct FSheet;
    impl SpreadsheetReader for FSheet {
        fn spreadsheet_info(&self, _s: &Source) -> Result<SpreadsheetInfo, ExtractionError> {
            Ok(SpreadsheetInfo {
                sheets: vec![crate::domain::meta::SheetInfo {
                    name: "S1".into(),
                    rows: Some(1),
                    cols: Some(1),
                }],
            })
        }
        fn extract_sheet(
            &self,
            _s: &Source,
            _sh: Option<&str>,
            _r: Option<std::ops::Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("tbl".into())
        }
    }
    struct FPres;
    impl PresentationReader for FPres {
        fn presentation_info(&self, _s: &Source) -> Result<PresentationInfo, ExtractionError> {
            Ok(PresentationInfo { slide_count: 1 })
        }
        fn extract_presentation(
            &self,
            _s: &Source,
            _r: Option<std::ops::Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("sld".into())
        }
    }
    struct FCsv;
    impl CsvReader for FCsv {
        fn csv_info(&self, _s: &Source) -> Result<CsvInfo, ExtractionError> {
            Ok(CsvInfo {
                row_count: 1,
                column_count: 2,
                header: vec!["a".into(), "b".into()],
            })
        }
        fn extract_csv(
            &self,
            _s: &Source,
            _r: Option<std::ops::Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("csv".into())
        }
    }

    fn build(
        kind: DocumentKind,
        pages: Vec<usize>,
        err: Option<ExtractionError>,
    ) -> DocumentsServer {
        let e = Arc::new(FCls { kind, pages, err });
        let classify = ClassifyDocumentUseCase::new(e.clone());
        let pdf = PdfUseCase::new(
            e.clone(),
            Arc::new(FText),
            Arc::new(FRender),
            Arc::new(FOcr),
        );
        let td = TextDocUseCase::new(e.clone(), Arc::new(FTextReader));
        let ss = SpreadsheetUseCase::new(e.clone(), Arc::new(FSheet));
        let pr = PresentationUseCase::new(e.clone(), Arc::new(FPres));
        let cv = CsvUseCase::new(e, Arc::new(FCsv));
        DocumentsServer::new(classify, pdf, td, ss, pr, cv, CreateDocumentUseCase::new())
    }

    #[tokio::test]
    async fn all_missing_handlers_round_trip() {
        // The delegation bodies of doc_info / doc_extract / rtf_info /
        // rtf_extract / xls_info / xls_extract / ppt_info / ppt_extract and the
        // csv_info success path.
        let s_doc = build(DocumentKind::Doc, vec![], None);
        assert_eq!(
            s_doc
                .doc_info(Parameters(TextInfoParams {
                    path: "x".into(),
                    bytes: b64(b"x")
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );
        assert_eq!(
            s_doc
                .doc_extract_markdown(Parameters(TextExtractParams {
                    path: "x".into(),
                    bytes: b64(b"x"),
                    word_from: None,
                    word_to: None
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );

        let s_rtf = build(DocumentKind::Rtf, vec![], None);
        assert_eq!(
            s_rtf
                .rtf_info(Parameters(TextInfoParams {
                    path: "x".into(),
                    bytes: b64(b"x")
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );
        assert_eq!(
            s_rtf
                .rtf_extract_markdown(Parameters(TextExtractParams {
                    path: "x".into(),
                    bytes: b64(b"x"),
                    word_from: None,
                    word_to: None
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );

        let s_xls = build(DocumentKind::Xls, vec![], None);
        assert_eq!(
            s_xls
                .xls_info(Parameters(SpreadsheetInfoParams {
                    path: "x".into(),
                    bytes: b64(b"x")
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );
        assert_eq!(
            s_xls
                .xls_extract_markdown(Parameters(SpreadsheetExtractParams {
                    path: "x".into(),
                    bytes: b64(b"x"),
                    sheet: None,
                    row_from: None,
                    row_to: None
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );

        let s_ppt = build(DocumentKind::Ppt, vec![], None);
        assert_eq!(
            s_ppt
                .ppt_info(Parameters(PresentationInfoParams {
                    path: "x".into(),
                    bytes: b64(b"x")
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );
        assert_eq!(
            s_ppt
                .ppt_extract_markdown(Parameters(PresentationExtractParams {
                    path: "x".into(),
                    bytes: b64(b"x"),
                    slide_from: None,
                    slide_to: None
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );

        let s_csv = build(DocumentKind::Csv, vec![], None);
        assert_eq!(
            s_csv
                .csv_info(Parameters(CsvInfoParams {
                    path: "x".into(),
                    bytes: b64(b"x")
                }))
                .await
                .unwrap()
                .is_error,
            Some(false)
        );
    }

    #[tokio::test]
    async fn handlers_reject_invalid_base64_as_tool_error() {
        // Every handler's `source_from_params` error branch: invalid base64
        // bytes -> tool-level error (not a panic).
        let s = build(DocumentKind::Pdf, vec![], None);
        let bad = Some("!!!not-base64!!!".to_string());

        assert_eq!(
            s.classify_document(Parameters(ClassifyParams {
                path: "x".into(),
                bytes: bad.clone()
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.pdf_info(Parameters(PdfInfoParams {
                path: "x".into(),
                bytes: bad.clone()
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.pdf_extract_markdown(Parameters(PdfExtractParams {
                path: "x".into(),
                bytes: bad.clone(),
                page_from: None,
                page_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.text_info(
                &TextInfoParams {
                    path: "x".into(),
                    bytes: bad.clone()
                },
                DocumentKind::Pdf,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.text_extract(
                &TextExtractParams {
                    path: "x".into(),
                    bytes: bad.clone(),
                    word_from: None,
                    word_to: None
                },
                DocumentKind::Pdf,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.spreadsheet_info(
                &SpreadsheetInfoParams {
                    path: "x".into(),
                    bytes: bad.clone()
                },
                DocumentKind::Pdf,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.spreadsheet_extract(
                &SpreadsheetExtractParams {
                    path: "x".into(),
                    bytes: bad.clone(),
                    sheet: None,
                    row_from: None,
                    row_to: None
                },
                DocumentKind::Pdf,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.presentation_info(
                &PresentationInfoParams {
                    path: "x".into(),
                    bytes: bad.clone()
                },
                DocumentKind::Pdf,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.presentation_extract(
                &PresentationExtractParams {
                    path: "x".into(),
                    bytes: bad.clone(),
                    slide_from: None,
                    slide_to: None
                },
                DocumentKind::Pdf,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.csv_info(Parameters(CsvInfoParams {
                path: "x".into(),
                bytes: bad.clone()
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.csv_extract_markdown(Parameters(CsvExtractParams {
                path: "x".into(),
                bytes: bad,
                row_from: None,
                row_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
    }

    #[tokio::test]
    async fn handlers_reject_when_classifier_fails_as_tool_error() {
        // Every handler's use-case error branch: a classifier failure becomes a
        // tool-level error.
        let s = build(
            DocumentKind::Pdf,
            vec![],
            Some(ExtractionError::Malformed("boom".into())),
        );
        let ok = b64(b"x");

        assert_eq!(
            s.classify_document(Parameters(ClassifyParams {
                path: "x".into(),
                bytes: ok.clone()
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.pdf_info(Parameters(PdfInfoParams {
                path: "x".into(),
                bytes: ok.clone()
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.pdf_extract_markdown(Parameters(PdfExtractParams {
                path: "x".into(),
                bytes: ok.clone(),
                page_from: None,
                page_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.text_info(
                &TextInfoParams {
                    path: "x".into(),
                    bytes: ok.clone()
                },
                DocumentKind::Doc,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.text_extract(
                &TextExtractParams {
                    path: "x".into(),
                    bytes: ok.clone(),
                    word_from: None,
                    word_to: None
                },
                DocumentKind::Doc,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.spreadsheet_info(
                &SpreadsheetInfoParams {
                    path: "x".into(),
                    bytes: ok.clone()
                },
                DocumentKind::Xls,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.spreadsheet_extract(
                &SpreadsheetExtractParams {
                    path: "x".into(),
                    bytes: ok.clone(),
                    sheet: None,
                    row_from: None,
                    row_to: None
                },
                DocumentKind::Xls,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.presentation_info(
                &PresentationInfoParams {
                    path: "x".into(),
                    bytes: ok.clone()
                },
                DocumentKind::Ppt,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.presentation_extract(
                &PresentationExtractParams {
                    path: "x".into(),
                    bytes: ok.clone(),
                    slide_from: None,
                    slide_to: None
                },
                DocumentKind::Ppt,
            )
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.csv_info(Parameters(CsvInfoParams {
                path: "x".into(),
                bytes: ok.clone()
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
        assert_eq!(
            s.csv_extract_markdown(Parameters(CsvExtractParams {
                path: "x".into(),
                bytes: ok,
                row_from: None,
                row_to: None
            }))
            .await
            .unwrap()
            .is_error,
            Some(true)
        );
    }

    #[tokio::test]
    async fn classify_and_pdf_info_include_ocr_pages_json() {
        // A classifier with pages needing OCR populates the JSON arrays (the
        // map closures in classify_document and pdf_info).
        let s = build(DocumentKind::Pdf, vec![0, 1], None);
        let ok = b64(b"x");

        let cls = s
            .classify_document(Parameters(ClassifyParams {
                path: "x".into(),
                bytes: ok.clone(),
            }))
            .await
            .unwrap();
        assert_eq!(cls.is_error, Some(false));
        let t = cls.content[0].as_text().unwrap().text.clone();
        // The non-empty pages_needing_ocr array is serialized, proving the map
        // closure ran.
        assert!(t.contains("\"needs_ocr\""));
        assert!(t.contains("\"page_index\": 1"));

        // pdf_info's pages come from the PdfTextSource, not the classifier, so
        // use a text source that reports pages needing OCR to exercise the
        // pdf_info map closure.
        struct FTextPages;
        impl PdfTextSource for FTextPages {
            fn pdf_info(&self, _s: &Source) -> Result<PdfInfo, ExtractionError> {
                Ok(PdfInfo {
                    page_count: 2,
                    pdf_type: PdfType::Mixed,
                    pages_needing_ocr: vec![
                        PageClassification::new(0, true, 0.9),
                        PageClassification::new(1, true, 0.9),
                    ],
                })
            }
            fn extract_pages(
                &self,
                _s: &Source,
                _p: &[usize],
            ) -> Result<Vec<crate::domain::result::ExtractedPage>, ExtractionError> {
                Ok(Vec::new())
            }
        }
        let e = Arc::new(FCls {
            kind: DocumentKind::Pdf,
            pages: vec![],
            err: None,
        });
        let s_info = DocumentsServer::new(
            ClassifyDocumentUseCase::new(e.clone()),
            PdfUseCase::new(
                e.clone(),
                Arc::new(FTextPages),
                Arc::new(FRender),
                Arc::new(FOcr),
            ),
            TextDocUseCase::new(e.clone(), Arc::new(FTextReader)),
            SpreadsheetUseCase::new(e.clone(), Arc::new(FSheet)),
            PresentationUseCase::new(e.clone(), Arc::new(FPres)),
            CsvUseCase::new(e, Arc::new(FCsv)),
            CreateDocumentUseCase::new(),
        );
        let info = s_info
            .pdf_info(Parameters(PdfInfoParams {
                path: "x".into(),
                bytes: ok,
            }))
            .await
            .unwrap();
        assert_eq!(info.is_error, Some(false));
        let t = info.content[0].as_text().unwrap().text.clone();
        assert!(t.contains("\"needs_ocr\""));
        assert!(t.contains("\"page_index\": 1"));

        // Exercise the local FTextPages::extract_pages body (returns empty).
        let pages = FTextPages
            .extract_pages(&Source::Bytes(vec![1]), &[0])
            .unwrap();
        assert!(pages.is_empty());
    }

    #[tokio::test]
    async fn extract_with_some_range_uses_to_range() {
        // Passing a page_from/page_to exercises the `to_range` Some branch.
        let s = build(DocumentKind::Pdf, vec![], None);
        let res = s
            .pdf_extract_markdown(Parameters(PdfExtractParams {
                path: "x".into(),
                bytes: b64(b"x"),
                page_from: Some(0),
                page_to: Some(1),
            }))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
    }

    #[test]
    fn to_range_handles_all_bound_combinations() {
        // Kills the `to_range -> None` and `from.is_none() && to.is_none() ->
        // ||` mutants: only both-None yields None; any single bound yields a
        // range with the other defaulted.
        assert_eq!(to_range(None, None), None);
        assert_eq!(to_range(Some(1), Some(3)), Some(1..3));
        assert_eq!(to_range(Some(1), None), Some(1..usize::MAX));
        assert_eq!(to_range(None, Some(3)), Some(0..3));
    }

    #[test]
    fn coverage_fake_ports_are_exercised() {
        // Cover the remaining fake port bodies in this module.
        let bmp = PageBitmap::new(1, 1, 1, vec![0]).unwrap();
        assert!(FOcr.ocr_page(&bmp).is_err());
        assert!(FRender.render_page(b"x", 0, 72).is_err());

        let src = Source::Bytes(vec![1]);
        assert!(
            FCls {
                kind: DocumentKind::Csv,
                pages: vec![],
                err: None
            }
            .extract_text(&src)
            .is_ok()
        );
        assert!(FText.extract_pages(&src, &[0]).is_ok());
        assert!(FTextReader.text_info(&src).is_ok());
        assert!(FSheet.spreadsheet_info(&src).is_ok());
        assert!(FPres.presentation_info(&src).is_ok());
        assert!(FCsv.csv_info(&src).is_ok());
    }
}

#[cfg(test)]
mod create_tests {
    //! Interface-level tests for the write tools (docx_create). The use case is
    //! driven with a fake `DocumentWriter`; persistence goes through the real
    //! `file_writer` so the O_EXCL / ALLOW_WRITE_DIR / atomicity guarantees are
    //! exercised end to end.

    use std::sync::{Arc, Mutex};

    use crate::application::{
        ClassifyDocumentUseCase, CreateDocumentUseCase, CsvUseCase, PdfUseCase,
        PresentationUseCase, SpreadsheetUseCase, TextDocUseCase,
    };
    use crate::domain::document::{Classification, DocumentKind, PdfType};
    use crate::domain::error::ExtractionError;
    use crate::domain::result::{PageBitmap, Source};
    use crate::domain::write::{DocumentContent, DocumentSpec, DocumentWriter};
    use rmcp::handler::server::wrapper::Parameters;

    use super::*;
    use crate::config::ENV_LOCK;
    use crate::interface::tools::DocxCreateParams;

    #[derive(Clone)]
    struct FakeClassifier {
        kind: DocumentKind,
    }
    impl crate::domain::ports::DocumentExtractor for FakeClassifier {
        fn classify(&self, _s: &Source) -> Result<Classification, ExtractionError> {
            let pdf_type = if self.kind == DocumentKind::Pdf {
                Some(PdfType::TextBased)
            } else {
                None
            };
            Ok(Classification {
                kind: self.kind,
                pdf_type,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_text(
            &self,
            _s: &Source,
        ) -> Result<crate::domain::result::ExtractionResult, ExtractionError> {
            Ok(crate::domain::result::ExtractionResult::markdown_only(
                self.kind,
                None,
                "f".into(),
            ))
        }
    }
    struct FakeOcr;
    impl crate::domain::ports::OcrProvider for FakeOcr {
        fn ocr_page(&self, _b: &PageBitmap) -> Result<String, ExtractionError> {
            Err(ExtractionError::OcrUnavailable("n".into()))
        }
    }
    struct FakeRender;
    impl crate::domain::ports::PdfPageRenderer for FakeRender {
        fn render_page(
            &self,
            _p: &[u8],
            _i: usize,
            _d: u32,
        ) -> Result<PageBitmap, ExtractionError> {
            Err(ExtractionError::Internal("r".into()))
        }
    }
    struct FakePdfText;
    impl crate::domain::ports::PdfTextSource for FakePdfText {
        fn pdf_info(&self, _s: &Source) -> Result<crate::domain::meta::PdfInfo, ExtractionError> {
            Ok(crate::domain::meta::PdfInfo {
                page_count: 1,
                pdf_type: PdfType::TextBased,
                pages_needing_ocr: Vec::new(),
            })
        }
        fn extract_pages(
            &self,
            _s: &Source,
            _p: &[usize],
        ) -> Result<Vec<crate::domain::result::ExtractedPage>, ExtractionError> {
            Ok(Vec::new())
        }
    }
    struct FakeTextReader;
    impl crate::domain::ports::TextDocumentReader for FakeTextReader {
        fn text_info(
            &self,
            _s: &Source,
        ) -> Result<crate::domain::meta::TextDocumentInfo, ExtractionError> {
            Ok(crate::domain::meta::TextDocumentInfo {
                word_count: 1,
                char_count: 4,
            })
        }
        fn extract_text(&self, _s: &Source) -> Result<String, ExtractionError> {
            Ok("md".into())
        }
    }
    struct FakeSheet;
    impl crate::domain::ports::SpreadsheetReader for FakeSheet {
        fn spreadsheet_info(
            &self,
            _s: &Source,
        ) -> Result<crate::domain::meta::SpreadsheetInfo, ExtractionError> {
            Ok(crate::domain::meta::SpreadsheetInfo { sheets: vec![] })
        }
        fn extract_sheet(
            &self,
            _s: &Source,
            _sh: Option<&str>,
            _r: Option<std::ops::Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("tbl".into())
        }
    }
    struct FakePres;
    impl crate::domain::ports::PresentationReader for FakePres {
        fn presentation_info(
            &self,
            _s: &Source,
        ) -> Result<crate::domain::meta::PresentationInfo, ExtractionError> {
            Ok(crate::domain::meta::PresentationInfo { slide_count: 1 })
        }
        fn extract_presentation(
            &self,
            _s: &Source,
            _r: Option<std::ops::Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("sld".into())
        }
    }
    struct FakeCsv;
    impl crate::domain::ports::CsvReader for FakeCsv {
        fn csv_info(&self, _s: &Source) -> Result<crate::domain::meta::CsvInfo, ExtractionError> {
            Ok(crate::domain::meta::CsvInfo {
                row_count: 1,
                column_count: 2,
                header: vec!["a".into(), "b".into()],
            })
        }
        fn extract_csv(
            &self,
            _s: &Source,
            _r: Option<std::ops::Range<usize>>,
        ) -> Result<String, ExtractionError> {
            Ok("csv".into())
        }
    }

    #[derive(Clone)]
    struct FakeWriter {
        result: Result<Vec<u8>, ExtractionError>,
        last_spec: Arc<Mutex<Option<DocumentSpec>>>,
    }
    impl DocumentWriter for FakeWriter {
        fn write(&self, spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError> {
            *self.last_spec.lock().unwrap() = Some(spec.clone());
            self.result.clone()
        }
    }

    fn build(create: CreateDocumentUseCase) -> DocumentsServer {
        let ext = Arc::new(FakeClassifier {
            kind: DocumentKind::Docx,
        });
        let classify = ClassifyDocumentUseCase::new(ext.clone());
        let pdf = PdfUseCase::new(
            ext.clone(),
            Arc::new(FakePdfText),
            Arc::new(FakeRender),
            Arc::new(FakeOcr),
        );
        let text_doc = TextDocUseCase::new(ext.clone(), Arc::new(FakeTextReader));
        let spreadsheet = SpreadsheetUseCase::new(ext.clone(), Arc::new(FakeSheet));
        let presentation = PresentationUseCase::new(ext.clone(), Arc::new(FakePres));
        let csv = CsvUseCase::new(ext, Arc::new(FakeCsv));
        DocumentsServer::new(
            classify,
            pdf,
            text_doc,
            spreadsheet,
            presentation,
            csv,
            create,
        )
    }

    fn params(path: String, content: &str, overwrite: bool) -> DocxCreateParams {
        DocxCreateParams {
            path,
            content: content.into(),
            title: Some("T".into()),
            author: None,
            overwrite,
        }
    }

    // Holding the shared ENV_LOCK across the single await is intentional (the
    // async handler reads ALLOW_WRITE_DIR at call time); safe under the default
    // current-thread tokio test runtime.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_writes_file_and_returns_structured_json() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mcp-create-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap()) };

        let last_spec = Arc::new(Mutex::new(None));
        let mut create = CreateDocumentUseCase::new();
        create
            .register(
                DocumentKind::Docx,
                Arc::new(FakeWriter {
                    result: Ok(vec![1, 2, 3]),
                    last_spec: last_spec.clone(),
                }),
            )
            .unwrap();
        let s = build(create);
        let dest = dir.join("out.docx");
        let res = s
            .docx_create(Parameters(params(
                dest.to_string_lossy().into_owned(),
                "Hello",
                false,
            )))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
        let sc = res.structured_content.as_ref().expect("structured");
        assert_eq!(sc["kind"], rmcp::serde_json::json!("docx"));
        assert_eq!(sc["overwritten"], rmcp::serde_json::json!(false));
        assert!(sc["bytes_written"].as_str().is_some());
        assert_eq!(std::fs::read(&dest).unwrap(), vec![1, 2, 3]);
        // The writer received the correct spec.
        let spec = last_spec.lock().unwrap().clone().unwrap();
        assert_eq!(spec.kind, DocumentKind::Docx);
        assert_eq!(spec.content, DocumentContent::Prose("Hello".into()));

        std::fs::remove_dir_all(&dir).unwrap();
        unsafe { std::env::remove_var("ALLOW_WRITE_DIR") };
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_writer_error_is_tool_error() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut create = CreateDocumentUseCase::new();
        create
            .register(
                DocumentKind::Docx,
                Arc::new(FakeWriter {
                    result: Err(ExtractionError::Write("boom".into())),
                    last_spec: Arc::new(Mutex::new(None)),
                }),
            )
            .unwrap();
        let s = build(create);
        let res = s
            .docx_create(Parameters(params("/tmp/x.docx".into(), "x", false)))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(
            res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("write error")
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_no_writer_is_tool_error() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Empty use case: no Docx writer registered -> Unsupported tool error.
        let s = build(CreateDocumentUseCase::new());
        let res = s
            .docx_create(Parameters(params("/tmp/x.docx".into(), "x", false)))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(
            res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("unsupported")
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_refuses_overwrite_without_flag() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mcp-create-ow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap()) };

        let mut create = CreateDocumentUseCase::new();
        create
            .register(
                DocumentKind::Docx,
                Arc::new(FakeWriter {
                    result: Ok(vec![9]),
                    last_spec: Arc::new(Mutex::new(None)),
                }),
            )
            .unwrap();
        let s = build(create);
        let dest = dir.join("out.docx");
        std::fs::write(&dest, b"old").unwrap();

        // overwrite=false on an existing file -> tool-level Io error; file untouched.
        let res = s
            .docx_create(Parameters(params(
                dest.to_string_lossy().into_owned(),
                "x",
                false,
            )))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(
            res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("destination exists")
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");

        // overwrite=true -> success and replaced.
        let res = s
            .docx_create(Parameters(params(
                dest.to_string_lossy().into_owned(),
                "x",
                true,
            )))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false));
        assert_eq!(
            res.structured_content.unwrap()["overwritten"],
            rmcp::serde_json::json!(true)
        );
        assert_eq!(std::fs::read(&dest).unwrap(), vec![9]);

        std::fs::remove_dir_all(&dir).unwrap();
        unsafe { std::env::remove_var("ALLOW_WRITE_DIR") };
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_fails_closed_when_write_dir_unconfigured() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::remove_var("ALLOW_WRITE_DIR") };
        unsafe { std::env::remove_var("ALLOW_ROOT_DIR") };
        let mut create = CreateDocumentUseCase::new();
        create
            .register(
                DocumentKind::Docx,
                Arc::new(FakeWriter {
                    result: Ok(vec![1]),
                    last_spec: Arc::new(Mutex::new(None)),
                }),
            )
            .unwrap();
        let s = build(create);
        let res = s
            .docx_create(Parameters(params("/tmp/x.docx".into(), "x", false)))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(
            res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("writes are disabled")
        );
    }

    // НФ#3: `encode_write_output` (which encodes AND enforces MAX_RETURN_CHARS)
    // must run BEFORE persistence, so an oversized result never leaves a file
    // behind. Writer returns vec![1,2,3,4] -> base64 "AQIDBA==" = 8 chars.

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_oversized_output_errors_and_does_not_persist() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mcp-create-ovr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap()) };
        // base64 (8 chars) exceeds MAX_RETURN_CHARS=5 -> ResourceLimit.
        unsafe { std::env::set_var("MAX_RETURN_CHARS", "5") };

        let mut create = CreateDocumentUseCase::new();
        create
            .register(
                DocumentKind::Docx,
                Arc::new(FakeWriter {
                    result: Ok(vec![1, 2, 3, 4]),
                    last_spec: Arc::new(Mutex::new(None)),
                }),
            )
            .unwrap();
        let s = build(create);
        let dest = dir.join("out.docx");
        let res = s
            .docx_create(Parameters(params(
                dest.to_string_lossy().into_owned(),
                "x",
                false,
            )))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(true));
        assert!(
            res.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("MAX_RETURN_CHARS"),
            "expected a ResourceLimit message"
        );
        assert!(
            !dest.exists(),
            "НФ#3: oversized output must NOT persist a file"
        );

        std::fs::remove_dir_all(&dir).unwrap();
        unsafe { std::env::remove_var("MAX_RETURN_CHARS") };
        unsafe { std::env::remove_var("ALLOW_WRITE_DIR") };
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn docx_create_exact_cap_persists_and_over_cap_errors() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("mcp-create-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("ALLOW_WRITE_DIR", dir.to_str().unwrap()) };
        // Writer output base64 is exactly 8 chars ("AQIDBA==").

        let build_with = |result: Vec<u8>| {
            let mut create = CreateDocumentUseCase::new();
            create
                .register(
                    DocumentKind::Docx,
                    Arc::new(FakeWriter {
                        result: Ok(result),
                        last_spec: Arc::new(Mutex::new(None)),
                    }),
                )
                .unwrap();
            build(create)
        };

        // Boundary (kills `>` -> `>=` on encode_write_output): base64 length
        // EXACTLY equals MAX_RETURN_CHARS -> persists.
        unsafe { std::env::set_var("MAX_RETURN_CHARS", "8") };
        let s = build_with(vec![1, 2, 3, 4]);
        let dest = dir.join("exact.docx");
        let res = s
            .docx_create(Parameters(params(
                dest.to_string_lossy().into_owned(),
                "x",
                false,
            )))
            .await
            .unwrap();
        assert_eq!(res.is_error, Some(false), "exact-cap output must persist");
        assert_eq!(std::fs::read(&dest).unwrap(), vec![1, 2, 3, 4]);

        // Over-cap: base64 length (8) > MAX_RETURN_CHARS=7 -> error, no file.
        unsafe { std::env::set_var("MAX_RETURN_CHARS", "7") };
        let s2 = build_with(vec![1, 2, 3, 4]);
        let dest2 = dir.join("over.docx");
        let res2 = s2
            .docx_create(Parameters(params(
                dest2.to_string_lossy().into_owned(),
                "x",
                false,
            )))
            .await
            .unwrap();
        assert_eq!(res2.is_error, Some(true));
        assert!(
            res2.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("MAX_RETURN_CHARS")
        );
        assert!(!dest2.exists());

        std::fs::remove_dir_all(&dir).unwrap();
        unsafe { std::env::remove_var("MAX_RETURN_CHARS") };
        unsafe { std::env::remove_var("ALLOW_WRITE_DIR") };
    }
}
