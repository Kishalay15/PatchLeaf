<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/banner-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="assets/readme/banner-light.svg" />
  <img alt="PatchLeaf. Click the page. Patch the source. A local editor for Typst and LaTeX resumes." src="assets/readme/banner-dark.svg" />
</picture>

PatchLeaf opens your resume as a page you can click. Change a line, swap a logo or fix a link, and it writes the edit back into your real `.typ` or `.tex` file. No cloud, no accounts, one small app.

**[Download for Linux](https://github.com/Kishalay15/PatchLeaf/releases/latest/download/patchleaf-linux-x86_64)** · **[Download for Windows](https://github.com/Kishalay15/PatchLeaf/releases/latest/download/patchleaf-windows-x86_64.exe)** · [All releases](https://github.com/Kishalay15/PatchLeaf/releases) · [Build it yourself](#build-it-yourself)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/app-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="assets/readme/app-light.png" />
  <img alt="PatchLeaf editing a resume, with a small text box open beside the clicked line." src="assets/readme/app-dark.png" />
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/features-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="assets/readme/features-light.svg" />
  <img alt="Edit text, links, images and lines. Open .typ, .tex and .cls files. Stay safe with a backup, undo, and files that stay local." src="assets/readme/features-dark.svg" />
</picture>

## Start

On Windows, run the downloaded file. On Linux, make it executable first:

```bash
chmod +x patchleaf-linux-x86_64
./patchleaf-linux-x86_64
```

Your browser opens. Pick a file, click anything on the page, and save.

Typst files work straight away. LaTeX files need `pdflatex` or `xelatex`, `pdftotext` and `pdftocairo` installed; PatchLeaf tells you what is missing.

| Option | What it does |
|---|---|
| `<file>` | Open a `.typ`, `.tex` or `.cls` file immediately |
| `--port <N>` | Use a specific localhost port (default: a random free port) |
| `--no-open` | Do not open the browser |

## What you can edit

- **Text.** Wrapped paragraphs open as one box, and special characters are escaped for you.
- **Links.** Change the text and the URL together.
- **Images.** Type a path or pick a file. Images from elsewhere are copied beside your document when you save.
- **Lines.** Change the width, thickness or colour of a rule, or remove it.
- **Bullets and entries.** Click a bullet, job, project or degree to add another like it below, or remove it. PatchLeaf asks first if the addition makes your document longer by a page.
- **Typst macros.** Headings such as `#r-section("PROJECTS")` and arguments such as `#strong(org)` stay editable.

Download the finished PDF at any time.

## Your file is safe

Every edit is compiled first. If it breaks the document, your file is not touched. The first edit leaves a `.bak` copy, saves are atomic, and Undo is one click away.

<details>
<summary>Undo limits, recovery files and working alongside another editor</summary>

- If another editor saves during compilation, reload before retrying. If a competing save lands during replacement, PatchLeaf reports the path of the recovered version. Keep it until you have merged your changes.
- Undo retains up to 32 MiB of history per active document. It drops the oldest edits first. A single edit over the limit still saves, clears history and shows a warning. The backup and recovery files remain separate.
- Tabs share one active document. Opening a file invalidates older previews. Reload a stale tab before editing, undoing, selecting an image or exporting.
- On Linux, macOS and Windows, the last five displaced versions stay beside the source per running editor. Look for `.patchleaf-save-*` on Linux and macOS or `.patchleaf-recovery-*/previous` on Windows. When a version expires, PatchLeaf removes it only if its contents still match. Changed versions are kept and reported. Files left at exit remain on disk. Review them before sharing your folder or removing them. A writer that waits beyond this window can still lose changes.
- Document operations run one at a time. The page stays available and overlapping requests receive HTTP 503. Retry after the current operation finishes.

</details>

<details>
<summary>Security</summary>

- Binds strictly to `127.0.0.1` — nothing leaves your machine.
- Renders SVGs inside `<img src="blob:...">` under a strict CSP header (no inline SVG script execution).
- Restricts edits to `.typ` / `.tex` files inside the opened document's directory and verifies syntax node kinds before splicing.
- Always runs LaTeX with `-no-shell-escape`.
- Checks `Host`, `Origin`, `Sec-Fetch-Site` and a custom `X-Patchleaf` header on requests.

</details>

## How it works

```text
  .typ  ──▶  embedded Typst 0.15.1  ──▶  SVG + Span → byte ranges
  .tex  ──▶  pdflatex / xelatex     ──▶  pdftocairo SVG + pdftotext boxes
                                                  │
                                         127.0.0.1 HTTP UI
                                                  │
                              Click → inline popover → validate & escape
                                     → dry-run compile → atomic save + .bak
```

## Build it yourself

```bash
cargo build --release
./target/release/patchleaf
```

Run the tests with `cargo test`. Tests for `.tex` files need the LaTeX tools above.

```text
src/
├── main.rs    # HTTP server, security guards, atomic save, undo, native file picker
├── world.rs   # Typst LocalWorld (system + embedded fonts, dry-run overrides)
├── spans.rs   # Span extraction, macro/detached arg tracing, image & link targets
├── latex.rs   # LaTeX temp build, SVG/bbox extraction, safe escaping
└── ui.html    # Single-file embedded preview UI (zero npm, zero bundler)
```

## Current limits

- **LaTeX (`.tex`)** requires local `pdflatex` / `xelatex`, `pdftotext`, and `pdftocairo`; matches preamble `\name`/`\address`, headings, macros, `\href`, wrapped bullets/paragraphs, and raster `\includegraphics` images via word-level boxes + SVG transforms (multi-file `\input`/`\include` and vector PDF images are not supported yet).
- **Typst (`.typ`)** locks computed expressions (loops, string concat, `\u{...}` escapes) and macro string arguments split across multiple runs/fallback fonts.
- No drag-and-drop layout editing or reordering.
- **Adding entries** works where neighbouring entries share a shape, such as a bold title or the same macro. Titles written as Typst headings and custom bullet macros such as `\resumeItem` are not recognised yet.

## Credits

[Pixelify Sans](assets/fonts/pixelify-sans-OFL.txt) and [JetBrains Mono](assets/fonts/jetbrains-mono-OFL.txt), both under the SIL Open Font License.
