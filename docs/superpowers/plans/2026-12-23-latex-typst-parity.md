# LaTeX Typst-Parity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Bring Patchleaf's `.tex` backend (`src/latex.rs`) to practical editing parity with `.typ` (`src/spans.rs`) — tight word-level and multi-line bboxes, preamble/heading/macro/link/escaped-text editing, `\includegraphics` image replacement, and single-compile saves — with zero new dependencies.

**Architecture:** Stay on the existing pure-Rust + system TeX toolchain (`pdflatex`/`xelatex`, `pdftotext -bbox-layout`, `pdftocairo -svg`). Upgrade `src/latex.rs` from whole-line substring matching to: (1) a leaf-level `.tex` scanner covering preamble `\name`/`\address`, section/custom macro args, `\href`, formatting commands, wrapped `\item`/paragraph text chunks (allowing `\%`/`\&`/`\$`/`\#`/`\_` and inline commands), and `\includegraphics`; (2) word-level bbox matching with monotone source-order cursor and per-line rect merging; (3) SVG `<image>`/`<use>` transform parsing for exact 4-corner image bboxes; and (4) unescape-on-display so round-trip saves never double-escape. Reuse compiled pages in `AppState::edit_pair` to eliminate the double LaTeX compile on save.

**Tech Stack:** Rust 2024 (stdlib only, no `Cargo.toml` changes), `pdflatex`/`xelatex`, `pdftotext -bbox-layout`, `pdftocairo -svg`.

## Global Constraints
- Zero new crate dependencies (`Cargo.toml` untouched).
- Always run TeX with `-no-shell-escape`.
- Keep all edits atomic with `.bak` backup, bounds/UTF-8/`expected_old` checks, and dry-run compile before disk write.
- Keep `Kishalay Lahiri <kishalaylahiri@gmail.com>` as sole contributor (no `Co-Authored-By` trailers).
- Non-goals (explicitly skipped under ponytail `ultra`): Tectonic, `libsynctex`/`synctex_sys`, multi-file `\input`/`\include` editing, vector PDF image replacement.

## Review Focus
- Escaped LaTeX text round-trip (`SC\&A`, `92\%`, `\$100`, `a\_b`, `\#1`) must display unescaped (`SC&A`, `92%`) and save without double-escaping to `\textbackslash{}`.
- Multiple `\href`s on one line (e.g. `\address{Linkedin \\ Github \\ Portfolio \\ Leetcode}`) must each have their own tight, non-overlapping bbox and atomic label+URL editing.
- Multi-line wrapped `\item` bullets and paragraphs containing inline `\%`, `\textbf{...}`, or `\href{...}` must produce 1 merged rect per rendered line without losing editability.
- Duplicate short tokens (e.g. `2026`, `India`) must match in source/document order instead of collapsing onto the first rendered line.
- Images scaled via `\includegraphics[...]{path}` (including spaces in filename) must get exact transformed 4-corner bboxes and save without escaping spaces or `_`.

---

### Task 1: Word-level PDF bbox matching, multi-line rects, and LaTeX unescaping

**Files:**
- Modify: `src/latex.rs`

**Interfaces:**
- Produces: `BboxWord`, `BboxLine`, `BboxPage` (with `words: Vec<BboxWord>`), `unescape_latex_display(raw: &str) -> String`, `match_entries_to_regions(pages: &[BboxPage], entries: &[TexEntry]) -> Vec<Vec<EditRegion>>`, `merge_line_rect(rects: &mut Vec<Rect>, next: Rect)`.

- [ ] **Step 1: Write failing tests** for `latex_unescapes_display_and_roundtrips_without_double_escape`, `latex_word_level_bbox_does_not_span_full_line`, and `latex_groups_multiline_wrapped_paragraph_rects`.
- [ ] **Step 2: Run tests to verify failure** (`cargo test --offline latex::tests`).
- [ ] **Step 3: Implement** word parsing in `parse_bbox_pages`, `unescape_latex_display`, fuzzy word-sequence matching with monotone `(page, word_idx)` cursor (plus case-insensitive fallback for `\uppercase`/`\MakeUppercase` headings), `merge_line_rect`, and safe unescaped `text` / exact `raw` population.
- [ ] **Step 4: Run tests to verify pass** (`cargo test --offline latex::tests`).

### Task 2: Complete `.tex` source extraction (preamble, headings, macros, links, wrapped bullets)

**Files:**
- Modify: `src/latex.rs`

**Interfaces:**
- Produces: `extract_latex_entries(src: &str, file: &str) -> Vec<TexEntry>` covering preamble `\name`/`\address` (split on `\\`), `\begin{rSection}{...}`, `\section`/`\subsection`/`\subsubsection`, user-defined text macros (e.g. `\internship{a}{b}{c}`), `\href{url}{label}`, `\textbf`/`\textit`/`\emph`/`\underline`/`\textsc`/`{\bf ...}`/`{\it ...}`/`{\em ...}`, and wrapped `\item` / paragraph text runs containing escapes and inline commands.

- [ ] **Step 1: Write failing tests** for `latex_extracts_preamble_name_address_and_distinct_href_rects`, `latex_extracts_rsection_and_custom_macro_args`, and `latex_extracts_multiline_bullet_with_escaped_percent_and_inline_href`.
- [ ] **Step 2: Run tests to verify failure** (`cargo test --offline latex::tests`).
- [ ] **Step 3: Implement** brace-aware leaf scanner in `extract_latex_entries` keeping raw source offsets accurate, handling `%` comments properly, and skipping non-text commands.
- [ ] **Step 4: Run tests to verify pass** (`cargo test --offline latex::tests`).

### Task 3: LaTeX `\includegraphics` extraction and replacement via SVG transforms

**Files:**
- Modify: `src/latex.rs`

**Interfaces:**
- Produces: `parse_svg_images(svg: &str) -> Vec<Rect>` (parsing `<image id="..." width="..." height="...">` + `<use xlink:href="#..." transform="matrix(...)"/>` and direct `<image ... transform="matrix(...)"/>`), plus `\includegraphics[opts]{path}` extraction in `extract_latex_entries` matched in document order to SVG image rects with `is_image: true`, `kind: SpanKind::StringLiteral`.

- [ ] **Step 1: Write failing test** `latex_extracts_image_bbox_and_replaces_path` (compiles minimal `.tex` with `\includegraphics`, verifies `is_image`, exact transformed bbox near requested width, and edit round-trip preserving spaces/`_`).
- [ ] **Step 2: Run test to verify failure** (`cargo test --offline latex::tests`).
- [ ] **Step 3: Implement** `parse_svg_images`, matrix 4-corner transform, `\includegraphics` entry extraction, and document-order pairing in `compile_pages`.
- [ ] **Step 4: Run test to verify pass** (`cargo test --offline latex::tests`).

### Task 4: Reuse compiled LaTeX pages on edit + full verification

**Files:**
- Modify: `src/main.rs`
- Test: `src/latex.rs`

**Interfaces:**
- Reuses `Vec<PagePayload>` returned by `LatexWorld::compile_pages(Some(&patched))` inside `AppState::edit_pair` so saving a LaTeX edit compiles **once**, not twice.

- [ ] **Step 1: Update** `AppState::edit_pair` in `src/main.rs` to return cached `pages` for `DocBackend::Latex`.
- [ ] **Step 2: Add integration test** for `latex_duplicate_tokens_match_in_source_order` and `latex_edit_pair_updates_and_preserves_bak` (including real `xelatex` compile of a scratch copy if `My_main_Resume.zip` is skipped from unit tests — keep unit tests self-contained!).
- [ ] **Step 3: Verify** `cargo test --offline` and `cargo build --offline` exit 0 with 0 warnings, plus smoke-check a scratch copy of `My_main_Resume.zip`'s `resume_faangpath.tex` end-to-end.
- [ ] **Step 4: Commit** in `caveman-commit` format (no `Co-Authored-By`).
