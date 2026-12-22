# typst-edit

Minimal local visual click-to-edit editor for `.typ` (Typst 0.15.1) and `.tex` (LaTeX via local `pdflatex` / `xelatex`) files.

## Run

**No-code (double-click / launcher):**

```bash
./target/debug/typst-edit
```

Opens your browser automatically — click **Open .typ / .tex File…** to pick a file using the native OS file picker.

**With a file path:**

```bash
cargo run -- path/to/file.typ --port 7878 --no-open
cargo run -- path/to/file.tex --port 7878 --no-open
```

## What It Does

- Renders each page as exact SVG with clickable hit-boxes (Typst `Span`s for `.typ`; `pdftotext -bbox-layout` + `pdftocairo -svg` for `.tex`)
- Edits inline link labels **and** URLs atomically in the same popover (`#link(...)` and `\href{...}{...}`)
- Groups wrapped multi-line spans into a single editable region (`.typ`)
- Maps unique macro string arguments (e.g. `upper(title)` in `#r-section("PROJECTS")`) back to their literal `"..."` byte range
- Escapes Typst and LaTeX special characters automatically
- Dry-run compiles every edit (with `-no-shell-escape` for LaTeX) before writing disk atomically + `.bak` backup
- Includes **Undo** and **Download PDF**

## MVP Limits

- LaTeX support requires local `pdflatex`/`xelatex`, `pdftotext`, and `pdftocairo` installed; best for literal text, `\textbf`/`\textit`/`\emph`, `\item`, and `\href`
- Computed Typst text (loops, string concat) and strings with `\u{...}` escapes are locked read-only
- Macro string argument mapping works only for single-run unsplit literals
- No drag-and-drop layout editing or adding/deleting bullets yet
