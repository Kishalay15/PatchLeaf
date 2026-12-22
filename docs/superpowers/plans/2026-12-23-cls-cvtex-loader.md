# `.cls` Support, `cv.tex` Local Fallback, and Loading Screen Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable opening `.cls` files (resolving to the sibling `.tex` that uses them, with `.hrule`/`.rule` line editing), make `/home/kishalay/Documents/Resumes/Mini/cv.tex` open cleanly without modifying it on disk when `mathptmx`/`ptmr7t.tfm` is missing locally, and display a skeleton loading placeholder while a selected file compiles.

**Architecture:**
1. **Instant loader (`src/main.rs` + `src/ui.html`):** Split file selection (`POST /api/pick`, stores `AppState.pending_open: Option<PathBuf>` and returns `{ file }`) from compilation (`POST /api/open`, consumes `pending_open` and returns `StateResponse` or `{ error, file }`). UI immediately displays a skeleton paper shimmer loader with filename between the two calls (and during `Retry`).
2. **`.cls` direct open & `\rule` support (`src/main.rs` + `src/latex.rs`):** Accept `.cls` in `rfd::FileDialog` and `load_backend` by finding a sibling `.tex` whose `\documentclass{...}` matches the `.cls` stem; keep `SpanKind::Rule` editing restricted to `\hrule` and `\rule{width}{height}` inside `.tex`/`.cls` (dry-run via temp-first `TEXINPUTS`).
3. **`mathptmx` local temp fallback (`src/latex.rs`):** When `pdflatex` fails specifically on missing `ptmr7t`/`ptmb7t`/`ptmri7t`/`ptmbi7t` (i.e. `texlive-fonts-recommended` absent) and both `xelatex` and `/usr/share/fonts/opentype/urw-base35/NimbusRoman-Regular.otf` exist, retry **in the temp dir only** with `\usepackage{fontspec}` + `NimbusRoman` OpenType swap. Always keep `src_text` byte offsets from the **unmodified** original file so edits patch the user's real `.tex` accurately.

**Tech Stack:** Rust 2024 (stdlib only, no `Cargo.toml` changes), `rfd`, `xelatex`/`pdflatex`, `pdftotext`, `pdftocairo`, vanilla HTML/CSS/JS.

## Global Constraints
- Zero new crate dependencies (`Cargo.toml` untouched).
- Never modify user's `.tex`/`.cls` files when opening/previewing; `-no-shell-escape` on every TeX run.
- `POST /api/open` only opens the `pending_open` path returned by `POST /api/pick` (no arbitrary filesystem path parameter accepted over HTTP).
- Keep `Kishalay Lahiri <kishalaylahiri@gmail.com>` as sole contributor (no `Co-Authored-By`).

## Review Focus
- `cv.tex` fallback MUST keep source byte offsets from the original file (not the temp-substituted string), so clicking & editing text, `\href`, image, and `resume.cls` `\hrule` patches the real file with zero corruption.
- `POST /api/open` called without a prior `/api/pick` must return `400` without touching state.
- Opening a `.cls` file with no matching sibling `.tex` must return a clear `400` error naming the `.cls` file.
- Replacing `\rule{width}{height}` or `\hrule` must validate width/thickness strictly via `parse_rule_spec` and keep dry-run + `.bak` + Undo intact.
- Cancelling the OS file dialog during `/api/pick` must leave the current screen untouched (never stuck on the loader).

---

### Task 1: Instant file-open loader (`POST /api/pick` + `POST /api/open` + skeleton UI)

**Files:**
- Modify: `src/main.rs`
- Modify: `src/ui.html`

- [ ] **Step 1: Add failing test** `app_pick_and_open_pending_flow` in `src/main.rs` verifying `open_pending()` rejects when empty, and opens & clears `pending_open` once set.
- [ ] **Step 2: Run test to verify failure** (`cargo test --offline tests::app_pick_and_open_pending_flow`).
- [ ] **Step 3: Implement** `pending_open: Option<PathBuf>`, `set_pending_open`, `open_pending`, `POST /api/pick` returning `{ file }` immediately, `POST /api/open` consuming `pending_open` and returning `{ error, file }` on compile failure, and Stitch-matched shimmer skeleton loader in `src/ui.html`.
- [ ] **Step 4: Run tests** (`cargo test --offline tests::app_pick_and_open_pending_flow`).

### Task 2: `.cls` direct open + `\rule{width}{height}` editing + `mathptmx` temp fallback

**Files:**
- Modify: `src/latex.rs`
- Modify: `src/main.rs`

- [ ] **Step 1: Write failing tests** in `src/latex.rs`:
  - `latex_mathptmx_falls_back_to_local_nimbus_without_touching_source` (compiles minimal `\usepackage{mathptmx}` `.tex`, verifies regions + original `raw`/offsets intact + disk unchanged).
  - `latex_resolves_cls_to_sibling_tex` (creates `mycv.cls` + `cv.tex` using `\documentclass{mycv}`, resolves `mycv.cls` → `cv.tex`, errors when no sibling `.tex` matches).
  - `latex_edits_and_removes_rule_command` (verifies `\rule{3cm}{1pt}` detected as `SpanKind::Rule`, resized to `\rule{0.5\linewidth}{2pt}`, removed to `\relax`).
- [ ] **Step 2: Run tests to verify failure** (`cargo test --offline latex::tests`).
- [ ] **Step 3: Implement** `resolve_cls_to_tex(cls_path: &Path) -> Result<PathBuf, String>`, `mathptmx_to_nimbus_fallback(src: &str) -> Option<String>` in `build_in_temp` (preserving unmodified `src_text` for span extraction!), and `\rule{w}{h}` parsing/formatting alongside `\hrule` in `src/latex.rs` + wire `.cls` filter and `load_backend` in `src/main.rs`.
- [ ] **Step 4: Run full test suite and build** (`cargo test --offline && cargo build --offline`).

### Task 3: End-to-end verification on real `Mini/cv.tex`, `Mini/resume.cls`, `kl/resume.cls`

- [ ] **Step 1:** Run `node --check` on `src/ui.html` JS.
- [ ] **Step 2:** Smoke-test scratch copies of `Mini/cv.tex` + `Mini/resume.cls` + logo AND opening `kl/resume.cls` directly via HTTP API (confirm `cv.tex` opens, extracts regions + logo + `resume.cls` `\hrule` rules, edits cleanly without modifying originals!).
- [ ] **Step 3:** Commit in `caveman-commit` format (no `Co-Authored-By`).
