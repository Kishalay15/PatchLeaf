<p align="center">
  <img src="assets/patchleaf-logo.svg" alt="Patchleaf logo" width="96" height="96" />
</p>

<h1 align="center">Patchleaf</h1>

<p align="center"><strong>Click the page. Patch the source. Keep the perfection.</strong></p>

Patchleaf is a tiny, local-first visual editor for **Typst (`.typ`)** and **LaTeX (`.tex`)** documents — built for friends, students, and teammates who don't want to touch markup just to fix a typo, swap a logo, or update a link.

No cloud. No accounts. No Electron bloat. Just one Rust binary that opens in your browser and safely patches your real source file.

---

## Features

- **Click-to-edit preview** — render exact SVG pages and click any text directly on the sheet
- **Dual engine** — native **Typst 0.15.1** compiler embedded directly + local **LaTeX** (`pdflatex` / `xelatex`)
- **Zero-CLI launch** — double-click (or launch from your app menu) and pick a `.typ` or `.tex` file with your OS file picker
- **Macro-smart Typst editing** —
  - Groups multi-line wrapped paragraphs into a single edit box
  - Unlocks `upper(title)` / `lower(title)` headings (e.g. `#r-section("PROJECTS")`)
  - Resolves detached macro string args (e.g. `#strong(org)` / `#emph(dates)`)
- **Inline link editing** — update link text **and** URL atomically (`#link(...)` and `\href{...}{...}`)
- **Image replacement (`.typ` & `.tex`)** — click any image to type a path or pick a new image (external files are copied beside your document on Save, with a unique suffix if the name is taken)
- **Safe by design** —
  - Automatic escaping of Typst & LaTeX special characters
  - Dry-run compilation in memory *before* writing disk (`-no-shell-escape` for LaTeX)
  - Atomic saves + automatic `.bak` backup on first edit + instant **Undo**
  - If another editor saves during compilation, reload before retrying. If a competing save lands during replacement, Patchleaf reports the path of the recovered version. Keep it until you have merged your changes.
  - Undo retains up to 32 MiB of history per active document. It drops the oldest edits first. A single edit over the limit still saves, clears history and shows a warning. The backup and recovery files remain separate.
  - Tabs share one active document. Opening a file invalidates older previews. Reload a stale tab before editing, undoing, selecting an image or exporting.
  - On Linux, macOS and Windows, the last five displaced versions stay beside the source per running editor. Look for `.patchleaf-save-*` on Linux and macOS or `.patchleaf-recovery-*/previous` on Windows. When a version expires, Patchleaf removes it only if its contents still match. Changed versions are kept and reported. Files left at exit remain on disk. Review them before sharing your folder or removing them. A writer that waits beyond this window can still lose changes.
  - Document operations run one at a time. The page stays available and overlapping requests receive HTTP 503. Retry after the current operation finishes.
  - Strict localhost `Host`, `Origin`, `Sec-Fetch-Site`, custom header (`X-Patchleaf`), CSP, and path-traversal guards
- **One-click PDF export** — download the freshly compiled PDF anytime

---

## Quick Start

### 1. Build

```bash
cargo build --release
```

### 2. Run (No CLI Arguments Needed)

```bash
./target/release/patchleaf
```

Your browser opens automatically. Click **Open `.typ` / `.tex` File…** and start editing.

### 3. Optional CLI Flags

```bash
./target/release/patchleaf path/to/resume.typ --port 7878 --no-open
./target/release/patchleaf path/to/cv.tex --port 7878 --no-open
```

| Flag | Purpose |
|---|---|
| `<file>` | Open a `.typ` or `.tex` file immediately |
| `--port <N>` | Bind a specific localhost port (default: random free port) |
| `--no-open` | Do not auto-open the default browser |

---

## How It Works

```text
  .typ  ──▶  embedded Typst 0.15.1  ──▶  SVG + Span → byte ranges
  .tex  ──▶  pdflatex / xelatex     ──▶  pdftocairo SVG + pdftotext boxes
                                                  │
                                         127.0.0.1 HTTP UI
                                                  │
                              Click → inline popover → validate & escape
                                     → dry-run compile → atomic save + .bak
```

---

## Project Layout

```text
src/
├── main.rs    # HTTP server, security guards, atomic save, undo, native file picker
├── world.rs   # Typst LocalWorld (system + embedded fonts, dry-run overrides)
├── spans.rs   # Span extraction, macro/detached arg tracing, image & link targets
├── latex.rs   # LaTeX temp build, SVG/bbox extraction, safe escaping
└── ui.html    # Single-file embedded preview UI (zero npm, zero bundler)
```

---

## Development

```bash
cargo test --offline
cargo build --offline
```

---

## Current Limits (MVP)

- **LaTeX (`.tex`)** requires local `pdflatex` / `xelatex`, `pdftotext`, and `pdftocairo`; matches preamble `\name`/`\address`, headings, macros, `\href`, wrapped bullets/paragraphs, and raster `\includegraphics` images via word-level boxes + SVG transforms (multi-file `\input`/`\include` and vector PDF images are not supported yet).
- **Typst (`.typ`)** locks computed expressions (loops, string concat, `\u{...}` escapes) and macro string arguments split across multiple runs/fallback fonts.
- No drag-and-drop layout editing or adding/deleting bullet items yet.

---

## Security Notes

- Binds strictly to `127.0.0.1` — nothing leaves your machine.
- Renders SVGs inside `<img src="blob:...">` under a strict CSP header (no inline SVG script execution).
- Restricts edits to `.typ` / `.tex` files inside the opened document's directory and verifies syntax node kinds before splicing.
- Always runs LaTeX with `-no-shell-escape`.
