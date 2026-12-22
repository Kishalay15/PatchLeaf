# typst-edit

Minimal local visual click-to-edit editor for `.typ` files (Typst 0.15.1).

## Run

```bash
cargo run -- path/to/file.typ --port 7878
```

Open `http://127.0.0.1:7878`, click any highlighted text to edit inline, and save (`Ctrl+Enter` or **Save & Recompile**).

## What It Does

- Renders each page as exact Typst SVG with clickable hit-boxes mapped via compiler `Span`s
- Groups wrapped multi-line spans into a single editable region
- Maps unique macro string arguments (e.g. `#internship("ORG", "Role", "Dates")`) back to their literal `"..."` byte range
- Escapes Typst special characters (`\ # $ * _ [ ] @ < > `` ` ``) automatically
- Dry-run compiles every edit in memory before writing disk atomically (with a `.bak` backup on first write)
- Includes **Undo** and **Download PDF**

## MVP Limits

- `.typ` only (no `.tex`)
- Computed text (loops, string concat, `upper(title)`) and strings with `\u{...}` escapes are locked read-only
- Macro string argument mapping works only for single-run unsplit literals (wrapped/hyphenated or fallback-font macro args stay locked)
- No drag-and-drop layout editing or adding/deleting bullets yet
