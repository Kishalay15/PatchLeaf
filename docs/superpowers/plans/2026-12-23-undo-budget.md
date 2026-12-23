# Undo memory and recovery notifications implementation plan

**Goal** Bound Undo storage and keep recovery messages consistent across Save and Undo.
**Spec** Second audit findings 7 and 8.
**Architecture** In src/main.rs track retained capacities for paths and both snapshots,
plus each entry's inline size. Preserve the independent five-file recovery window.
Reuse finishWrite in src/ui.html.

- [x] Reproduce unbounded growth using reserved string capacity. Check oldest-first
  eviction, successful and rejected Undo, and an entry exceeding 32 MiB.
- [x] Use a double-ended queue and update the byte count only on committed writes.
  Clear history on an oversized edit so Undo never jumps across an untracked save.
  Document that case in README.md and warn in the existing shared UI handler.
- [x] Run the locked Rust suite, exercise both recovery titles and the oversized
  save warning using the embedded script, and check the diff. Keep changes local.

The original code retained both entries in the budget regression test.
All 68 Linux tests passed after the change. Node verified both action titles,
the combined recovery and budget warnings, and the last successful Undo.
Git diff checks passed. The budget excludes spare queue capacity, temporary
compilation buffers and the separate five-version recovery window.
