# mcp-documents — development / build wrapper.
#
# Two build modes:
#   * `make build-local` — default features (pure Rust, no C++/CMake needed).
#   * `make build`       — full self-contained binary WITH OCR (`ocr-native`).
#       Requires a C++ compiler + CMake + internet, and pre-provisioned
#       `rus.traineddata` (see SPEC §4.3).

# Rust/LLVM tools
CARGO    := cargo
RUSTFMT  := cargo fmt
CLIPPY   := cargo clippy

# Full (OCR-enabled) build env. The default tessdata languages are eng,tur —
# we require Russian, so embed eng+rus. `prepare-tessdata` guarantees both
# eng.traineddata and rus.traineddata exist in the tesseract-rs cache dir
# before building. See SPEC §4.3.
EMBED_LANGS := eng,rus

# tesseract-rs tessdata cache dir (per-OS), and the source mirror for the
# training data. We always need English + Russian.
UNAME_S := $(shell uname -s)
ifeq ($(UNAME_S),Darwin)
TESSDATA_DIR := $(HOME)/Library/Application Support/tesseract-rs/tessdata
else
TESSDATA_DIR := $(HOME)/.tesseract-rs/tessdata
endif
TESSDATA_MIRROR := https://cdn.jsdelivr.net/gh/tesseract-ocr/tessdata_best@main
TESSDATA_LANGS  := eng rus

.PHONY: build build-ocr build-local prepare-tessdata test test-ocr coverage coverage-ocr fmt fmt-check lint check-ocr check mutation audit deny build-release

## Ensure eng.traineddata + rus.traineddata exist in the tesseract-rs cache dir
## (download them from a mirror if missing). Required before any `ocr-native`
## build, otherwise `rus` silently fails to embed.
prepare-tessdata:
	mkdir -p "$(TESSDATA_DIR)"
	@for lang in $(TESSDATA_LANGS); do \
		f="$(TESSDATA_DIR)/$$lang.traineddata"; \
		if [ ! -f "$$f" ]; then \
			echo "==> downloading $$lang.traineddata -> $$f"; \
			curl -fL --retry 3 --retry-all-errors --retry-delay 2 -o "$$f" "$(TESSDATA_MIRROR)/$$lang.traineddata"; \
		else \
			echo "==> $$lang.traineddata already present"; \
		fi; \
	done
	@# Supply-chain guard: verify rus against the pinned SHA-256 (matches
	@# RUS_TESSDATA_SHA256 in src/infrastructure/tesseract_ocr.rs).
	@echo "b617eb6830ffabaaa795dd87ea7fd251adfe9cf0efe05eb9a2e8128b7728d6b6  $(TESSDATA_DIR)/rus.traineddata" | sha256sum -c -

## Full self-contained binary with OCR (needs C++/CMake + eng+rus tessdata).
build: prepare-tessdata
	TESSERACT_EMBED_LANGUAGES=$(EMBED_LANGS) $(CARGO) build --release --features ocr-native

## OCR build via the standard make interface (N31). Mirrors `build` (depends on
## prepare-tessdata so eng+rus is provisioned and rus is SHA-256 verified) but
## is the target the `ocr-native` CI job binds to.
build-ocr: prepare-tessdata
	TESSERACT_EMBED_LANGUAGES=$(EMBED_LANGS) $(CARGO) build --release --features ocr-native

## Local build with default features (pure Rust, no OCR).
build-local:
	$(CARGO) build

## Run all tests (default features).
test:
	$(CARGO) test

## Run all tests with the OCR feature enabled (N31).
test-ocr:
	TESSERACT_EMBED_LANGUAGES=$(EMBED_LANGS) $(CARGO) test --features ocr-native

## Line coverage (≥ 95% target on the default build) via cargo-llvm-cov.
coverage:
	$(CARGO) llvm-cov --html
	$(CARGO) llvm-cov --fail-under-lines 95

## Line coverage (≥ 85% target on the ocr-native build) via cargo-llvm-cov.
coverage-ocr:
	TESSERACT_EMBED_LANGUAGES=$(EMBED_LANGS) $(CARGO) llvm-cov --features ocr-native --html
	TESSERACT_EMBED_LANGUAGES=$(EMBED_LANGS) $(CARGO) llvm-cov --features ocr-native --fail-under-lines 85

## Format source.
fmt:
	$(RUSTFMT)

## Lint with warnings denied.
lint:
	$(CLIPPY) --all-targets -- -D warnings

## Format check (CI) — fails if the tree is not formatted.
fmt-check:
	$(RUSTFMT) --check

## Mutation testing hard gate (cargo-mutants). Requires `cargo install
## cargo-mutants`. The gate FAILS when the mutation score (caught /
## (caught+missed)) is below $(MUTATION_SCORE)% (default 80, matching the Go
## gremlins 80/80 convention). cargo-mutants has no built-in score threshold, so
## we parse its summary line; the full survivor list is kept in
## /tmp/mcp-mutants.log for review. Survivors are a coverage-quality signal (C02).
MUTATION_SCORE ?= 80

mutation:
	@$(CARGO) mutants > /tmp/mcp-mutants.log 2>&1 || true; \
	summary=$$(grep -E 'mutants tested' /tmp/mcp-mutants.log | tail -1); \
	if [ -z "$$summary" ]; then \
		echo "mutation: no cargo-mutants summary; output below" >&2; cat /tmp/mcp-mutants.log >&2; exit 1; \
	fi; \
	caught=$$(printf '%s' "$$summary" | sed -nE 's/.* ([0-9]+) caught.*/\1/p'); \
	missed=$$(printf '%s' "$$summary" | sed -nE 's/.* ([0-9]+) missed.*/\1/p'); \
	if [ -z "$$caught" ] || [ -z "$$missed" ]; then \
		echo "mutation: could not parse summary: $$summary" >&2; exit 1; \
	fi; \
	score=$$(( caught * 100 / (caught + missed) )); \
	echo "mutation score: $$score% (threshold $(MUTATION_SCORE)%)"; \
	if [ "$$score" -ge "$(MUTATION_SCORE)" ]; then \
		echo "mutation: PASS"; \
	else \
		echo "mutation: FAIL — score $$score% < $(MUTATION_SCORE)%; $$missed mutants survive; see /tmp/mcp-mutants.log" >&2; exit 1; \
	fi

## Dependency security audit (RustSec advisory DB).
audit:
	$(CARGO) audit

## License + advisory + ban policy check.
deny:
	$(CARGO) deny check

## Release build (default features) — compile-check that release mode builds.
build-release:
	$(CARGO) build --release

## Compile-check the OCR feature (still needs C++/CMake + rus.traineddata).
check-ocr:
	TESSERACT_EMBED_LANGUAGES=$(EMBED_LANGS) $(CARGO) check --features ocr-native

## Format check + lint + test (CI gate equivalents).
check: fmt lint test
