# Technical Specification — `mcp-documents`

> An MCP (Model Context Protocol) server that extracts clean text and Markdown from documents.

- **Language:** Rust
- **Runtime:** `tokio` (async)
- **Architecture:** DDD / Clean Architecture (ports & adapters)
- **Status:** Per-format tool surface — PDF text extraction (incl. OCR for scanned PDFs) **plus** MS Office / RTF / CSV, with a dedicated adapter per format.

---

## 1. Goals

The server extracts clean text/Markdown from a broad set of document formats. The system must be able to:

1. **Classify** a document (PDF or any supported format) — for PDFs, identify `TextBased` / `Scanned` / `ImageBased` / `Mixed` **and** which pages require OCR, per page.
2. **Extract** text/Markdown per format: PDFs per-page (with OCR for scanned pages), spreadsheets per-sheet/row-range, presentations per-slide, CSV streaming, and word-processor formats by word range.
3. **OCR** scanned / image-only **PDF** pages via a pluggable OCR provider and **merge** the results back into a coherent document, interleaving text and OCR pages in page order (non-PDF formats go straight through their adapter, no OCR).
4. Expose these capabilities to MCP clients (e.g. Claude Code, opencode) over **stdio** as typed tools, in a **per-format** surface with Markdown-only output.
5. Maintain a **line-coverage target of ≥ 95% on the default build** (≥ 85% on the `ocr-native` build).

PDF+OCR was the founding capability; multi-format support is now a natural extension with a dedicated adapter per format.

## 2. Non-Goals

- ❌ No editing of existing documents, and no conversion *to* PDF beyond the planned `pdf_create` tool. **`docx` generation (`docx_create`) IS part of the shipped server** (see §16). The remaining **`xlsx`/`pptx`/`rtf`/`pdf` generation tools** (`xlsx_create`/`pptx_create`/`rtf_create`/`pdf_create`) are a **planned R3 feature** (§16, Phases 2–5). **Binary `.xls`/`.ppt` generation** remains out of scope (§16.2) — no binary OLE writing.
- ❌ No rendering / thumbnailing of pages (except the internal page→bitmap step needed for OCR).
- ❌ No network service / HTTP transport (stdio only for now).
- ❌ **No external OCR process or system OCR at runtime** — OCR runs via `tesseract-rs` with its `embed-tessdata` feature (Tesseract+Leptonica vendored and compiled at build time; language data **embedded in the binary**). Nothing is shelled out; no system `tesseract` / `libtesseract` / `libleptonica` / `tessdata` is required at runtime.
- ❌ No runtime system dependencies — the shipped artifact is a **single self-contained binary** (embedded OCR data; dynamically links glibc/libstdc++ only) with **zero** installed packages required.
- ❌ No persistence / caching of extracted documents (the only on-disk cache is the materialized tessdata for OCR, a regenerable cache).

## 3. Scope

### 3.1 PDF + OCR (foundation, implemented)

- PDF classification per page (`classify_document` for PDFs → PDF type + pages needing OCR; `pdf_info`).
- PDF → Markdown extraction, **per page** (`pdf_extract_markdown`), with a `page_from`/`page_to` range.
- OCR routing for scanned/image pages via the `OcrProvider` port + reference `TesseractOcrProvider` adapter (`tesseract-rs` with **embedded tessdata**, English + Russian).
- Real per-page PDF text + classification via **`pdf-inspector`** (directly, not through `anydoc`).
- MCP stdio server (`rmcp`).

### 3.2 Multi-format (R2, implemented)

- **Per-format tool surface:** for each of `pdf`, `doc`, `docx`, `rtf`, `xls`, `xlsx`, `ppt`, `pptx`, `csv` there is an `_info` tool (metadata) and an `_extract_markdown` tool (Markdown output), plus the single generic `classify_document`.
- **Dedicated adapters per format** (no single engine for everything):
  - **PDF** — `pdf-inspector` per-page text + classification; `pdf_render` rasterizer + OCR for scanned pages.
  - **CSV** — streaming `csv` adapter (memory < file size), `row_from`/`row_to`.
  - **xls / xlsx** — `calamine` sheets + row ranges; `.xls` vs `.xlsx` distinguished by **magic bytes**.
  - **ppt / pptx** — `.pptx` via `zip` + `quick-xml` slide parts (slide ranges); legacy binary `.ppt` via `anydoc` whole-document (no slide range).
  - **doc / docx / rtf** — word/char counting + `word_from`/`word_to` word ranges via `anydoc`, with a `MAX_RETURN_CHARS` safety net.
- **Routing:** PDF keeps the per-page classify → render → OCR → merge path; **non-PDF formats go straight through their dedicated adapter (no OCR)**.
- **Known limitation:** legacy binary `.ppt` is a whole-document unit (no per-slide addressing); ODF (`odt`/`ods`/`odp`) and EPUB have no dedicated `_info`/`_extract_markdown` tools (only classification + CLI whole-document fallback via `anydoc`).

### 3.3 Deployment type (M06 Local)

**Deployment type: Local (stdio-only)** — M06 Local. The server is launched as a stdio MCP server (default) or a standalone CLI; there is no HTTP transport and no `-mode http|stdio` flag (Local is effectively fixed to stdio). There is **no container image** — the binary is a Local (stdio-only) server run as a desktop process.

### 3.4 Transports & Auth decisions (M02/M03)

**Transport (M02):** **STDIO**, selected based on the task. This is a **Local (stdio-only)** server (M06): the only consumers are a local MCP client (editor / agent host) and the bundled CLI, both running on the same machine as a desktop process. There is no remote client, no network listener, and no cross-host concurrency, so an HTTP/SSE transport would add a network attack surface with no benefit. `rmcp`'s stdio transport is used; no HTTP flavour applies. There is no `-mode http|stdio` flag — Local is effectively fixed to stdio (§3.3).

**OAuth2 (M03):** **not used** — the server talks to **no external / upstream system** (no APIs, registries, or datastores; the only "external" surface is the local filesystem via `ALLOW_ROOT_DIR`). OAuth2 is meaningful only when granting delegated access to an upstream API that supports OAuth2-for-API; no such upstream exists here, so there is no OAuth2 flow, no tokens, and no credential handling. Access control is the filesystem scoping of `ALLOW_ROOT_DIR` plus the process user's OS permissions (S04, §10.1).

## 4. Library Choice

### 4.1 PDF engine: `pdf-inspector` (used directly)

For PDFs we use **`pdf-inspector` directly** rather than through `anydoc`, because we need **real per-page** text and per-page classification:

- `detect_pdf_type_mem_with_config` with `ScanStrategy::Full` classifies **every page**, so `TextBased` / `Scanned` / `ImageBased` / `Mixed` are accurate and the exact `pages_needing_ocr` list is known (enabling `page_from`/`page_to` ranges).
- `extract_text_with_positions_mem_pages` returns position-tagged text items grouped into per-page text, enabling true **Mixed**-PDF merging (text pages and OCR pages interleaved in page order).
- It is wrapped in panic isolation and its errors are mapped onto domain errors in the infrastructure layer.

`anydoc` remains the engine for the **non-PDF** paths (word-processor word counting, legacy binary `.ppt`, and the CLI/ODF/EPUB fallback).

#### 4.1.1 Why `anydoc` for the non-PDF fallback

`anydoc` was validated empirically against alternatives (7/7 real files converted, including legacy `.doc`/`.xls`/`.ppt`); `markitdown-rs` is rejected as primary (quality + robustness + legacy gaps). It remains the whole-document fallback for word/legacy formats and ODF/EPUB.

### 4.2 OCR engine choice: `tesseract-rs` (primary, feature-gated)

The MCP server must ship as a **single self-contained binary with ZERO runtime system dependencies** — no installed Tesseract, no `libtesseract`/`libleptonica`, no `tessdata` files on disk, and no external binary invoked. **`tesseract-rs`** (crate `tesseract-rs`, cafercangundogdu, v0.6.0, MIT) with its **`embed-tessdata`** feature satisfies this: Tesseract + Leptonica are **vendored and compiled from source at build time**, and the language data is **embedded into the binary**, so the runtime needs no system OCR and no `tessdata` directory.

**Feature gate — `ocr-native` (default OFF):** to keep local `cargo build`/`cargo test` **pure-Rust** (no C++ compiler / CMake / `rus.traineddata` needed), the heavy OCR dependency `tesseract-rs` is an **optional dependency** gated behind the cargo feature **`ocr-native`** (default OFF).

- **Default build (pure Rust):** `rmcp`, `anydoc`, `pdf-inspector`, `pdf-render`, `csv`, `calamine`, `zip`, `quick-xml`, `tokio`, `serde`, `schemars` — compiles and tests locally with **no C++ toolchain**.
- **With `--features ocr-native`:** enables `tesseract-rs` (`embed-tessdata`). The `TesseractOcrProvider` adapter is `#[cfg(feature="ocr-native")]`; when the feature is off, a `NoopOcrProvider` returns `ExtractionError::OcrUnavailable`, so the OCR routing compiles and behaves correctly in both configurations.
- **Full OCR binary** is built in CI with the feature on (via `make build`: sets `TESSERACT_EMBED_LANGUAGES=eng,rus`, pre-provisions `rus.traineddata`, and builds with `--features ocr-native`). See §4.2.4 / §12.

#### 4.2.1 Primary: `tesseract-rs` (embed-tessdata)

- **Crate:** `tesseract-rs = { version = "0.6.0", features = ["embed-tessdata"] }` (optional, gated behind the `ocr-native` feature, default OFF).
- **Engine:** compiles Tesseract + Leptonica from source at **build time** (vendored). Runtime needs **no** system `tesseract` / `libtesseract` / `libleptonica` / `tessdata` — stays a single self-contained binary.
- **Languages:** embedded at build time via the env var `TESSERACT_EMBED_LANGUAGES=eng,rus cargo build`. The **default is English + Turkish (`eng, tur`) — Russian is NOT included by default**, so the build **MUST set `TESSERACT_EMBED_LANGUAGES=eng,rus`** to support the Russian documents this server targets.
- **Runtime init — gotcha:** `init_embedded("eng+rus")` does **NOT** work: the embedded tessdata map is keyed **per single language**, so a `"eng+rus"` lookup returns `None` → `InitError`. **Workaround (still zero external runtime deps):** at startup, materialize the embedded bytes (via `get_embedded_tessdata` / `embedded_languages`) into a **stable per-user cache dir**, then call `init(cache_dir, "eng+rus")`. The bytes come from the embedded binary, not disk/network, so the single-binary / zero-runtime-dep property is preserved.
- **Startup cache (fast path):** the `.traineddata` files are treated as a **cache** — written **once** to a stable per-user dir (`$XDG_CACHE_HOME/mcp-documents/tessdata` → `~/.cache/mcp-documents/tessdata` → temp-dir fallback). On subsequent startups the provider only **size-checks** existing files (`metadata().len()` stat), rewriting only if a file is missing or its size differs. This makes server startup fast after the first run. Writes are **idempotent + self-healing** via the size check, so no lock is needed (safe under concurrent starts/tests).
- **Concurrency:** `api.try_clone()` clones the API for **parallel OCR** — each worker OCRs its own cloned instance (see §9).
- **tessdata variant & size:** the crate's `build.rs` downloads **`tessdata_best`** (hardcoded `.../tessdata_best/...` base URL) — the accurate LSTM variant. Measured sizes: `best` eng ≈ 15.4 MB / rus ≈ 15.3 MB (eng+rus ≈ 30.7 MB), vs `fast` eng ≈ 4.1 MB / rus ≈ 3.9 MB (eng+rus ≈ 8 MB). We ship **`tessdata_best`** for OCR accuracy (`make prepare-tessdata` provisions it); `tessdata_fast` is the smaller alternative (≈ 22 MB less) if binary size ever becomes critical.
- **Gotcha — `rus` is NOT auto-downloaded:** `build.rs` hardcodes the download list to `["eng", "tur"]`. `TESSERACT_EMBED_LANGUAGES` only selects which **already-downloaded** files to embed; it does **not** trigger downloads. Embedding `rus` therefore **silently fails** ("Language rus not found") unless `rus.traineddata` is physically present in the tesseract-rs tessdata cache dir **before** the build runs.

#### 4.2.2 What we do NOT use

- **`leptess`** and the **`tesseract`** crate are **dropped** — they require system-installed `libtesseract` + `tessdata` at runtime, which violates the zero-runtime-dependency constraint.
- **No external `tesseract` binary** is ever invoked (no shelling out).
- `ocrs` (pure-Rust ML OCR) remains a one-line alternative if `tesseract-rs` accuracy proves insufficient, but is not the chosen primary.

The `OcrProvider` port keeps this decision swappable: swapping `TesseractOcrProvider` for another provider is a pure infrastructure-layer change.

#### 4.2.3 Build tooling

The env var and the `rus.traineddata` provisioning are easy to get wrong, so the full OCR build is driven by **`make build`** (see the `Makefile` and §12):

- **Build requirements:** a C++ compiler + CMake + internet (to compile the vendored Tesseract/Leptonica) and the env var `TESSERACT_EMBED_LANGUAGES=eng,rus`.
- **`make prepare-tessdata`:** **pre-provisions `rus.traineddata`** into the tesseract-rs tessdata cache dir (macOS: `~/Library/Application Support/tesseract-rs/tessdata/`, Linux: `~/.tesseract-rs/tessdata/`) before `cargo build`. GitHub raw can be flaky, so it downloads from a **mirror (e.g. jsdelivr)** (or uses a host copy) and verifies `rus` against its pinned SHA-256.
- **`make build`** runs `prepare-tessdata` then `cargo build --release --features ocr-native` with `TESSERACT_EMBED_LANGUAGES=eng,rus`, producing the single self-contained OCR binary.
- **ABI note:** the binary is **dynamically linked against glibc + libstdc++** (Tesseract/Leptonica are statically linked, but glibc/libstdc++ are dynamic). A fully static binary would require a musl build, which is **out of scope for R1**. Because there is no container image, no runtime base-image ABI matching is required — the binary runs wherever glibc/libstdc++ are available.

### 4.3 PDF page → image renderer choice: `pdf_render` (finalized)

The OCR engine consumes **bitmap images**, not PDFs, so the pipeline needs a PDF page → image renderer that is **pure Rust** (to keep the single self-contained binary). This was settled by an early **build-time spike** comparing `pdf_render` vs `rasterrocket`, both feeding `tesseract-rs` (eng+rus) on 5 real Russian scanned PDFs at 300 DPI.

#### 4.3.1 Result: `pdf_render` confirmed

- Both succeeded on all PDFs and Cyrillic came through in both, but **`pdf_render` was cleaner**: it read a small-font receipt correctly that `rasterrocket` garbled (`Чек 1`: pdf_render read "Яндекс … Итого 97.00 Р", rasterrocket produced garbage), and it kept Latin/Cyrillic word shapes intact where `rasterrocket` mangled them.
- **`pdf-render` is pure Rust** (pdf-interpret + skrifa + ttf-parser + image/png + vello_cpu), statically linkable into a single binary, with **no native/-sys deps**. Version used: `=2.0.2` (pinned exact).
- **`rasterrocket` is REJECTED:** it is **not** pure Rust / not single-binary — it pulls `freetype-rs` (system FreeType via pkg-config) and `openjpeg-sys`; `ldd` shows it dynamically links `libfreetype.so.6`. Also its crates.io release is broken (sub-crate `rasterrocket-color` versions yanked → resolution fails; only the git workspace works). This violates the single-self-contained-static-binary / zero-runtime-system-deps requirement.
- **`mupdf` (AGPL) and `pdfium-render` (needs a pdfium binary at runtime)** remain **dropped** for the same reason.

#### 4.3.2 `pdf_render` API notes

- Render via `Pdf::new` + `InterpreterSettings` + `RenderSettings { x_scale, y_scale, bg_color }` at **scale 300/72**.
- Extract grayscale from `pixmap.data_as_u8_slice()` (premultiplied RGBA8 → luma) and feed it to OCR.
- `Pdf::new` error type is `LoadPdfError` — needs `{:?}` (no `Display` impl).
- A render **cap** (`MAX_RENDER_PIXELS` = 100M px, `MAX_RENDER_SIDE` = 15k px) guards against a giant pixmap allocation from a pathological page/DPI.

The renderer sits behind the `PdfPageRenderer` port (implemented by `PdfRenderer` in `pdf_renderer.rs`), so it stays swappable, but `pdf_render` is the **chosen** implementation.

## 5. Architecture (DDD / Clean Architecture)

### 5.1 The Dependency Rule

- **Domain** and **Application** layers must know **nothing** about the MCP framework (`rmcp`) or the document libraries (`anydoc` / `pdf-inspector` / `pdf-render` / `csv` / `calamine` / `zip` / `quick-xml` / `tesseract-rs`).
- All external concerns are reached through **ports** (traits) defined in the domain.
- **Infrastructure** implements the ports.
- **Interface/Adapter** (MCP server) translates incoming tool calls into application use-case invocations.

**Exception (explicitly allowed):** the application layer is **async** and may use `tokio::task` (e.g. `spawn_blocking`, `JoinSet`, `Semaphore`) for the PDF OCR concurrency. The ban on business libraries does **not** extend to `tokio` task primitives.

Dependencies point **inward** only:

```
Interface (rmcp server) → Application (use cases) → Domain (entities + ports)
                                     ↑
                          Infrastructure (adapters) implements ports
```

### 5.2 Crate layout

Modules map to layers:

```
mcp-documents/
├── Cargo.toml
├── src/
│   ├── main.rs                 # stdio entrypoint / CLI dispatch (Interface layer)
│   ├── lib.rs                  # library root
│   │
│   ├── domain/                 # DOMAIN LAYER — no framework/lib imports
│   │   ├── mod.rs
│   │   ├── document.rs         # DocumentKind, PdfType, PageClassification, Classification
│   │   ├── meta.rs             # PdfInfo, TextDocumentInfo, SheetInfo, SpreadsheetInfo, PresentationInfo, CsvInfo
│   │   ├── ranges.rs           # resolve_range (inclusive-from/exclusive-to, 0-based)
│   │   ├── result.rs           # ExtractionResult, ExtractedPage, PageSource, PageBitmap, Source, merge_pages
│   │   ├── error.rs            # ExtractionError (domain error)
│   │   ├── ports.rs            # DocumentExtractor, PdfTextSource, TextDocumentReader, SpreadsheetReader, PresentationReader, CsvReader, OcrProvider, PdfPageRenderer
│   │   └── write.rs            # DocumentSpec, DocumentContent, WriteOptions, DocumentWriter (write port)
│   │
│   ├── application/            # APPLICATION LAYER — use cases (may use tokio::task)
│   │   ├── mod.rs
│   │   ├── classify_document.rs   # ClassifyDocumentUseCase
│   │   ├── pdf.rs                # PdfUseCase (per-page + OCR concurrency/cap)
│   │   ├── text_doc.rs           # TextDocUseCase (doc/docx/rtf word ranges)
│   │   ├── spreadsheet.rs        # SpreadsheetUseCase (xls/xlsx sheets)
│   │   ├── presentation.rs       # PresentationUseCase (ppt/pptx slides)
│   │   ├── csv.rs                # CsvUseCase (streaming)
│   │   └── create_document.rs    # CreateDocumentUseCase (write path — docx_create)
│   │
│   ├── infrastructure/         # INFRASTRUCTURE — adapters
│   │   ├── mod.rs
│   │   ├── anydoc_extractor.rs    # AnyDocExtractor (DocumentExtractor: classify + anydoc fallback)
│   │   ├── pdf_text.rs            # PdfTextSourceAdapter (pdf-inspector per-page)
│   │   ├── pdf_renderer.rs        # PdfRenderer (pdf_render — pure-Rust rasterizer)
│   │   ├── text_doc.rs            # AnyDocTextReader (doc/docx/rtf word/char counts)
│   │   ├── spreadsheet.rs         # CalamineSpreadsheetReader (xls/xlsx)
│   │   ├── presentation.rs        # AnyDocPresentationReader (pptx via zip/quick-xml; .ppt via anydoc)
│   │   ├── csv.rs                 # CsvStreamReader (streaming)
│   │   ├── table.rs               # render_table (Markdown table for CSV/xls/xlsx)
│   │   ├── file_reader.rs         # file read + input/ALLOW_ROOT_DIR validation
│   │   ├── error_map.rs           # library errors → ExtractionError
│   │   ├── noop_ocr.rs            # NoopOcrProvider (OCR off)
│   │   ├── tesseract_ocr.rs       # TesseractOcrProvider (ocr-native only)
│   │   ├── file_writer.rs         # write-side validation/persistence (canonicalize_within_write_dir, write_bytes_atomic)
│   │   └── write/                 # DocumentWriter adapters (write path — docx_create)
│   │       ├── mod.rs             # make_writer(kind) + catch_unwind_write wrapper
│   │       └── docx.rs            # DocxWriter (docx-rs — docx_create)
│   │
│   └── interface/              # INTERFACE/ADAPTER — MCP server + CLI
│       ├── mod.rs
│       ├── server.rs           # #[tool_router] struct, per-format #[tool] methods
│       ├── tools.rs            # param structs, source construction/validation, result helpers
│       └── cli.rs              # classify / extract / serve subcommands
│
└── tests/                      # integration tests
    ├── fixtures/               # simple_text.docx / simple_text.pdf / simple_text.xlsx
    ├── format_adapters.rs
    ├── multi_format.rs
    ├── pdf_extraction.rs
    └── ocr_native.rs
```

> If the repo later grows, promote each layer (or `infrastructure`) into a workspace member crate. The module boundaries above are the contract to preserve.

### 5.3 Distribution / single self-contained binary

- The server ships as **one self-contained binary** (single file).
- **OCR language data is embedded** into the binary via `tesseract-rs`'s `embed-tessdata` feature (`eng`+`rus`), so no external `tessdata` files are needed at runtime.
- **Zero runtime OCR/system packages:** the OCR (`tesseract-rs` vendored compile) and render (pure-Rust rasterizer) stack statically links into the binary; no installed packages, no `TESSDATA_PREFIX`, no environment setup.
- **Dynamic-linking caveat:** the binary is **not fully static** — it dynamically links glibc + libstdc++ (Tesseract/Leptonica are statically linked, but glibc/libstdc++ are dynamic). A fully static (musl) build is out of scope for Round 1.
- **No external binary is ever invoked** — nothing is shelled out.
- **Built via `make build`:** the build pre-provisions `rus.traineddata` and embeds `eng`+`rus` tessdata, producing **one self-contained binary**. There is no container image — the server is a Local (stdio-only) desktop process.

## 6. Domain Layer

### 6.1 Entities & value objects

```rust
// document.rs
pub enum DocumentKind {
    Pdf, Doc, Docx, Xls, Xlsx, Ppt, Pptx,
    Odt, Ods, Odp, Rtf, Epub, Csv, Unknown,
}
// lowercase as_str(): "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
// "odt", "ods", "odp", "rtf", "epub", "csv", "unknown"

pub enum PdfType { TextBased, Scanned, ImageBased, Mixed }

pub struct PageClassification {
    pub page_index: usize,
    pub needs_ocr: bool,
    pub confidence: f32,
}

pub struct Classification {
    pub kind: DocumentKind,
    pub pdf_type: Option<PdfType>,
    pub pages_needing_ocr: Vec<PageClassification>,
}
```

```rust
// result.rs
pub struct ExtractionResult {
    pub kind: DocumentKind,
    pub pdf_type: Option<PdfType>,
    pub markdown: String,
    pub pages: Vec<ExtractedPage>,
}

pub struct ExtractedPage {
    pub page_index: usize,
    pub source: PageSource, // Local | Ocr
    pub text: String,
}
```

```rust
// meta.rs — returned by *_info tools
pub struct PdfInfo          { page_count, pdf_type, pages_needing_ocr }
pub struct TextDocumentInfo { word_count, char_count }        // doc/docx/rtf
pub struct SheetInfo        { name, rows: Option<usize>, cols: Option<usize> }
pub struct SpreadsheetInfo  { sheets: Vec<SheetInfo> }        // xls/xlsx
pub struct PresentationInfo { slide_count }                    // ppt/pptx (.ppt → 1)
pub struct CsvInfo          { row_count, column_count, header: Vec<String> }
```

### 6.2 Domain errors

```rust
// error.rs
pub enum ExtractionError {
    Unsupported(DocumentKind),   // format we don't handle / wrong kind for a tool
    Malformed(String),           // broken / unparseable input
    Encrypted,                   // password-protected
    ResourceLimit(String),       // size / page / return-char / render limits exceeded
    MissingPart(String),         // expected embedded asset missing
    Io(String),                  // underlying I/O failure
    OcrUnavailable(String),      // scanned page but no OCR provider configured
    Internal(String),            // unexpected / invariant violation
}
```

These are **domain-native** errors. Infrastructure maps third-party errors onto them (see §7.3).

### 6.3 Ports (traits)

```rust
// ports.rs
pub trait DocumentExtractor: Send + Sync {
    fn classify(&self, source: &Source) -> Result<Classification, ExtractionError>;
    /// Whole-document Markdown for a non-PDF format via `anydoc` (fallback).
    fn extract_text(&self, source: &Source) -> Result<ExtractionResult, ExtractionError>;
}

pub trait PdfTextSource: Send + Sync {
    fn pdf_info(&self, source: &Source) -> Result<PdfInfo, ExtractionError>;
    fn extract_pages(&self, source: &Source, pages: &[usize])
        -> Result<Vec<ExtractedPage>, ExtractionError>;
}

pub trait TextDocumentReader: Send + Sync {          // doc/docx/rtf
    fn text_info(&self, source: &Source) -> Result<TextDocumentInfo, ExtractionError>;
    fn extract_text(&self, source: &Source) -> Result<String, ExtractionError>;
}

pub trait SpreadsheetReader: Send + Sync {           // xls/xlsx
    fn spreadsheet_info(&self, source: &Source) -> Result<SpreadsheetInfo, ExtractionError>;
    fn extract_sheet(&self, source: &Source, sheet: Option<&str>, row_range: Option<Range<usize>>)
        -> Result<String, ExtractionError>;
}

pub trait PresentationReader: Send + Sync {          // ppt/pptx
    fn presentation_info(&self, source: &Source) -> Result<PresentationInfo, ExtractionError>;
    fn extract_presentation(&self, source: &Source, slide_range: Option<Range<usize>>)
        -> Result<String, ExtractionError>;
}

pub trait CsvReader: Send + Sync {                   // csv
    fn csv_info(&self, source: &Source) -> Result<CsvInfo, ExtractionError>;
    fn extract_csv(&self, source: &Source, row_range: Option<Range<usize>>)
        -> Result<String, ExtractionError>;
}

pub trait OcrProvider: Send + Sync {
    fn ocr_page(&self, bitmap: &PageBitmap) -> Result<String, ExtractionError>;
}

pub trait PdfPageRenderer: Send + Sync {
    fn render_page(&self, pdf_bytes: &[u8], page_index: usize, dpi: u32)
        -> Result<PageBitmap, ExtractionError>;
}
```

The renderer and OCR provider exchange a domain value object **`PageBitmap { width: u32, height: u32, bytes_per_pixel: u8, data: Vec<u8> }`** (in `src/domain/result.rs`) that carries the **real rendered page geometry**:

```rust
// result.rs
pub struct PageBitmap {
    pub width: u32,
    pub height: u32,
    pub bytes_per_pixel: u8, // 1 = grayscale, 3 = RGB, 4 = RGBA
    pub data: Vec<u8>,       // tight, row-major
}
```

**Why `PageBitmap`:** Tesseract's `set_image` needs true `width`/`height`/`bytes_per_row`. Guessing a square page (e.g. sqrt of the byte length) misreads any **non-square** A4 scan → empty OCR. Carrying geometry as a value object fixes this; `bytes_per_row()` is derived from `width * bytes_per_pixel`.

`Source` **owns** its data — `Path(PathBuf)` | `Bytes(Vec<u8>)` — rather than borrowing `&[u8]`, so it can be moved into `spawn_blocking`/`'static` closures (used for render + OCR) without lifetime fights. Ports stay library-agnostic.

## 7. Application Layer

Use cases orchestrate business rules; they depend **only** on the domain ports — **never** on `anydoc`/`rmcp`/`pdf-inspector`/etc. The application layer **may** use `tokio::task` primitives (it is async).

### 7.1 `ClassifyDocumentUseCase`

```
input: Source
  → DocumentExtractor::classify(source)
  → returns { kind, pdf_type, pages_needing_ocr }
```

### 7.2 `PdfUseCase` (per-page, the core OCR routing)

```
input: Source (PDF), page_range?
  1. require the source is a PDF          (else Unsupported)
  2. pdf_info                            → page_count + pages_needing_ocr
  3. resolve the page range              (resolve_range, 0-based)
  4. split range pages into text vs OCR  (per-page classification)
  5. cap OCR pages                       (OCR_MAX_PAGES → ResourceLimit)
  6. native text pages                   → PdfTextSource::extract_pages
  7. scanned pages                       → render + OCR, in parallel bounded by OCR_CONCURRENCY
  8. merge pages in page order           → ExtractionResult (from_pages)
```

**Rules:**
- Fully `TextBased` PDF → local extraction only, no OCR.
- Fully `Scanned`/image-only → every page rendered + OCR'd.
- If scanned pages exist and **no** OCR provider is configured → `ExtractionError::OcrUnavailable` (a clear tool-level message), never silent/partial output.
- **Mixed PDFs** interleave text and OCR pages **in page order** — per-page interleaving is now **resolved** (both `PdfTextSource` and the OCR path produce per-page `ExtractedPage`s, merged by page index).

**Operational robustness (panic isolation):** document-conversion/parse calls are wrapped in `catch_unwind` (per-file / per-request) in the infrastructure layer, so a malformed document becomes a domain error / tool-level failure instead of a crash.

**OCR concurrency (real, bounded):**
- At startup, **materialize the embedded tessdata bytes into a stable per-user cache dir** (because `init_embedded("eng+rus")` fails — see §4.2.1), then initialize the Tesseract API **once** with `api.init(cache_dir, "eng+rus")?`.
- Within a request, scanned pages are OCR'd **in parallel**, bounded by a **semaphore sized to `OCR_CONCURRENCY`** (default = CPU cores), using a **`tokio::task::JoinSet`** of `spawn_blocking` workers. Each worker renders (via `PdfPageRenderer`) then OCRs its page using a **`try_clone()`** of the initialized API (per-page clone avoids repeated ~0.5–1 s init).
- The number of OCR'd pages per request is **capped by `OCR_MAX_PAGES`** (default 300) → `ResourceLimit`.
- Render + OCR run through **`tokio::task::spawn_blocking`** — they are CPU-bound and not async-safe on the runtime thread.

### 7.3 Error mapping (infrastructure → domain)

Infrastructure adapters translate third-party errors into `ExtractionError` (in `infrastructure/error_map.rs`):

| Library error | Domain `ExtractionError` |
|---------------|--------------------------|
| `anydoc::ConvertError::Unsupported` | `Unsupported(kind)` |
| `anydoc::ConvertError::Malformed` | `Malformed(...)` |
| `anydoc::ConvertError::Encrypted` | `Encrypted` |
| `anydoc::ConvertError::ResourceLimit` | `ResourceLimit(...)` |
| `anydoc::ConvertError::MissingPart` | `MissingPart(...)` |
| `anydoc::ConvertError::Io` | `Io(...)` |
| `pdf_render::LoadPdfError::Decryption` | `Encrypted` |
| `pdf_render::LoadPdfError::Invalid` | `Malformed(...)` |
| `pdf_render::LoadPdfError::TooLarge` | `ResourceLimit(...)` |
| `pdf_inspector::PdfError::Encrypted` | `Encrypted` |
| `pdf_inspector::PdfError::InvalidStructure`/`Parse` | `Malformed(...)` |
| `pdf_inspector::PdfError::NotAPdf` | `Unsupported(...)` |
| `calamine::Error` | `Malformed(...)` / `Io(...)` |
| `zip::result::ZipError::FileNotFound` | `MissingPart(...)` |
| `zip::result::ZipError` (other) | `Malformed(...)` |

This mapping guarantees the application/interface layers never leak library-specific error types.

## 8. Interface / Adapter Layer (MCP server)

Built on **`rmcp`** (`modelcontextprotocol/rust-sdk`), tokio async runtime.

### 8.1 Server definition

```rust
use rmcp::{model::CallToolResult, tool, tool_router, transport::stdio, ServiceExt};

#[tool_router(router = tool_router)]
struct DocumentsServer { /* use cases injected here */ }

#[tool(description = "Detect the kind of any supported document (and for PDFs the type + pages needing OCR)")]
async fn classify_document(&self, Parameters(params): Parameters<ClassifyParams>) -> Result<CallToolResult, ErrorData> { ... }
```

stdio entrypoint:

```rust
server.serve(stdio()).await?;
service.waiting().await?;
```

### 8.2 Tool surface

The surface is **per-format**: one generic classifier plus, for each supported format, `_info` (metadata as JSON) and `_extract_markdown` (Markdown as text). **All** tools accept `path` + optional base64 `bytes`. Output is **Markdown only** (no plain-text tools).

| Tool | Input (common) | Output |
|------|----------------|--------|
| `classify_document` | `path` / `bytes` | `{ kind, pdf_type?, pages_needing_ocr[] }` for **any** supported format |
| `pdf_info` | `path` / `bytes` | `{ kind, page_count, pdf_type, pages_needing_ocr[] }` |
| `pdf_extract_markdown` | `path` / `bytes`, `page_from?`, `page_to?` | Markdown (OCR for scanned pages) |
| `doc_info` / `doc_extract_markdown` | `path` / `bytes` (+ `word_from?`, `word_to?`) | `{ kind, word_count, char_count }` / Markdown |
| `docx_info` / `docx_extract_markdown` | `path` / `bytes` (+ `word_from?`, `word_to?`) | `{ kind, word_count, char_count }` / Markdown |
| `rtf_info` / `rtf_extract_markdown` | `path` / `bytes` (+ `word_from?`, `word_to?`) | `{ kind, word_count, char_count }` / Markdown |
| `xls_info` / `xls_extract_markdown` | `path` / `bytes` (+ `sheet?`, `row_from?`, `row_to?`) | `{ kind, sheets[] }` / Markdown table |
| `xlsx_info` / `xlsx_extract_markdown` | `path` / `bytes` (+ `sheet?`, `row_from?`, `row_to?`) | `{ kind, sheets[] }` / Markdown table |
| `ppt_info` / `ppt_extract_markdown` | `path` / `bytes` (+ `slide_from?`, `slide_to?`; **ignored for `.ppt`**) | `{ kind, slide_count }` / Markdown |
| `pptx_info` / `pptx_extract_markdown` | `path` / `bytes` (+ `slide_from?`, `slide_to?`) | `{ kind, slide_count }` / Markdown |
| `csv_info` / `csv_extract_markdown` | `path` / `bytes` (+ `row_from?`, `row_to?`) | `{ kind, row_count, column_count, header }` / Markdown table |
| `docx_create` | `path` (dest within `ALLOW_WRITE_DIR`), `content` (Markdown), `title?`/`author?`/`overwrite?` | `{ path, kind, bytes_written, overwritten }` — **mutating** (writes a generated `.docx`) |

Ranges are 0-based, inclusive-from / exclusive-to, resolved and clamped by `domain::ranges::resolve_range`; `from > to` is a `Malformed` request. Params structs derive `serde::Deserialize` + `schemars::JsonSchema`. The removed tools (`classify_pdf`, `extract_pdf`, `extract_pdf_text`, `extract_document`) are **gone** — use `classify_document` + the matching `<format>_info` / `<format>_extract_markdown` tool.

**Create tools:** **`docx_create` is implemented and shipped** (Phase 1 — §16): a **mutating** tool (`readOnlyHint: false`, `destructiveHint: true`, `idempotentHint: true`, `openWorldHint: true`) that writes a generated `.docx` within `ALLOW_WRITE_DIR`. The remaining per-format `*_create` tools (`rtf_create`, `xlsx_create`, `pptx_create`, `pdf_create`) are **planned** (Phases 2–5, §16). All five are **mutating** (unlike the 19 read-only tools above). See §16.

#### Annotations and per-tool guidance (M04)

Every **read-only** tool is read-only: it only reads/parses a document at the given `path`/`bytes` and never modifies its environment. The shipped **`docx_create`** tool (and the planned `*_create` tools in §16) is **mutating** and is **not** covered by this statement. Consequently each read-only tool is declared with explicit per-tool **Annotations** (via the `rmcp` `#[tool(annotations(...))]` attribute) so clients can trust them without guessing:

- `readOnlyHint: true` — the tool never modifies its environment.
- `destructiveHint: false` — no destructive/write behavior (meaningful only when `readOnlyHint` is false).
- `idempotentHint: true` — repeating a call with the same arguments has no additional effect.
- `openWorldHint: false` — the tool's domain of interaction is closed (only the files/bytes passed in).

`docx_create` instead carries **mutating** annotations (`readOnlyHint: false`, `destructiveHint: true`, `idempotentHint: true`, `openWorldHint: true`) — see §16.8 for the full write-annotation rationale.

Each tool also carries a human-readable `title` and an extended per-tool `description` that doubles as its **per-tool guidance**: which format it handles, the `path` (within `ALLOW_ROOT_DIR`) vs base64 `bytes` input source, any applicable range params, Markdown-only output, and the read-only/safety caveat. The MCP spec has **no per-tool `instructions` field** — `instructions` is server-level only (carried by the `#[tool_handler(...)]`). Per-tool model guidance is therefore delivered through `description` (plus `title`/`annotations.title`), which the model sees as the authoritative usage note for each tool.

### 8.3 Error handling strategy

Two distinct channels per the `rmcp` model:

1. **Tool-level errors** — `Ok(CallToolResult::error(vec![...]))`. Use for *expected* business failures the caller should see as a message: unsupported/malformed/encrypted input, OCR unavailable, resource limit, wrong document kind for a tool. The caller receives a readable message and the tool "fails gracefully."
2. **Protocol errors** — `Err(McpError::invalid_params(...))`. Use only for *malformed tool invocations* (bad params, unknown fields, wrong types) — i.e. bugs on the client side.

**Rule of thumb:** bad *document data* → tool-level error; bad *request shape* → protocol error.

### 8.4 Dual-mode binary: MCP stdio server + CLI

The **same binary** serves both local MCP (stdio, primary) and a standalone CLI (costs nothing). Dispatch in `main.rs` parses argv: a recognized subcommand runs the CLI; otherwise it runs the MCP stdio server.

- `classify <path>` — print the classification (kind; for PDFs, `pdf_type` + pages needing OCR).
- `extract <path>` — print extracted Markdown (any supported format).
- `serve` — run the MCP stdio server (also the default when no recognized subcommand is given).

The CLI reuses the same application use cases and adapters; both modes share one binary and one set of ports.

## 9. OCR Routing Design

`pdf-inspector` and `anydoc` do **not** perform OCR and do **not** render PDF pages to images. The OCR engine (`tesseract-rs`) operates on a **bitmap image**, not a PDF. The OCR path therefore requires an explicit **PDF page → image renderer** step *before* the OCR provider.

The OCR engine is **vendored/compiled into the binary at build time** and the renderer is **pure Rust**, so the whole OCR+render stack statically links into the **single self-contained binary** with zero runtime system dependencies. Nothing is shelled out; no `tessdata` files exist on disk at runtime.

```
                 ┌────────────────────────────┐
   PDF ──▶ classify ──▶ PdfType + pages_needing_ocr (pdf-inspector, per page)
                 └────────────┬───────────────┘
                              │
              ┌───────────────┴───────────────┐
              ▼                               ▼
   text-based pages                     scanned/image pages
              │                               │
   PdfTextSource (per-page)          PdfPageRenderer (pure-Rust
   (pdf-inspector)                   rasterizer → PageBitmap)
              │                               │
              │                               ▼
               │                     OcrProvider (tesseract-rs)
               │                     (init cache_dir "eng+rus",
               │                      try_clone per worker,
               │                      spawn_blocking, semaphore
               │                      bounded by OCR_CONCURRENCY)
              │                               │
              └───────────────┬───────────────┘
                              ▼
                  Merge in page order (PdfUseCase)
                              ▼
                          Markdown
```

**Design decisions:**
- The `OcrProvider` **port** keeps OCR pluggable: `TesseractOcrProvider` (tesseract-rs) when `ocr-native` is on, `NoopOcrProvider` (returns `OcrUnavailable`) when off.
- The reference `TesseractOcrProvider` uses **`tesseract-rs`** with `embed-tessdata`: Tesseract+Leptonica compiled at build time and **`eng`+`rus` tessdata embedded**. It initializes by **materializing the embedded tessdata into a stable per-user cache dir and calling `api.init(cache_dir, "eng+rus")?`** (the `init_embedded("eng+rus")` form is broken — see §4.2.1) and consumes a **`PageBitmap`** (`ocr_page(bitmap: &PageBitmap)`).
- **PDF page → image rendering** is a separate concern performed *before* OCR, behind the `PdfPageRenderer` port: for each `pages_needing_ocr` page, render it to a **grayscale bitmap at ~300 DPI** and feed it to OCR. The renderer is **`pdf_render`** (pure Rust, no native deps).
- **Concurrency:** OCR is **real and bounded**. Scanned pages within a request are processed in parallel via a **semaphore sized to `OCR_CONCURRENCY`** (default CPU cores) + a `tokio::task::JoinSet` of `spawn_blocking` workers, each using a **`try_clone()`** of the single initialized API. The page count per request is **capped by `OCR_MAX_PAGES`** (default 300). This is not merely a claim — it is implemented in `PdfUseCase::ocr_pages_concurrently`.
- **Mixed-PDF merge:** **resolved** — because both `PdfTextSource` (per-page) and the OCR path produce per-page `ExtractedPage`s, a Mixed PDF merges text and OCR pages **interleaved in page order** (per-page interleaving is no longer a limitation).
- The renderer + OCR provider are both infrastructure-only; because both are injected and isolated behind ports, swapping implementations is a pure infrastructure change.
- If OCR is unavailable for a scanned doc, fail **explicitly** (`OcrUnavailable`), never silently return partial/empty content.

## 10. Security / Trust Model & Configuration

### 10.1 Trust model

> **The server is read-write:** reads are scoped to `ALLOW_ROOT_DIR`; the shipped `docx_create` writes are scoped to the separate, fail-closed `ALLOW_WRITE_DIR` (see the write bullet below and §16.7). The read-only trust model below still governs all read/parse tools.

- **Path access:** treat `path` inputs as untrusted (MCP clients may be driven by untrusted prompts). The server **canonicalizes** every path (resolving symlinks and expanding a leading `~`) and **restricts reads to `ALLOW_ROOT_DIR`** (default `~/Documents` on Unix, `/` fallback when no home). Path files are opened with **`O_NOFOLLOW`** and `fstat`'d on the same descriptor, closing the check/read TOCTOU. This is an **arbitrary-file-read-by-design** boundary: an untrusted client (or one steered by prompt injection) can read any file within `ALLOW_ROOT_DIR` that the process user can read. The MCP client is assumed trusted.
- **Write access (`docx_create`):** writes are scoped to a **separate `ALLOW_WRITE_DIR`** (default `ALLOW_ROOT_DIR` if unset; **fail-closed** — writes disabled — if neither is set). Destinations are canonicalized (`canonicalize_within_write_dir`), pre-checked with `symlink_metadata` (rejecting existing/symlink/non-regular destinations), persisted **atomically** (temp `create_new` + `fsync` + `rename`/`hard_link`; the final component is never followed), and **never silently overwritten** (`create_new`/`hard_link`-`AlreadyExists` unless `overwrite: true`). (The write destination relies on this create_new/rename/hard_link construction rather than an fd-based `O_NOFOLLOW` open — see §16.7.) The write root is deliberately separate from the read root for least-privilege separation (§16.7).
- **Size limits:** `MAX_INPUT_BYTES` (default 250 MiB) caps input size — enforced **before** base64 decode and before/while reading a path file. Exceeding → `ExtractionError::ResourceLimit` → tool-level error, never an OOM.
- **Bytes mode:** prefer content-based detection over trusting a caller-supplied extension (extension is only a fallback for contentless formats like CSV).
- **Encrypted files:** return `Encrypted` without attempting to bypass.
- **OCR is self-contained:** OCR runs via `tesseract-rs` (vendored, embedded tessdata) in the same process — **no** external binary, no shell-out.
- **Bounded OCR:** `OCR_MAX_PAGES` caps pages OCR'd per request; `OCR_CONCURRENCY` bounds OCR parallelism; `MAX_RETURN_CHARS` caps returned output for all extractors.
- **Decompression cap:** `MAX_DECOMPRESSED_BYTES` caps each decompressed archive member (e.g. a PPTX slide part), guarding against decompression bombs.
- **Panic isolation:** parsing/conversion is wrapped in `catch_unwind`, so a malformed document becomes a tool-level error, never a crash.
- No arbitrary command execution; no network egress from the core library.

### 10.2 Configuration (environment variables)

All settings have safe defaults, are unprefixed (no `MCP_`), and are read at call time (so tests can set them per-case). Defined in `src/config.rs`.

| Env var | Default | Purpose |
|---------|---------|---------|
| `MAX_INPUT_BYTES` | `250 * 1024 * 1024` (250 MiB) | Hard cap on input size (path file size, or decoded base64 `bytes`); enforced before read/decode. Exceeding → `ResourceLimit`. |
| `OCR_MAX_PAGES` | `300` | Per-request cap on the number of PDF pages OCR'd. Exceeding → `ResourceLimit`. |
| `OCR_CONCURRENCY` | CPU cores (`available_parallelism`) | Max PDF pages OCR'd in parallel per request (semaphore). |
| `MAX_RETURN_CHARS` | `50_000_000` | Safety-net cap on the returned output size for all extractors (doc/docx/rtf `word_range`, ppt/pptx, csv, xls/xlsx). Exceeding → `ResourceLimit`. |
| `MAX_DECOMPRESSED_BYTES` | `256 * 1024 * 1024` (256 MiB) | Cap on the decompressed size of a single archive member (e.g. a PPTX slide part) — guards against decompression bombs. Exceeding → `ResourceLimit`. |
| `ALLOW_ROOT_DIR` | `~/Documents` (Unix; `/` fallback if no home) / system volume root (Windows) | Every `path` is canonicalized (leading `~` expanded) and must be within this root; paths outside are rejected. |
| `LOG_LEVEL` | *(unset)* | Enables logging and sets the level (e.g. `info`, `debug`). **Unset ⇒ logging disabled** (stdio → file, L02); when set, the B05 banner is the first line (L06) and per-tool access logs are emitted (L08). |
| `LOG_FILENAME` | `mcp-documents.log` | Log file path (stdio mode writes to a file, never stdout, L01); the file is created with mode `0600` (L01). Overridable via `LOG_FILENAME` (L03). |
| `LOG_FORMAT` | `text` | Log format: `text` (default, full timestamp) or `json` (structured JSON lines) (L04). |

### 10.3 Domain security audit (S14)

**Auditor:** security subagent. This is a domain-specific audit layered on the common criteria (S01–S13, N-codes); it hardens the generic codes for mcp-documents' actual subject matter and adds domain requirements the common list does not cover. It never weakens or renumbers S01–S13.

#### (a) Application profile

| Aspect | Value |
|--------|-------|
| **Purpose & role** | MCP server that extracts text/Markdown from documents (PDF with OCR, MS Office, RTF, CSV, ODF/EPUB) shipped as a single self-contained binary. Its primary job is a **local, read-write arbitrary-file-read-and-parse** tool with one mutating write tool: it reads documents from the local filesystem (`ALLOW_ROOT_DIR`) or decodes caller-supplied base64 `bytes`, returns Markdown/JSON, and — via `docx_create` — writes generated `.docx` files within `ALLOW_WRITE_DIR`. |
| **Callers** | A **local stdio MCP client** (editor/agent host — assumed trusted, per §10.1), and the bundled **CLI** (`classify`/`extract` subcommands). Both hold the privilege of the process user; neither is a remote client. |
| **External systems** | **None.** No upstream APIs, registries, datastores, or network egress from the core library. The only "external" surface is the **local filesystem** (`ALLOW_ROOT_DIR` + the tessdata cache dir) and the process's own CPU/memory for rendering/OCR. |
| **Data** | Arbitrary user documents (PDF, doc/docx/rtf, xls/xlsx, ppt/pptx, csv, ODF/EPUB) read from `ALLOW_ROOT_DIR` or decoded from base64 `bytes`; plus OCR tessdata materialized to a per-user cache dir. |
| **Transport / deployment** | **Local (stdio)** — M06 Local; no network reachability, no reverse proxy (TLS out of scope, S01 n/a). Deployment: a desktop process (stdio MCP server and/or CLI). |
| **Language / runtime** | Rust (memory-safe, no GC, `tokio` async, `rmcp` MCP framework). Supply-chain surface (S13) = Cargo deps incl. `anydoc`, `pdf-inspector`, `pdf-render`, `tesseract-rs`, `calamine`, `zip`, `quick-xml`, `csv`; vendored Tesseract+Leptonica compiled at build time. |

#### (b) Trust boundaries & domain threat model

**Trust zones (from most to least trusted):** (1) The MCP client / model host — trusted by design (arbitrary-file-read-by-design, §10.1); (2) The server process (this binary) — the enforcement boundary; (3) The local filesystem (`ALLOW_ROOT_DIR` tree + tessdata cache) — *untrusted tree*; (4) The document input (file bytes or base64 `bytes`) — **fully untrusted**, parsed by third-party parsers.

**Boundary crossings (STRIDE applied to this domain):** client→server (path/bytes/ranges from a compromised or prompt-injection-steered host); server→filesystem (path validation + read against a hostile local tree — symlink escape / TOCTOU); server→document parsers (raw file bytes → malformed/encrypted document → panic, decompression bomb, giant pixmap, resource exhaustion); parsers→server (extracted text/bitmaps → CPU/memory exhaustion DoS, no egress); server→client (Markdown/JSON output → integrity of returned content).

**Threat model statement:** with **no network and no external system**, the dominant threats are (1) **unauthorized/hostile file disclosure** via a prompt-injection-steered client, bounded only by `ALLOW_ROOT_DIR` and the process user's OS permissions; (2) **unauthorized writes / file overwrite** via the shipped `docx_create`, bounded by the fail-closed `ALLOW_WRITE_DIR` and the no-silent-overwrite (`O_EXCL`) rule; (3) **resource-exhaustion DoS** (decompression bombs, giant render pixmaps, OCR fan-out, oversized generated output via `MAX_OUTPUT_BYTES`); (4) **parser crashes/panics** from malformed documents. The C-I-A consequence of a fully compromised client is bounded read access to `ALLOW_ROOT_DIR` files and bounded writes within `ALLOW_WRITE_DIR` by the process user — the **documented, accepted trust model** (§10.1), not a bug.

#### (c) Data sensitivity classification → C-I-A requirements

| Data class | Sensitivity | Confidentiality (C) | Integrity (I) | Availability (A) |
|------------|-------------|---------------------|---------------|------------------|
| Document content from `ALLOW_ROOT_DIR`/`bytes` (may be PII, financial, legal) | **Restricted** | **MUST** be scoped by `ALLOW_ROOT_DIR` + process-user OS ACLs; canonicalize + `O_NOFOLLOW` + fstat-on-same-fd; never persisted; never logged (L05) | **MUST** return true content — no silent partial/empty output; correct merge/range slicing | **MUST** not be disruptable by one hostile file: size caps → `ResourceLimit`, never OOM/abort |
| Rendered page bitmaps (OCR intermediates) | **Internal/transient** | In memory per request only; not logged | Produced from the actual page (geometry passed, not guessed) | Bounded by `MAX_RENDER_PIXELS`/`MAX_RENDER_SIDE` → `ResourceLimit` |
| tessdata cache (`~/.cache/mcp-documents/tessdata`, `/cache`) | **Public/non-secret** | No confidentiality need | Size-checked at startup (idempotent, self-healing) | Startup fast-path; rewrite-on-mismatch failure-tolerant |
| Tool output (Markdown/JSON) | **Restricted-derived** | Returns doc content to trusted client (intended sink) | **MUST** be bounded by `MAX_RETURN_CHARS` (50M) | Bounded return prevents memory blowup |

**Derived requirements:** **Confidentiality** — reads are *confined, not encrypted*: no remote party, nothing persisted → encryption-at-rest (X04) not applicable; control is access scoping (read allowlist + OS ACLs); content never logged. **Integrity** — extraction deterministic and complete-or-fail; the shipped `docx_create` write tool requires **X02 idempotency** (deterministic generation; `overwrite=true` makes re-creation idempotent) and **S12 HITL** (`destructiveHint: true`), while the 19 read-only tools stay `readOnlyHint:true`; writes are atomic (temp + `fsync` + `rename`) and never silently overwritten (`O_EXCL`). **Availability** — every resource cap → `ExtractionError::ResourceLimit` (tool-level, never crash); every parser call wrapped in `catch_unwind`.

#### (d) Domain-specific attack vectors (beyond generic S01–S13) → requirements

| # | Attack vector | Threat/impact | Mitigation (requirement) | Status in code |
|---|---------------|---------------|--------------------------|----------------|
| D1 | Path traversal / symlink escape & TOCTOU (hardens S04) | Disclosure outside `ALLOW_ROOT_DIR` | Canonicalize every path; require inside *any* root; `O_NOFOLLOW` + fstat same descriptor; reject non-regular files | ✅ `canonicalize_within_root` + `open_no_follow` + fstat same `File` + `!meta.is_file()` (file_reader.rs) |
| D2 | Size-blowup on path read | OOM | Cap read at `MAX_INPUT_BYTES`+1 via `file.take(...)`, reject over-limit | ✅ `read_path_no_follow` `take(max+1)` + re-check (file_reader.rs) |
| D3 | Base64 bomb | Giant allocation before decode | Enforce `MAX_INPUT_BYTES` before decode via `(len/4)*3 > max` → `ResourceLimit`; invalid base64 → `Malformed` | ✅ pre-decode guard (tools.rs) |
| D4 | Decompression bomb (zip/PPTX) | Memory exhaustion | Cap each decompressed member at `MAX_DECOMPRESSED_BYTES` via `take(max+1)` → `ResourceLimit` | ✅ `pptx_extract_slides` cap + re-check (presentation.rs) |
| D5 | Zip-slip / member-name abuse | Path escape on extract — not exploitable (read-only in-memory by exact key) | Never write archive members to disk; skip invalid-UTF-8 member names | ✅ read-only in-memory `ZipArchive`; invalid-UTF-8 skipped (presentation.rs) |
| D6 | Giant render pixmap | Memory exhaustion in rasterizer | Estimate dims from crop box × scale; enforce `MAX_RENDER_PIXELS`/`MAX_RENDER_SIDE` before render | ✅ `estimate_dimensions` + `check_render_cap` (pdf_renderer.rs) |
| D7 | OCR resource exhaustion | CPU/memory DoS | Cap pages (`OCR_MAX_PAGES` 300), bound parallelism (`OCR_CONCURRENCY` semaphore), `spawn_blocking` workers, `Arc`-share PDF bytes | ✅ `PdfUseCase::ocr_pages_concurrently` (config.rs, application/pdf.rs) |
| D8 | Malformed/encrypted document → parser panic | Process abort | Wrap every parse/convert/render in `catch_unwind` → tool-level error; encrypted → `Encrypted`; malformed → `Malformed` | ✅ `catch_unwind` in renderer, presentation (pdf_renderer.rs, presentation.rs) |
| D9 | `MAX_RETURN_CHARS` blowup (enormous "word"/row) | Output memory blowup | Cap returned output at `MAX_RETURN_CHARS` (50M) for all extractors → `ResourceLimit` | ✅ default 50M (config.rs); applied per §10.1 |
| D10 | Prompt injection steering file reads (hardens S07) | Expanded disclosure within root | Treat all document content as untrusted data; must not influence path resolution/routing/bypass `ALLOW_ROOT_DIR`; content is data-only, never re-executed as path/command | ✅ content is data-only; no egress/shell-out; routing uses operator `path`/`bytes` |
| D11 | Confidence/classification confusion (trusting extension) | Wrong parser on hostile bytes | Prefer content-based/magic-byte detection (`.ppt` vs `.pptx` via `PK\x03\x04`); extension only fallback (CSV) | ✅ `is_pptx` magic-byte (presentation.rs); §10.1 |
| D12 | Supply chain / build-time poisoning (hardens S13) | Compromised binary | Pin `rus.traineddata` SHA-256; vendor/compile Tesseract+Leptonica at build time; no runtime download/shell-out (base-image digest pinning is **N/A** — no container image; the server is a Local stdio-only process) | ✅ pinned SHA-256 + vendored build; no runtime download/shell-out |

#### (e) Filled auditor checklist (S14)

- [x] Trust zones and boundaries enumerated and documented.
- [x] A concrete threat model for this domain recorded (STRIDE on four real boundaries; no remote/SSRF surface).
- [x] Every data class classified with C-I-A requirements (+ encryption-at-rest X04 determination).
- [x] Domain-specific attack vectors identified beyond generic S01–S13 (D1–D12).
- [x] Each vector mapped to a concrete requirement with implementation status.
- [x] S02 redaction and L05 no-secrets-in-logs confirmed for this domain's data (content never logged; no credentials exist).
- [x] Destructive ops flagged `destructiveHint` with HITL (S12) — **APPLIES** to `docx_create` (`destructiveHint: true` → S12 HITL trigger).
- [x] Mutating tools carry real idempotency (X02) — **APPLIES** to `docx_create` (deterministic generation; create-only without `overwrite` is not idempotent, with `overwrite=true` it is).
- [x] Filesystem access scoped per S04 + extended (D1/D2/D11).
- [x] Audit produced by the `security` agent and embedded verbatim (S14, absence = N38).

#### (f) Write-surface domain security audit (S14 re-run — shipped `docx_create`)

> The §10.3 audit above was written for a read-only server. This write-surface re-run (required by §16.7) layers the S14 methodology onto the shipped `docx_create` tool. It is **additive** — it hardens the write path with concrete, verified mitigations and never weakens the read-side model.

##### (f)(i) Write-side trust boundaries

Adding writes extends the §10.3(b) trust model from *arbitrary-file-read* to *read-write*. The relevant new boundary is **server process → `ALLOW_WRITE_DIR` tree** (write destination):

| Trust zone | Trust | What crosses the write boundary |
|---|---|---|
| MCP client / model host | **Trusted by design** (may be prompt-injection-steered) | `path`, `content` (Markdown), `title`/`author`, `overwrite` |
| Server process (this binary) | Enforcement boundary | validates + persists generated bytes |
| `ALLOW_WRITE_DIR` tree | **Untrusted tree** (may be shared/hostile) | generated `.docx` bytes persisted at a canonical destination |

The write destination is a **separate, fail-closed root** from `ALLOW_ROOT_DIR` (config.rs `allowwrite_roots` returns `None` unless `ALLOW_WRITE_DIR` or an explicit `ALLOW_ROOT_DIR` is set → writes disabled). This is least-privilege separation (§16.6/§16.7).

##### (f)(ii) Write-side threat model (STRIDE applied to the write boundary)

Realistic attackers: **(a)** a prompt-injection-steered MCP client (the trusted-by-design caller, now with write capability), **(b)** a **hostile local user** who can pre-create files/symlinks inside the `ALLOW_WRITE_DIR` tree (the untrusted tree is writable by the process user and possibly others).

| STRIDE | Attack | Impact | Status in code |
|---|---|---|---|
| **S**poofing | Client claims a destination it shouldn't reach (outside root) | Write outside the allowlist | ✅ `canonicalize_within_write_dir` (file_writer.rs) rejects outside-root → `Io` |
| **T**ampering | Silent overwrite of an existing file / write-through a symlink | Data loss / redirect of write outside root | ✅ no silent overwrite (D-W1); symlink destination rejected |
| **R**epudiation | No record of a destructive write | Undetectable unauthorized create/overwrite | ✅ L08 access log records `docx_create` with `path`/`overwrite`/`request_id` |
| **I**nformation disclosure | Generated **content** or its **base64** leaking into logs | Restricted content persisted **and** logged (violates L05/SEC02) | ✅ access log logs only a **length** (`content_len`), never content/base64 |
| **D**enial of service | Huge generated file; temp-name collision; read-only dir | Output bloat / failed write / crash | ✅ `MAX_OUTPUT_BYTES` cap; temp collision retry; catch_unwind |
| **E**levation | Write escaping the process user's rights | — | N/A: writes run as the process user; scoped by OS ACLs + `ALLOW_WRITE_DIR` |

**Threat-model statement:** with no network and no external system, the write surface adds one dominant threat — **unauthorized or mis-scoped file creation/overwrite within `ALLOW_WRITE_DIR` by a compromised/hostile caller**, bounded by the fail-closed root, the no-silent-overwrite rule, and atomic persist; plus **restricted-content disclosure via logging**, which the code already avoids by logging lengths, not content. The C-I-A consequence of a fully compromised client is bounded **writes** of generated (inert) documents within `ALLOW_WRITE_DIR` by the process user — the documented, accepted trust model (§10.1/§16.7), not a bug.

##### (f)(iii) C-I-A for generated documents

| Data class | Sensitivity | Confidentiality (C) | Integrity (I) | Availability (A) |
|---|---|---|---|---|
| Generated `.docx` content (may be PII/financial/legal) | **Restricted** | persisted within `ALLOW_WRITE_DIR` with **mode 0600**; **never logged** (content or base64) — only `content_len`; returned base64 is the **intended client sink**, not a log | **atomic persist** (temp + `fsync` + `rename`/`hard_link`); **no silent overwrite** (`create_new`/`hard_link`-AlreadyExists); deterministic regeneration (X02) | bounded by `MAX_OUTPUT_BYTES` (250 MiB) and base64 return capped by `MAX_RETURN_CHARS` → `ResourceLimit`; writer panic isolated → `ExtractionError::Write` |
| Temp atomic-write files | **Internal/transient** | mode 0600, `create_new` | removed on error/crash-path | `create_new` collision retry |

##### (f)(iv) Write-specific attack vectors → requirements (verified)

| # | Write vector | Threat/impact | Mitigation | Status in code |
|---|---|---|---|---|
| D-W1 | **No silent overwrite / symlink write-through** (hardens S12/S28) | Overwrite a file the client didn't mean to replace; write through a terminal symlink to an out-of-root target | `validate_write_destination` rejects existing non-`overwrite` dest and any symlink/dir dest; `!overwrite` uses `hard_link`→`AlreadyExists`; `overwrite` uses `rename` (replaces the entry, does not follow a terminal symlink); temp created with `create_new(true)` (never follows a symlink) | ✅ (mechanism is `create_new` on the **temp** + `hard_link`-`AlreadyExists` on the **dest**, not `O_EXCL` on the dest itself — functionally equivalent) |
| D-W2 | **Write TOCTOU** (hardens S28) | Destination swapped to a symlink between validation and persist → redirect outside root | Final component never followed: `create_new` temp + `rename`/`hard_link` semantics + `symlink_metadata` pre-check. **No `O_NOFOLLOW`/same-fd `fstat` on the destination** (read side only). Parent-chain swap after canonicalize remains the residual, low-likelihood TOCTOU | ⚠️ **partial** — safe by construction for the final component; the SPEC's literal "O_NOFOLLOW + fstat-on-the-same-fd" claim (§10.1/§16.7) is **not implemented on the write destination**; only a `symlink_metadata` pre-check exists |
| D-W3 | **Unpredictable temp-name / temp symlink attack** | Hostile local user pre-creates the temp name → DoS or (if followed) redirection | `create_new(true)` refuses any existing path incl. symlink; retry; name = pid/subsec/attempt | ⚠️ **partial** — suffix is **not cryptographically random** (timestamp+pid+attempt); `create_new` still blocks symlink following |
| D-W4 | **Oversized generated file** (hardens D2/D9) | Output bloat / OOM | `CreateDocumentUseCase::write` caps at `MAX_OUTPUT_BYTES` → `ResourceLimit` | ✅ |
| D-W5 | **Writer panic** (hardens D8) | Process abort on a misbehaving writer | `catch_unwind_write` → `ExtractionError::Write` | ✅ |
| D-W6 | **Content injection into generated XML/RTF** (S18) | Generated doc becomes executable/markup | `docx-rs` XML-escapes run text; content is **data-only**, never re-executed or used for routing | ✅ for `docx` (hand-built `rtf`/`pptx`/`pdf` writers are planned and must re-apply this per §16.5) |
| D-W7 | **Write root defaults unsafely** | Writes default to `/` or world-writable | `allowwrite_roots()` returns `None` unless `ALLOW_WRITE_DIR`/explicit `ALLOW_ROOT_DIR` set → **fail-closed**; no create defaults to `/` | ✅ |
| D-W8 | **Restricted content in logs / audit** (L05/SEC02) | Generated content or its base64 leaked to the log | Access log logs `path`, `content_len` (a length), presence flags, `overwrite`, `request_id` — **never content or base64**; base64 `bytes_written` returned **only in the tool output** | ✅ |

##### (f)(v) Filled auditor checklist (write surface)

- [x] Write-side trust zones & boundary (server→`ALLOW_WRITE_DIR`) enumerated.
- [x] Concrete write threat model (STRIDE on the write boundary) recorded.
- [x] Generated-document data class classified with C-I-A (Restricted; 0600; never logged; atomic+idempotent; `MAX_OUTPUT_BYTES`).
- [x] Write-specific attack vectors identified beyond the read baseline (D-W1…D-W8).
- [x] Each vector mapped to a concrete, code-verified requirement.
- [x] No-secrets/content-in-logs (L05/SEC02) confirmed for the write path (length-only logging; base64 only in tool output).
- [x] Destructive write flagged `destructiveHint: true` → S12 HITL trigger.
- [x] Mutating tool carries real idempotency (X02): deterministic generation; `overwrite=true` re-creation idempotent.
- [x] Filesystem write scoped per S28 + `ALLOW_WRITE_DIR` (fail-closed) — with the ⚠️ partial on O_NOFOLLOW/fstat (D-W2) and temp randomness (D-W3) noted above.
- [x] Audit produced by the security agent and embedded verbatim (S14, absence = N38).

### 10.4 Logging (L01–L11)

This is a **Local (stdio-only)** server, so logging follows the **stdio** transport rules (L01): logs go to a **file**, never to stdout (reserved for the MCP JSON-RPC protocol). Implemented in `src/logging.rs`; the env vars are in §10.2.

- **L01 (channel):** stdio → **file** (`LOG_FILENAME`), opened/created with mode `0600` (never world-readable); nothing is written to stdout.
- **L02 (enablement):** logging is **enabled only when `LOG_LEVEL` is set**; unset ⇒ disabled (no `tracing` subscriber installed, so all `tracing::info!` calls are no-ops). There is no HTTP mode.
- **L03 (path):** overridable via `LOG_FILENAME` (default `mcp-documents.log`).
- **L04 (format):** default `text` (full timestamp); `LOG_FORMAT=json` switches to structured JSON lines.
- **L05 (no secrets):** secrets/credentials never logged — tool args are redacted (`redacted_args` logs `path` + `bytes_present`/`bytes_len`, never the base64 content) (§8.2, S02).
- **L06 (banner first):** when logging is enabled, the **B05 banner** (`Starting mcp-documents/<version> ...`) is the **first** line written to the log file.
- **L07 (SDK logger):** installing a global `tracing` subscriber also captures `rmcp`'s own SDK events (`rmcp` uses `tracing`), so SDK events are visible in the server log.
- **L08 (access log):** every `tools/call` emits an `info`-level access-log line (start + end) with `tool`, redacted `args`, `source` (`STDIO`), `duration_ms`, `outcome` (`ok`/`error`) and `request_id` — visible whenever logging is enabled (no `debug` gate).
- **L09 (correlation):** a per-request `request_id` (monotonic counter) is generated and threaded on every access-log line.
- **L10 (startup tool surface):** at startup — local wiring only, after the banner, making **no outbound request** (A02) — the server logs the complete registered tool surface, i.e. the exact set of tools returned by `tools/list`, by `name`/`title` (`log_tool_surface`, §8.1).
- **L11 (`always_present`):** every logged tool carries `always_present: true` — all **20 tools** (19 read-only + 1 mutating `docx_create`) are **static**; there are **no dynamic tools**.

## 11. Testing & Coverage Strategy (default ≥ 95%; `ocr-native` ≥ 85%)

**Authorship (C12): the codebase is fully AI-generated.** Accordingly the coverage floor is **95% (C01/C09)** for the default build — this is the non-negotiable floor, never lowered. The `ocr-native` build's **85%** gate is a **documented, scoped exception (C13)**: the heavy Tesseract/PDF-render OCR path has a smaller dedicated surface; the gate is scoped to the covered remainder and the default-build 95% floor is never lowered. If OCR-path coverage later reaches 95%, this note is superseded. (Measured: default build **~97%**; `ocr-native` build **~91%**.)

The coverage goal is achieved by testing each layer at the right level. The suite runs in **both configurations**: the default (pure-Rust, `NoopOcrProvider`) build targets **≥ 95%** line coverage, and the full `ocr-native` build (real `TesseractOcrProvider`) targets **≥ 85%** (the heavier OCR path has a smaller dedicated surface; see the C13 note above).

**TDD workflow (T01):** all fixes and features are developed test-first with an **isolated context per role** — **@qa** writes the tests, **@developer** writes the implementation. Tests for the domain and application layers use in-memory fake/stub ports (no real OCR / render / filesystem), per §11.1 below.

### 11.1 Unit tests (domain + application)

- **Domain:** pure entities, value objects, error types, `resolve_range` — straightforward unit tests.
- **Application:** use cases tested against **fake/stub ports** (in-memory `FakeExtractor`, `FakeOcrProvider`, `FakePageRenderer`, `FakePdfTextSource`, fake readers) — no real OCR/render, no filesystem. This exercises classification, routing, OCR-cap/concurrency, merge order, OCR-unavailable handling, and error mapping.
- Keep the heavy logic in **pure, fake-testable functions**; keep the thin adapter glue small so most of the code path is covered by unit tests.
- Use `#[cfg(test)]` modules inside each file plus `#[tokio::test]` for async use cases (e.g. `PdfUseCase`).

### 11.2 Integration tests (infrastructure adapters)

- Adapters tested against the committed fixtures in `tests/fixtures/` (`simple_text.docx`, `simple_text.pdf`, `simple_text.xlsx`) plus generated in-memory files (`tests/format_adapters.rs` builds PPTX zips, temp CSVs).
- Because OCR uses `tesseract-rs` with **embedded tessdata** (no runtime system dependencies), the real OCR integration tests **run normally on any machine** — they are **not** skipped for lack of a system Tesseract. (They exercise the real OCR path, so the build must have embedded `eng`+`rus` tessdata.)
- **`ocr-native` integration test:** `tests/ocr_native.rs` (gated `#![cfg(feature="ocr-native")]`) runs the real `TesseractOcrProvider` + `PdfRenderer` on a rendered page (a **synthetic scanned page** with no text layer, so it genuinely requires OCR) and asserts non-empty Cyrillic-capable OCR.
- Note: the repo currently has **no** dedicated scanned/mixed/malformed/encrypted PDF fixtures committed — those paths are covered by unit tests and the `ocr-native` synthetic test. Adding such fixtures is future work.

### 11.3 Interface tests

- MCP tools tested by invoking the server handler with constructed params, asserting `CallToolResult` shape and error classification (including cross-kind rejections — e.g. `docx_info` on a PDF returns a tool-level `unsupported`). Avoid requiring a live MCP client.

### 11.4 Coverage measurement

```bash
cargo install cargo-llvm-cov
cargo llvm-cov --html
cargo llvm-cov --fail-under-lines 95          # default build gate
cargo llvm-cov --features ocr-native --fail-under-lines 85   # ocr-native gate
```

### 11.5 Testing tools

- `cargo llvm-cov` — coverage (the CI gate for the 95% line target on the default build; 85% on `ocr-native`).
- `#[tokio::test]` — async use-case tests.
- Fake/stub ports (in-memory implementations of the domain ports) — application-layer isolation.

## 12. CI

**Repository & CI decisions.** **Repository location (R05):** the repo lives at **`github.com/teran/mcp-documents`**, default branch **`master`**. **CI provider decision (R06):** **GitHub Actions** — the pipeline is defined in `.github/workflows/ci.yml`, triggered on push/PR to `master` and manual dispatch. All jobs run on `ubuntu-latest`.

A minimal CI pipeline runs on every PR/merge to the default branch. The **full OCR binary is built with `--features ocr-native`** (`cargo build --release --features ocr-native`; the release workflow uses `make build`), which pre-provisions `rus.traineddata` and sets `TESSERACT_EMBED_LANGUAGES=eng,rus`; the coverage gate needs **no system Tesseract**. The build needs a C++ compiler + CMake + internet (to compile/download vendored Tesseract/Leptonica + tessdata) — CI does **not** install tesseract at runtime.

The pipeline **binds to the Makefile build-system interface (R07)** — jobs call `make <target>` rather than raw cargo commands — and runs:

1. `make fmt-check` — formatting (rustfmt, `--check`).
2. `make lint` — `cargo clippy --all-targets -- -D warnings`.
3. `make test` — default-build tests (MSRV 1.89 + latest stable matrix); `make build-release` compiles release mode.
4. `make coverage` — line coverage **≥ 95% on the default build** (C01).
5. `make mutation` — **`cargo-mutants` as a hard gate** (C02/N15), failing when the mutation score is below `MUTATION_SCORE` (default **80%**, matching the Go gremlins 80/80 convention; cargo-mutants has no built-in threshold, so the target parses its summary).
6. `make audit` (`cargo audit`) and `make deny` (`cargo deny check`) — dependency/SAST (S05).
7. **gitleaks** — a dedicated secret-scan hard-gate job over the repository's **full git history** on every PR (C03/N28); `actions/checkout` uses `fetch-depth: 0` and gitleaks runs `detect --source . --redact --verbose` (no `--no-git`); findings are fixed, not suppressed (S05).
8. **`ocr-native` build** — compiles vendored Tesseract/Leptonica (C++ + CMake), pre-provisions `rus.traineddata`, embeds eng+rus tessdata, and enforces the ≥ 85% coverage gate.

The **line-coverage gate is ≥ 95% on the default (pure-Rust) build** and **≥ 85% on the CI `ocr-native` build**, both on a bare runner (no runtime OCR packages). Measured on the default build: **~97%** (comfortably ≥ 95%); the `ocr-native` build sits **~91%** (≥ 85%). Per **Authorship (C12)**, the 95% floor is the default-build requirement; the `ocr-native` 85% gate is a **documented, scoped exception (C13)** — scoped to the smaller dedicated OCR-path surface, never lowering the default-build 95% floor (§11). (The vendored C++ build is slow on first compile — cache the compiled libraries between runs.)

Artifacts: coverage report; fail the build if the default-build 95% / `ocr-native` 85% line gate, the mutation gate, or the secret-scan gate is not met.

## 13. Dependencies

```toml
[dependencies]
rmcp = { version = "3.12.0", features = ["server", "transport-io"] }
anydoc = "0.2.5"                 # whole-document fallback / word-formats / legacy .ppt
pdf-render = "=2.0.2"            # pure-Rust PDF rasterizer (pinned exact)
pdf-inspector = "1.27.1"         # per-page PDF text + classification (PDF path)
csv = "1.4"                      # streaming CSV
calamine = "0.41.0"              # xls/xlsx
zip = { version = "9", default-features = false }   # PPTX OOXML
quick-xml = "0.43"               # slide XML parsing
docx-rs = "0.4.22"               # .docx generation (docx_create) — write-path-only, infrastructure/write/ only
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
schemars = "1"
base64 = "0.23"                  # decode optional `bytes` input
libc = "0.2"                     # O_NOFOLLOW (TOCTOU-safe opens)
sha2 = "0.11"                    # SHA-256 of embedded rus.traineddata
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "fmt", "json"] }
# optional, gated behind the `ocr-native` feature (default OFF):
tesseract-rs = { version = "0.6.0", features = ["embed-tessdata"], optional = true }

[dev-dependencies]
tokio-test = "0.4"
```

**Feature gate:** `tesseract-rs` is an **optional dependency** enabled by the `ocr-native` feature (default OFF). The default build is fully pure-Rust and needs **no C++ toolchain**. The full OCR binary is built with `--features ocr-native` in CI.

**No runtime system prerequisites.** Runtime has zero OS packages: no `libtesseract`, no `libleptonica`, no `tessdata` files, no `TESSDATA_PREFIX`. **Build-time requirements for `ocr-native`** (NOT runtime, NOT default build): a C++ compiler (`gcc`/`clang`), **CMake**, and **internet access** (to download Tesseract/Leptonica sources + training data).

**Build env var (required for `ocr-native`):** the build must set `TESSERACT_EMBED_LANGUAGES=eng,rus` (default is `eng,tur` — Russian is **not** included by default) and **pre-provision `rus.traineddata`** into the tesseract-rs tessdata cache dir before building (the crate only auto-downloads `eng`/`tur`). Use **`make build`** so this is not forgotten. See §4.2.1/§4.2.3.

## 14. Roadmap

| Round | Scope | Notes |
|-------|-------|-------|
| **R1 (done)** | PDF classification + per-page text extraction + OCR routing (pure-Rust PDF→image renderer + `tesseract-rs` OCR with embedded eng+rus tessdata); single self-contained binary; 95%/85% coverage (default/ocr-native) | `pdf-inspector` + `rmcp` + `tesseract-rs` (embed-tessdata) + pure-Rust renderer |
| **R2 (done)** | Per-format tool surface — `_info`/`_extract_markdown` for pdf/doc/docx/rtf/xls/xlsx/ppt/pptx/csv with dedicated adapters (`pdf-inspector`, `calamine`, `csv`, `zip`+`quick-xml`, `anydoc`); ranges per format; real bounded page-parallel OCR; `.xls`/`.xlsx` distinguished by magic bytes; mixed-PDF per-page interleaving resolved | Per-format use cases + adapters; `classify_document` retained as the single generic classifier |
| **R3 (candidate)** | **Document creation tools** — `docx_create` **shipped**; `xlsx`/`pptx`/`rtf`/`pdf` `*_create` **planned** (§16) — plus OCR quality, further backpressure/large-file streaming, optional HTTP transport, dedicated ODF/EPUB tools, scanned/mixed fixture coverage | `docx_create` done; remaining doc-creation design in §16 |

## 15. Open Questions

- **Renderer:** **DECIDED** — `pdf_render` is the chosen PDF page → image renderer (see §4.3); `rasterrocket` is rejected (native FreeType/OpenJPEG + broken crates.io), and `mupdf`/`pdfium-render` remain dropped. No longer open.
- **`rus` embedding + Cyrillic accuracy:** **VERIFIED working** — the `ocr-native` build (`--features ocr-native`) embeds `eng`+`rus`, the cache-dir `init` workaround (with size-check fast path) works end-to-end, and a real scanned Russian receipt PDF produced correct Cyrillic OCR (~1356 chars). The `init_embedded("eng+rus")` gotcha remains documented (§4.2.1). OCR quality still depends on scan quality; the **`tessdata_best` vs `fast`** size/accuracy tradeoff remains (see below).
- **Binary size / tessdata variant:** **DECIDED — ship `tessdata_best`** for OCR accuracy. `make prepare-tessdata` provisions `tessdata_best` (eng+rus ≈ 30.7 MB, ~22 MB over `fast`); the resulting single binary is ~50–72 MB, which is acceptable. `tessdata_fast` remains the smaller fallback (≈ 8 MB eng+rus) if binary size matters later (see §4.2.1).
- **OCR concurrency:** **IMPLEMENTED** — real bounded page-parallel OCR (semaphore sized to `OCR_CONCURRENCY` + `JoinSet` of `spawn_blocking` workers using `try_clone()`, capped by `OCR_MAX_PAGES`) in `PdfUseCase::ocr_pages_concurrently` (§7.2/§9). Minor remaining item: confirm clone-pool sizing (cores) vs the per-request-init fallback for production tuning.
- **OCR image preparation:** exact page→image parameters (resolution ~300 DPI, grayscale via `pixmap.data_as_u8_slice()` → luma) — validated by the renderer spike.
- **CLI vs MCP-only:** **DECIDED** — the binary ships **both**: MCP stdio server (default) and a standalone CLI (`classify`/`extract`/`serve`), dispatched in `main.rs` (see §8.4). No longer open.
- **Per-format tool surface:** **DECIDED** — the per-format `_info`/`_extract_markdown` tools ship alongside the single generic `classify_document`; the old `classify_pdf`/`extract_pdf`/`extract_pdf_text`/`extract_document` tools are removed (§8.2). No longer open.
- **`.xls`/`.xlsx` labeling:** **RESOLVED** — `.xls` vs `.xlsx` are now distinguished by **magic bytes** (`.xlsx` = ZIP `PK\x03\x04`; `.xls`/`.xlsb` = OLE `D0 CF 11 E0`) in `AnyDocExtractor::excel_kind`. The old "`.xls` is labeled `Xlsx`" caveat no longer holds.
- **Mixed-PDF per-page interleaving:** **RESOLVED** — PDF text extraction is now per-page (via `pdf-inspector`), so a Mixed PDF interleaves text and OCR pages in page order (§7.2/§9). The old "per-page interleaving not available" limitation is gone.
- **ODF / EPUB tools:** whether to add dedicated `_info`/`_extract_markdown` tools for `odt`/`ods`/`odp`/`epub` (currently only classified + CLI whole-document fallback via `anydoc`).
- **Fixtures:** whether to commit dedicated scanned/mixed/malformed/encrypted PDF fixtures (currently covered by unit tests + the `ocr-native` synthetic test).
- **Remote OCR:** whether a network OCR provider is required or if the pure-Rust engine (and stub) is sufficient.
- **Crate layout:** single-crate modules (default here) vs Cargo workspace — finalize when the codebase grows.

## 16. Document Creation

> **Status:** **Partially shipped.** **Phase 0 (scaffold) + Phase 1 (`docx_create`) are IMPLEMENTED and shipped** in the server (see §2). `docx_create` is a live, mutating tool that writes a generated `.docx` file within `ALLOW_WRITE_DIR`. **Phases 2–5 (`rtf_create`/`xlsx_create`/`pptx_create`/`pdf_create`) remain planned.** This section is the agreed, reconciled design (architect + developer + qa + ai-engineer) for document **generation** tools; the implemented `docx_create` portion is real, the rest is the forward design. The design is symmetric with the read path: **domain port → application use case → infrastructure adapter → interface `#[tool]`**.

### 16.1 Goal

Extend the server to **create** documents (`docx`, `xlsx`, `pptx`, `pdf`, `rtf`) from a neutral content specification, in addition to the existing read-only extraction. The feature is **additive** — it does not change any of the 19 read-only tools — and reuses the same Clean Architecture and the single-self-contained-binary constraint. **`docx_create` (Phases 0–1) is implemented and shipped**; `xlsx_create`/`pptx_create`/`rtf_create`/`pdf_create` (Phases 2–5) remain planned. The 19 read-only tools plus the shipped `docx_create` make a **20-tool surface** (19 read-only + 1 mutating).

### 16.2 Non-goals (for the creation feature)

- No **editing** of existing documents (create-new only).
- No **binary** `.xls` / `.ppt` generation (writing binary OLE is a large lift — out of R3; only the OOXML `.xlsx` / `.pptx` and textual formats are targeted).
- No conversion *to* PDF as a separate pipeline beyond the `pdf_create` tool.

### 16.3 Tool surface (per-format `*_create` — `docx_create` shipped, rest proposed)

Per-format tools mirror the read convention (`<format>_info` / `<format>_extract_markdown`), with `create` as the third verb. A single generic `create_document(kind, …)` is **rejected** (M04/M05/M07): creation has no discovery need, and per-format tools get a distinct `JsonSchema` so sending slide JSON to `docx_create` is a **protocol error** at the schema layer.

| Tool | Content input | Output |
|------|---------------|--------|
| `rtf_create` | `content` (Markdown) | `{ path, kind, bytes_written, overwritten }` |
| `docx_create` ✅ shipped | `content` (Markdown) | `{ path, kind, bytes_written, overwritten }` |
| `xlsx_create` | `table: { header, rows }` | `{ path, kind, bytes_written, overwritten }` |
| `pptx_create` | `slides[]` (title + bullets) | `{ path, kind, bytes_written, overwritten }` |
| `pdf_create` | `content` (Markdown) | `{ path, kind, bytes_written, overwritten }` |

Shared params (`create_params!` macro modeled on `source_params!`, deriving `serde::Deserialize` + `schemars::JsonSchema`): `path` (destination, within `ALLOW_WRITE_DIR`), `content` / `table` / `slides` (mutually exclusive by format), `title`, `author` (metadata), `overwrite: bool` (default `false`).

**Output:** structured JSON via the existing `json_result` helper (S15/N49) with `structuredContent` + a pretty text copy. `bytes_written` carries the **base64** of the generated file so a client can obtain the bytes without a disk write; the file is also persisted to `path` (see §16.4/§16.8). The base64 return is **capped** by `MAX_RETURN_CHARS` (a 250 MiB file does not inflate to a ~333 MiB response) → `ResourceLimit`.

### 16.4 Architecture (mirrors the read path)

**Domain** (`src/domain/`):
```rust
pub struct DocumentSpec {
    pub kind: DocumentKind,          // Docx | Xlsx | Pptx | Rtf | Pdf (writable set)
    pub content: DocumentContent,
    pub options: WriteOptions,
}
pub enum DocumentContent {
    Prose(String),                              // docx / rtf / pdf
    Table { header: Vec<String>, rows: Vec<Vec<String>> },  // xlsx
    Slides(Vec<String>),                        // pptx
}
pub struct WriteOptions { pub title: Option<String>, pub author: Option<String> }

/// Pure in-memory render of a DocumentSpec to file bytes. No filesystem.
pub trait DocumentWriter: Send + Sync {
    fn write(&self, spec: &DocumentSpec) -> Result<Vec<u8>, ExtractionError>;
}
```
- New `ExtractionError::Write(String)` variant (generation/serialization failures; distinct from `Io` for persist and `Unsupported` for unwritable kinds). Overwrite-refusal → `Io("destination exists…")`; output-size overflow → `ResourceLimit`.
- Unwritable kinds (`Doc`, `Xls`, `Ppt`, `Odt`, `Ods`, `Odp`, `Epub`, `Csv`, `Unknown`) → `Unsupported(kind)`.

**Application** (`src/application/create_document.rs`): one **generic** `CreateDocumentUseCase` (the write path is much narrower than the read path — one neutral content model, five formats — so a single use case + per-kind dispatch suffices). It holds a `HashMap<DocumentKind, Arc<dyn DocumentWriter>>`, validates the kind (fail fast at registration), caps output at `MAX_OUTPUT_BYTES` → `ResourceLimit`, and dispatches to the port. **Synchronous and pure** → ideal for the 95% gate with a fake `FakeWriter`; the only potentially heavy writer (PDF) can be wrapped in `tokio::task::spawn_blocking` in the async interface handler.

**Infrastructure** (`src/infrastructure/`): one adapter per writable format implementing `DocumentWriter`, wrapped in `std::panic::catch_unwind` (→ `Write`), errors mapped in `error_map.rs` (`map_write_error` → `ExtractionError::Write`); **no writer library reaches domain/application (A03)**.
- `write/mod.rs`: `make_writer(kind) -> Option<Arc<dyn DocumentWriter>>` + `catch_unwind_write` wrapper.
- `write/rtf.rs`, `write/docx.rs`, `write/xlsx.rs`, `write/pptx.rs`, `write/pdf.rs`: the five adapters.
- `file_writer.rs` (new): write-side validation/persistence — `canonicalize_within_write_dir`, `validate_write_destination(path, overwrite)`, `write_bytes_atomic(path, bytes, overwrite)`. Atomic temp-file + `fsync` + `rename`; `O_NOFOLLOW` + open/fstat-on-same-fd; `O_EXCL` (`create_new`) when `!overwrite` ⇒ **no silent overwrite**.

**Composition root** (`src/main.rs`): build `CreateDocumentUseCase`, register the five writers via `make_writer`, thread into `DocumentsServer::new(...)` and `run_cli(...)`; optional CLI `create <format> <dest> [--overwrite]` subcommand.

### 16.5 Content model & crate selection

A single neutral content model (Markdown prose / structured table / slides) is rendered by each adapter. Recommended generator crates (all **pure-Rust**, license-compatible with `deny.toml` allow-list, no native/system deps — keeping the default build pure-Rust and the single-self-contained binary):

| Format | Backing | License | Notes |
|--------|---------|---------|-------|
| `rtf_create` | hand-rolled RTF control words | n/a | trivial; escape non-ASCII via `\uN?` |
| `docx_create` | `docx-rs = "0.4.22"` | MIT ✓ | `Docx::new()` + `Paragraph::add_run` + `build() -> Vec<u8>` |
| `xlsx_create` | `rust_xlsxwriter = "0.107"` (official) | MIT OR Apache-2.0 ✓ | `Workbook::new()` + `save_to_buffer()`; default features empty |
| `pptx_create` | hand-built OOXML via existing `zip = "9"` + `quick-xml` | n/a | mirrors the PPTX **reader** (`presentation.rs`); no new dep |
| `pdf_create` | `pdf-writer = "0.16"` (typst) + embedded Unicode TTF (DejaVuSans) for Cyrillic | MIT OR Apache-2.0 ✓ | hardest; embed the TTF like the tessdata pattern |

**Rejected:** `printpdf` (license flipped to `MIT AND BSD-3-Clause` + default features pull native `rust-fontconfig`/`azul-layout`/`svg2pdf` — violates the single-binary / zero-runtime-deps rule) and `genpdf` (stale 2021 wrapper over the same fontconfig problem). Document these rejections here per the same rationale as `rasterrocket`/`mupdf` (§4.3). Re-verify `pdf-writer`'s transitive tree + licensing on the final bump (per the existing pdf-render license note).

**Content sanitization (S18):** the hand-built writers (`rtf_create`, `pptx_create`, `pdf_create`) must **escape/encode** all generated content — XML-escape text in slide parts, escape non-ASCII in RTF (`\uN?`), encode text in PDF — so generated content is data-only and never injects markup/control sequences.

### 16.6 Config (new env vars)

| Env var | Default | Purpose |
|---------|---------|---------|
| `ALLOW_WRITE_DIR` | `ALLOW_ROOT_DIR` (if unset); **fail closed** (writes disabled) if neither is set | Every create `path` is canonicalized and must be within this root; paths outside rejected. Never defaults writes to `/`. |
| `MAX_OUTPUT_BYTES` | `250 * 1024 * 1024` (250 MiB) | Cap on generated file size → `ResourceLimit`. |

`ALLOW_WRITE_DIR` is a **separate** env var from `ALLOW_ROOT_DIR` to allow least-privilege separation: a read-only deployment simply does not set it, disabling the write tools at the validation layer. Reuse `expand_tilde` + the comma/semicolon multi-root parsing in `config.rs`.

> **Least-privilege caveat (fallback):** because `ALLOW_WRITE_DIR` **defaults to `ALLOW_ROOT_DIR` when unset**, the read root becomes a write root unless the operator sets a **distinct** `ALLOW_WRITE_DIR`. Least-privilege separation between read and write roots is therefore **opt-in, not enforced** — for any deployment enabling the create tools (`docx_create`), set a **separate** `ALLOW_WRITE_DIR` (e.g. a dedicated output dir) rather than relying on the fallback, so writes cannot target the documents you also read. When neither var is set, writes stay **fail-closed** (disabled).

### 16.7 Security (write-side Δ vs the read-only trust model)

Adding writes changes the S14 model from **read-only arbitrary-file-read** to **read-write**. Before implementation, **re-run the S14 domain audit (§10.3)** for the write surface. The write path inherits the read path's discipline, mirrored for writes:

- **Path validation** (D1 analog): `canonicalize_within_write_dir` + a `symlink_metadata` pre-check that rejects existing/symlink/non-regular destinations + `create_new` (O_EXCL) temp + `rename`/`hard_link` persist (the final component is never followed), closing the check/write TOCTOU for the final component. (The read side additionally uses `O_NOFOLLOW` + fstat-on-the-same-fd; the write destination relies on the create_new/rename/hard_link construction rather than an fd-based O_NOFOLLOW open.)
- **No silent overwrite** (S12 HITL mechanism): `write_bytes_atomic` uses `O_EXCL` (`create_new`) when `!overwrite`, so an existing file is never touched without explicit opt-in.
- **Atomic persist**: write to a temp file in the same dir, `fsync`, `rename` — a crash never leaves a truncated target.
- **Resource caps**: `MAX_OUTPUT_BYTES` in the use case; `MAX_INPUT_BYTES` still guards inbound content; each → `ResourceLimit` (D2/D9 analog).
- **Panic isolation** (D8): every writer body wrapped in `catch_unwind` → `ExtractionError::Write`, never a process abort.
- **No shell-out / no network**: writers are in-process; the embedded PDF font is data, not a runtime dep.
- **File permissions (S22):** created files are written with a restrictive mode (`0600`), mirroring the log-file handling (L01) — generated document content is classified **Restricted** (§10.3(c)) and is now persisted.
- **Audit log (S27/L08):** every create/overwrite is access-logged via the standard L08 record with `path`, `content_len` (a **length**, never the content or its base64 — S02/L05), `overwrite`, `outcome` and `request_id`. The base64 `bytes_written` is returned **only in the tool output** (the intended client sink), never logged. The generic L08 access log is the S27 destructive-op record for the write surface; no separate audit channel exists.
- **Temp-file safety:** the atomic-write temp file uses an **unpredictable random suffix** and `create_new`/`O_EXCL` (no predictable-name symlink attack in the untrusted tree); a not-yet-existing destination is validated by canonicalizing its **parent** and opening the final component with `O_NOFOLLOW`.
- **Generated content is inert data (D10):** content rendered by a create tool (which may be prompt-influenced) is **data-only** — never re-executed as a path/command and never influencing routing; once written it remains inert on disk.
- **Write-side zip-slip ruled out:** the hand-built `pptx_create` writer emits **only constant server-authored member names** (fixed `[Content_Types].xml`, `_rels/.rels`, `ppt/presentation.xml`, `ppt/slides/slideN.xml`) — no member name is derived from input, so zip-slip is impossible by construction.
- **S10 justification:** the create tools are `openWorldHint:true` yet restricted to `ALLOW_WRITE_DIR`; this is a deliberate, narrow, **write-only** root separate from `ALLOW_ROOT_DIR`, so the open-world annotation reflects filesystem interaction while access stays scoped and least-privileged.

### 16.8 Annotations & S12 HITL

The five create tools are **mutating**, so their Annotations differ from the 19 read-only tools:

- `readOnlyHint: false` (writes a file), `openWorldHint: true` (interacts with the filesystem beyond passed-in args).
- `destructiveHint: true` — `overwrite` is a capability; annotations are static per tool, so they reflect the worst case → the **S12** HITL trigger (a conforming client confirms before a mutating `tools/call`, never auto-retries a failed write).
- `idempotentHint: true` — generation is deterministic and re-creating with `overwrite=true` yields identical bytes (X02); note in the `description` that create-only semantics without overwrite are *not* idempotent.
- **S03 read→write grouping:** clients should partition `readOnlyHint=true` from `readOnlyHint=false` tools and require confirmation before a mutating call. The server also enforces writes at the application layer (allowlist + refusal) — annotations are advisory.
- `S12` and `X02`, previously "N/A — all tools read-only" (§10.3(e)), are now **live** for the shipped `docx_create` (see §10.3(e)) and will apply to the remaining planned create tools as they land.
- **Impact on existing tests:** the test asserting every tool is `readOnlyHint: true` (`all_tools_carry_read_only_annotations`, `server.rs`) is updated to **partition read vs write tools**, plus a companion write-annotation test for `docx_create`.

### 16.9 Testing

- **Unit** (application `CreateDocumentUseCase` + `FakeWriter`): happy-path dispatch, unwritable-kind rejection (writer never called), per-kind dispatch, `MAX_OUTPUT_BYTES` cap → `ResourceLimit` (with an explicit `> vs >=` boundary test for the mutation gate), error passthrough (`Io`/`ResourceLimit`/`Malformed`), overwrite-flag forwarding. `FakeWriter` uses the **real** `DocumentSpec`/`ExtractionError`.
- **Integration round-trip** (the core validity + coverage signal): generate with the writer, then **re-read with the same binary's existing readers** and assert content. Matrix: `docx_create`/`rtf_create` → `AnyDocTextReader`; `xlsx_create` → `CalamineSpreadsheetReader`; `pptx_create` → `AnyDocPresentationReader`; `pdf_create` → `classify` + `PdfTextSource` (**structure-only**: kind, page count, `TextBased`, no OCR pages — full content/OCR round-trip is deferred to a `#[cfg(feature="ocr-native")]` test because the default build has no OCR). Plus overwrite-refused/allowed, outside-root, nonexistent-parent, and magic-byte classify checks.
- **Cross-kind rejections** (interface): bad spec → tool-level error; malformed invocation (wrong content shape for the tool) → protocol error.
- Keep the whitelist/size-cap/error-mapping **pure** in the use case (fake-testable) and the adapters **thin** to preserve the ≥95% default-build / ≥85% `ocr-native` gates and the ≥80% mutation gate.

### 16.10 Phased plan (pilot-first)

1. **Phase 0 — Scaffold:** `DocumentSpec`/`DocumentContent`/`WriteOptions` + `DocumentWriter` port + `ExtractionError::Write` + `CreateDocumentUseCase` + `file_writer.rs` + one `#[tool]` scaffold returning `Unsupported` for all kinds. Locks the architecture, the base64-return + write contract, annotations, and test scaffolding (fake `FakeWriter`). ✅ **DONE — shipped.**
2. **Phase 1 — `docx_create`** (`docx-rs`): validates the full port→adapter→tool path with a mature pure-Rust crate + round-trip test. ✅ **DONE — shipped.**
3. **Phase 2 — `xlsx_create`** (`rust_xlsxwriter`): simplest robust crate. ⏳ **Planned.**
4. **Phase 3 — `pptx_create`** (hand-built OOXML, mirrors `presentation.rs`). ⏳ **Planned.**
5. **Phase 4 — `rtf_create`** (trivial). ⏳ **Planned.**
6. **Phase 5 — `pdf_create`** (`pdf-writer` + embedded DejaVu TTF): most complex — do last. ⏳ **Planned.**

Each phase: adapter + `#[cfg(test)]` unit tests + a round-trip integration test; verify `cargo fmt`, `cargo clippy -D warnings`, `cargo deny check`, `cargo audit`, `cargo llvm-cov --fail-under-lines 95` after each phase. The S14 domain audit (§10.3) now covers the shipped write surface; re-run it for each new write format as it lands.

### 16.11 Open questions

- **PDF Cyrillic scope:** embed DejaVu TTF from the start (pattern proven with tessdata) vs Latin + basic layout first. This is the only non-trivial engineering; likely the deciding factor for pdf_create scheduling.
- **`*_create` vs `*_replace` split:** single tool with `overwrite` (recommended) vs separate create-only (`destructive_hint=false`) and replace (`destructive_hint=true`) tools for cleaner annotation honesty.
- **PDF layout fidelity** (line-wrap, page-break) vs the `rust_xlsxwriter`/`docx-rs` fidelity — acceptable to keep simple for R3.
- **`csv_create`:** whether to add it (trivial via the existing `csv` crate) — not in the R3.0 tool set above but trivially addable.
- **`ALLOW_WRITE_DIR` semantics** for the CLI `create` subcommand.
