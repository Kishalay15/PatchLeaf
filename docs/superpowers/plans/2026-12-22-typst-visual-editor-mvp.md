# Typst Visual Click-to-Edit MVP Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a minimal local desktop/web tool (`typst-edit`) that opens any `.typ` file, renders its exact Typst preview in a browser, lets a non-coder click any literal text or string argument on the page to edit it inline, safely patches the `.typ` source byte range, recompiles, and exports PDF.

**Architecture:** Single Rust binary embedding `typst` 0.15.1 (`typst`, `typst-layout`, `typst-svg`, `typst-pdf`, `typst-kit`) served over `127.0.0.1` via `tiny_http` (no tokio/axum, no npm/bundler). A single embedded `src/ui.html` renders each page's SVG and overlays hit-boxes mapped from Typst `Span` → `(file, byte_start..byte_end)`. Every edit dry-runs compilation in memory before atomically writing disk.

**Tech Stack:** Rust (`1.100+`), `typst = "=0.15.1"`, `typst-layout`, `typst-svg`, `typst-pdf`, `typst-kit`, `tiny_http = "0.12"`, `serde` + `serde_json`, vanilla HTML/CSS/JS.

## Global Constraints

- Directory: `/home/kishalay/Documents/Resumes/Pdf Latex Changer`
- Commits: Conventional Commits, caveman-commit style (`≤50` chars subject, imperative, lowercase after type, no period, why-over-what body only when needed)
- Ponytail ultra: zero extra deps (no tokio, no axum, no frontend build step, no DB, no abstractions beyond 4 focused Rust files + 1 HTML file)
- Safety: never overwrite `.typ` on failed compile; reject stale `expected_old` mismatch; keep `.bak` backup on first write of each file; never escape outside project root directory on file reads/writes
- Scope: `.typ` MVP only (no `.tex`, no drag-and-drop layout builder, no AST add/delete bullet yet)

## Review Focus

1. **Multi-line wrapped paragraph / hyphenated text** sharing one `Span`: all rendered line rects must group under one edit region so editing updates the full source text, not one line.
2. **Macro string arguments** (e.g. `#internship("ASHLAR LAW", ..., "Jan 2026 – Feb 2026")`): display unquoted text, preserve quotes and escape `\` / `"` on save.
3. **Special Typst characters typed by non-coders** (`#`, `$`, `*`, `_`, `[`, `]`, `@`, `<`, `>`, `` ` ``, `\`): must escape cleanly so edits never break syntax or trigger accidental code execution.
4. **Stale byte range / non-UTF-8 char boundary / out-of-bounds offset**: must return `Err` cleanly without panicking or mutating disk.
5. **Failed compile or path traversal** (e.g. `../secret.typ`): must reject with `400`, keep file on disk unchanged, and restrict edits/reads to project root.

---

### File Structure

- `Cargo.toml` — minimal dependencies locked to Typst `0.15.1`
- `src/world.rs` — `LocalWorld` implementing `typst::World` (system + embedded fonts, local file/image loading rooted at project dir, in-memory source override for dry-run compile)
- `src/spans.rs` — `EditRegion`, `SpanKind`, `EditRequest`, `extract_edit_regions`, `apply_edit`, `escape_typst_text`, `escape_typst_str` + unit tests
- `src/main.rs` — CLI (`typst-edit <file.typ> [--port 7878]`) + `tiny_http` endpoints (`/`, `/api/state`, `/api/edit`, `/api/undo`, `/api/pdf`) + atomic write with `.bak` backup
- `src/ui.html` — single-file vanilla UI (zoom, download PDF, undo, SVG pages, span-grouped hover/click overlay, inline editor popover, error banner)
- `.gitignore` — ignore `/target` and `*.bak`

---

### Task 1: Project Scaffold & `LocalWorld` (`typst` 0.15.1)

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `src/world.rs`, `src/main.rs` (minimal stub compiling a sample `.typ`)

**Interfaces:**
- Produces:
  - `pub struct LocalWorld`
  - `pub fn LocalWorld::new(main_path: PathBuf) -> Result<Self, String>`
  - `pub fn LocalWorld::compile(&self) -> Result<PagedDocument, Vec<String>>`
  - `pub fn LocalWorld::set_override(&mut self, path: &Path, content: String)`
  - `pub fn LocalWorld::clear_override(&mut self, path: &Path)`
  - `pub fn LocalWorld::root(&self) -> &Path`
  - `pub fn LocalWorld::read_source_text(&self, file_id: FileId) -> Option<(PathBuf, String)>`
  - `pub fn LocalWorld::resolve_path(&self, rel: &str) -> Result<PathBuf, String>` (rejects `..` escapes outside `root`)

- [ ] **Step 1: Create `.gitignore` and `Cargo.toml` with exact `typst = "=0.15.1"` crates + `tiny_http`, `serde`, `serde_json`**
- [ ] **Step 2: Write unit test in `src/world.rs` covering:**
  - compiling minimal in-memory `.typ` to 1-page `PagedDocument`
  - rejecting path traversal (`../etc/passwd`) via `resolve_path`
  - dry-run `set_override` changing compiled output without touching disk
- [ ] **Step 3: Implement `LocalWorld` in `src/world.rs`** (note: verify exact `typst-kit` 0.15.1 font loader feature names from compiler/registry before finalizing `Cargo.toml`)
- [ ] **Step 4: Run `cargo test world` and verify pass**
- [ ] **Step 5: Commit (`feat: add typst world loader`)**

---

### Task 2: Span Extraction & Safe Source Patching (`src/spans.rs`)

**Files:**
- Create: `src/spans.rs`
- Modify: `src/main.rs` (declare `mod spans;`)

**Interfaces:**
- Consumes: `PagedDocument`, `LocalWorld` from Task 1
- Produces:
  - `#[derive(Serialize)] pub enum SpanKind { MarkupText, StringLiteral, Locked }`
  - `#[derive(Serialize)] pub struct Rect { pub x: f64, pub y: f64, pub w: f64, pub h: f64 }`
  - `#[derive(Serialize)] pub struct EditRegion { pub id: String, pub page: usize, pub file: String, pub start: usize, pub end: usize, pub kind: SpanKind, pub raw: String, pub text: String, pub rects: Vec<Rect> }`
  - `#[derive(Deserialize)] pub struct EditRequest { pub file: String, pub start: usize, pub end: usize, pub kind: SpanKind, pub expected_old: String, pub new_text: String }`
  - `pub fn extract_edit_regions(doc: &PagedDocument, world: &LocalWorld) -> Vec<EditRegion>`
  - `pub fn apply_edit(src: &str, req: &EditRequest) -> Result<String, String>`

- [ ] **Step 1: Write failing unit tests in `src/spans.rs` covering all 5 Review Focus cases:**
  - `groups_multiline_span_rects`: single wrapped sentence produces 1 `EditRegion` with ≥2 `rects`
  - `extracts_macro_string_arg`: `#let f(s) = s; #f("Hello")` yields `StringLiteral` with `text: "Hello"`, `raw: "\"Hello\""`, and editing to `He said "hi" \ ok` keeps quotes and escapes `\` and `"`
  - `escapes_markup_specials`: editing `MarkupText` with `# $ * _ [ ] @ < > \` \`` produces valid Typst that compiles without error
  - `rejects_stale_or_invalid_range`: mismatched `expected_old`, out-of-bounds `end`, and mid-UTF-8 byte offset all return `Err`
  - `locks_computed_span`: computed string concat/loop text is classified as `Locked` (non-editable)
- [ ] **Step 2: Run `cargo test spans` and verify fail**
- [ ] **Step 3: Implement `extract_edit_regions` (recursive `Frame` walk accumulating `Transform`, grouping by `(page, file, start, end)`, AST node classification via `Source::root` / `LinkedNode`) and `apply_edit` + escaping helpers**
- [ ] **Step 4: Run `cargo test spans` and verify pass**
- [ ] **Step 5: Commit (`feat: add span extraction and safe patching`)**

---

### Task 3: HTTP Server, Dry-Run Rollback, Undo & Atomic Save (`src/main.rs`)

**Files:**
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `LocalWorld` (Task 1), `extract_edit_regions`, `apply_edit`, `EditRegion`, `EditRequest` (Task 2)
- Produces: HTTP server on `127.0.0.1:<port>` (default `7878`):
  - `GET /` → `text/html; charset=utf-8` (`include_str!("ui.html")`)
  - `GET /api/state` → `{ file, can_undo, pages: [{ width, height, svg, regions }] }`
  - `POST /api/edit` → dry-run compiles in memory; on success saves `.bak` once, writes file atomically (tmp + rename), pushes previous text onto undo stack, returns updated state; on error clears override and returns `400 { error }` with disk unchanged
  - `POST /api/undo` → pops last snapshot, writes atomically, returns updated state
  - `GET /api/pdf` → `application/pdf` from `typst_pdf::pdf(&doc, &Default::default())`

- [ ] **Step 1: Write integration test (calling shared `AppState` methods without needing a live socket) proving:**
  - valid edit updates file on disk and enables `undo()`
  - invalid/broken edit returns `Err` and leaves file bytes on disk identical
  - path traversal edit (`file: "../outside.typ"`) returns `Err`
  - `export_pdf()` returns non-empty `%PDF-` bytes
- [ ] **Step 2: Run `cargo test app` and verify fail**
- [ ] **Step 3: Implement `AppState` + `tiny_http` request loop + CLI parsing (`<file.typ> [--port N]`)**
- [ ] **Step 4: Run `cargo test` and verify pass**
- [ ] **Step 5: Commit (`feat: add local http api and atomic save`)**

---

### Task 4: Embedded Visual Editor UI (`src/ui.html`)

**Files:**
- Create: `src/ui.html`

**Interfaces:**
- Consumes: `/api/state`, `/api/edit`, `/api/undo`, `/api/pdf` from Task 3

- [ ] **Step 1: Build single-file `src/ui.html`:**
  - Top toolbar: file name, zoom (`-` / `100%` / `+`), Undo button (disabled when `!can_undo`), Download PDF button, subtle hint (`Click text to edit · Ctrl+Enter or Save`)
  - Page list: each page renders `svg` inside a `position: relative` container scaled identically to `page.width × page.height` (SVG points → CSS px via `zoom`), with `.hit` overlay `<div>`s positioned over every `rect`
  - Hovering any `.hit` highlights all rects with the same `region.id` (light blue tint for editable, muted gray cursor `not-allowed` for `Locked`)
  - Clicking an editable region opens an anchored popover `<textarea>` prefilled with `region.text`, with Save + Cancel (`Esc` cancels, `Enter` saves single-line / `Ctrl+Enter` saves multi-line)
  - On `400` response, display clear error toast and keep original text intact
- [ ] **Step 2: Run `cargo build --release` (or `cargo build`) and smoke-test end-to-end against real `kishalay-resume/resume.typ` and `Mini/Madhurima_Das_CV.zip`'s `cv.typ` (extracted to `/tmp` so originals are untouched!)**
  - Verify `GET /api/state` returns valid pages + editable regions + zero panics
  - Verify `POST /api/edit` updates a real string in `/tmp` copy and updates `svg` + `/api/pdf`
  - Verify `POST /api/undo` restores exact original bytes
  - Verify `POST /api/edit` with `../` traversal returns `400`
- [ ] **Step 3: Commit (`feat: add inline preview editor ui`)**

---

### Task 5: README & Final Verification

**Files:**
- Create: `README.md` (10-line quickstart: build, run on any `.typ`, known MVP limits)

- [ ] **Step 1: Write concise `README.md`**
- [ ] **Step 2: Run `cargo test` and verify clean `git status` + `git log --oneline`**
- [ ] **Step 3: Commit (`docs: add usage readme`)**
