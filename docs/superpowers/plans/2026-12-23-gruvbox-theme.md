# Release Fix and Gruvbox Theme Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Unblock the v0.2.2 release for Linux and Windows, then give the app the Stitch "Gruvbox Terminal Studio" look and logo.

**Architecture:** The UI already runs on CSS variables, so the theme is a token swap plus fonts and radii in `src/ui.html`. Markup, IDs and editing logic stay. The logo and two fonts are embedded in the binary and served from `'self'`, so the CSP does not change and the app stays offline.

**Tech Stack:** Rust, tiny_http, plain HTML/CSS. No new dependencies.

**Spec:** `patchleaf_design_system.md` and screens 1–5 (light and dark) in `stitch_typst_document_visual_editor.zip`.

## Global Constraints

- Light: canvas `#ebdbb2`, surface `#fbf1c7`, ink `#3c3836`, primary `#6c782e`.
- Dark: canvas `#1d2021`, surface `#282828`, ink `#ebdbb2`, primary `#a9b665`.
- Paper is off-white cream `#fdf8e1` in light mode and `#FFFFFF` in dark mode (user decision, matching the mockups). Preview only; the exported PDF is unchanged.
- Pixelify Sans for headings, buttons, badges and labels; JetBrains Mono for everything else.
- Radii 2px (controls) and 4px (cards); file pill and success toast stay fully rounded.
- No network requests from the UI.
- `.cls` support, rule editing, loading and missing-dependency states are absent from the mockups but must keep working.

## Review Focus

- Image beside a document opened through a symlink: reuse it, do not copy (Task 1 test).
- Image in a subfolder on Windows: path uses `/` (Task 1 test asserts the joined path; only Windows CI proves the separator).
- UI while the document worker is busy: logo still loads (Task 2 test).
- Highlights on white paper in dark mode: use the dark sage ring, not the pale dark-mode primary (Task 2 screenshot).

---

### Task 1: Release fix

**Files:** Modify `src/main.rs` (`pick_image`, tests), `.github/workflows/release.yml`

- [ ] Add `#[cfg(unix)]` test `image_beside_symlinked_document_is_not_imported`: pick `<symlink>/images/logo.svg` and expect `("images/logo.svg", None)`.
- [ ] Run it. Expected: FAIL with `Some(1)`.
- [ ] In `pick_image`, canonicalize `src` for the comparison only and join the relative components with `/`. An external image keeps its original path and name.
- [ ] Remove macOS from the `native` and `build` jobs and from the publish asset list.
- [ ] Run the suite with a normal and a symlinked `TMPDIR`. Expected: PASS.
- [ ] Commit.

### Task 2: Theme and logo

**Files:** Modify `src/ui.html`, `src/main.rs` (`dispatch`), `assets/patchleaf-logo.svg`. Create `assets/fonts/{pixelify-sans,jetbrains-mono}.woff2` and their OFL licences.

**Interfaces:** `fn asset(path: &str) -> Option<(&'static str, &'static [u8])>` returns content type and bytes for `/logo.svg`, `/pixelify-sans.woff2` and `/jetbrains-mono.woff2`.

- [ ] Add test `ui_assets_are_embedded`: each path resolves through `asset` and is referenced by `ui.html`; `ui.html` contains no `https://fonts.`. Add `("/logo.svg", "200")` to the busy-document test.
- [ ] Run. Expected: FAIL.
- [ ] Add `asset`, serve it from `dispatch`, and replace the three inline logo copies.
- [ ] Swap tokens, fonts and radii in `ui.html`.
- [ ] Run `cargo test --offline --locked`. Expected: PASS.
- [ ] Compare welcome, workspace, popover and error screens in Firefox, light and dark, with the mockups.
- [ ] Commit.
