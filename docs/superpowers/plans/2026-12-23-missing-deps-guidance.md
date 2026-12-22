# Missing Local Dependencies Detection & Guidance Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When opening/compiling a document fails due to missing local TeX/Poppler tools, packages, or fonts, detect them and show a plain-English "Missing local setup" box with safe OS-aware copyable install commands and the existing Retry button.

**Architecture:** Keep `Result<..., String>` signatures intact across `AppState` and `LatexWorld`. Add a single pure parser `latex::detect_missing_deps(err_msg: &str) -> Vec<MissingDep>` (plus testable `detect_missing_deps_for(err_msg, mgr)`) mapping (1) missing binaries (`pdflatex`, `xelatex`, `pdftotext`, `pdftocairo`), (2) ``File `foo.sty' not found`` / `.cls`, (3) `ptmr7t`/`ptmb7t`/`ptmri7t`/`ptmbi7t` `Metric (TFM) file not found`, and (4) `fontspec` `The font "X" cannot be found`. Attach `missing` to error JSON on `/api/state`, `/api/open`, and `/api/edit`. Render a safe copy-command box in `src/ui.html` (auto-collapsing raw compiler log when `missing` is present).

**Tech Stack:** Rust 2024 (stdlib only, no `Cargo.toml` changes), vanilla HTML/CSS/JS.

## Global Constraints
- Zero new crate dependencies (`Cargo.toml` untouched).
- No automatic `sudo` / `apt` / `pacman` / `winget` execution — copy-command + Retry only.
- Sanitize any package/font name extracted from TeX output before embedding in a copyable shell command (alphanumeric, `-`, `_`, `.` only — block `;`, `&&`, backticks, quotes, spaces/shell metacharacters).
- Keep `Kishalay Lahiri <kishalaylahiri@gmail.com>` as sole contributor (no `Co-Authored-By`).

## Review Focus
- Real syntax errors (e.g. `Undefined control sequence`) must return `missing: []` and keep the raw compiler log expanded.
- Multiple missing TFM metrics (`ptmr7t`, `ptmb7t`, `zptmcm7t`) must deduplicate into one `texlive-fonts-recommended` suggestion.
- Malicious `.tex` package/font names containing shell metacharacters (e.g. ``foo;rm -rf /'``) must not be echoed into a copyable shell command.
- Missing binary errors (`failed to run pdflatex: ... No such file or directory` / `pdftotext failed: ...`) must map cleanly across `Apt`, `Dnf`, `Pacman`, `Brew`, `Winget`.
- Opening a file with missing `foo.sty` must show the Copy button + working Retry button and keep the raw compiler log accessible inside `<details>`.

---

### Task 1: Missing dependency detector (`src/latex.rs`)

**Files:**
- Modify: `src/latex.rs`

**Interfaces:**
- Produces: `pub struct MissingDep { pub label: String, pub reason: String, pub command: String }`, `pub fn detect_missing_deps(err_msg: &str) -> Vec<MissingDep>`, `PkgMgr` + `detect_missing_deps_for(err_msg: &str, mgr: PkgMgr) -> Vec<MissingDep>` (for deterministic unit tests).

- [ ] **Step 1: Write failing tests** for binaries (`pdflatex`/`xelatex`/`pdftotext`/`pdftocairo`), `.sty`/`.cls`, `mathptmx`/TFM dedup, `fontspec` font, syntax-error negative case, shell-metacharacter rejection, and OS package manager formatting.
- [ ] **Step 2: Run tests to verify failure** (`cargo test --offline latex::tests::detects_missing`).
- [ ] **Step 3: Implement** `MissingDep`, `PkgMgr`, `current_pkg_mgr()`, `detect_missing_deps_for()`, `detect_missing_deps()`.
- [ ] **Step 4: Run tests to verify pass**.

### Task 2: API attachment (`src/main.rs`) & Error card UI (`src/ui.html`)

**Files:**
- Modify: `src/main.rs`
- Modify: `src/ui.html`

- [ ] **Step 1: Attach `missing: latex::detect_missing_deps(&e)`** to error JSON returned by `/api/state`, `/api/open`, and `/api/edit`.
- [ ] **Step 2: Update `src/ui.html`** `.error-card` to render a "Missing local setup" card with plain-English reason, command pill, Copy button (clipboard + `"Copied"` feedback), and collapsible `<details>` raw compiler log.
- [ ] **Step 3: Verify** `cargo test --offline`, `cargo build --offline`, `node --check`, and a live error-JSON smoke test.
- [ ] **Step 4: Commit** in `caveman-commit` format (no `Co-Authored-By`).
