# Add and Remove Resume Items Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Add or remove a bullet or a whole entry (job, project, degree) from the page.

**Architecture:** New `src/items.rs` finds the item around a clicked source offset and turns a request into source edits. Typst uses its syntax tree, LaTeX a small comment-aware scanner; both yield the same units, so choosing, copying, gaps and removal are shared. The server re-finds the item on every request and never trusts client ranges. Saving reuses the existing dry-run, atomic save and undo path.

**Tech Stack:** Rust, `typst::syntax`, plain HTML/JS. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-23-add-remove-items-design.md`

## Global Constraints

- Recognise shapes, never section names. No recognised shape means no button.
- Copies omit commented-out source. Removal never deletes comments between items.
- User text is always escaped with the existing escape functions.
- The last item in a list or run cannot be removed.
- Existing edits, undo and guards behave as before.

## Review Focus

- Typst array left with one element must keep a trailing comma (Task 1 test).
- Last Typst block has different `below` spacing; it must move to the new last block (Task 1 test).
- A page break between two entries must not be copied or removed (Task 1 test).
- A section call such as `#r-section("X")[...]` must not be offered as an entry (Task 1 test).
- Source changed since the click: refuse, touch nothing (Task 2 test).

### Task 1: Find, add and remove items

**Files:** Create `src/items.rs` (with tests). Modify `src/main.rs` (`mod items`), `src/spans.rs` and `src/latex.rs` (escape functions become `pub(crate)`).

**Produces:**
- `items::find(src: &str, tex: bool, at: usize) -> Vec<Item>`; `Item { kind: Kind, fields: Vec<Field>, raw: String, preview: String, removable: bool, .. }`, `Kind::{Bullet, Entry}`, `Field { label: String, url: bool, .. }`
- `items::apply(src: &str, tex: bool, req: &ItemRequest) -> Result<String, String>`
- `ItemRequest { file, at, kind, op: Op::{Add, Remove}, expected: String, fields: Vec<String>, max_pages: Option<usize> }`

- [ ] Write failing tests: bullets (Typst list, Typst helper array, LaTeX), projects, education and jobs in both formats, and the Review Focus cases
- [ ] Implement until they pass
- [ ] Run every item of the four real resumes (scratch copies) through add and remove, and compile each result

### Task 2: Server

**Files:** Modify `src/main.rs`.

- `POST /api/items` with `{file, at}` returns `{items}`. `POST /api/item` with `ItemRequest` returns the usual state, or 409 with `{error, pages}` when the result has more than `max_pages` pages. Both need `X-Document`.
- Move the shared read, dry-run, save and undo steps of `edit_pair` into one helper used by both.

- [ ] Failing test: adding past `max_pages` leaves the file alone, saving without the limit works, undo restores it, stale `expected` is refused
- [ ] Implement, run the full suite

### Task 3: Popup

**Files:** Modify `src/ui.html`, `README.md`.

- Buttons under the text box for each available action. Add shows one box per field. Remove shows the text that will go. A longer document asks first: "Save Anyway" or "Cancel".

- [ ] Implement, then drive it in Firefox: add a bullet, add a project, page warning, remove, undo
- [ ] Commit, push, release v0.2.3
