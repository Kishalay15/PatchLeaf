# Patchleaf file safety implementation plan

**Goal** Preserve source files, backups and images across edits and Undo.
**Spec** Audit findings 1, 2, 3, 4 and 6.
**Architecture** Keep shared disk writes in src/main.rs. Use Rust file locks and
the already locked tempfile crate. Keep native paths on the server.

## Source files and recovery
- [x] In src/main.rs test an external write before Undo, a directory blocking
  .bak, a private Unix file and an occupied .patchleaf.tmp. Run
  `cargo test safety_` and confirm the existing behavior fails.
- [x] Declare tempfile in Cargo.toml and refresh Cargo.lock offline.
  Replace the backup cache with an exclusive first backup. Stage writes
  beside the source and preserve permissions. Compare the locked file to the
  expected bytes before publishing. Record before and after text for Undo.
- [x] Test a stale save directly at the write boundary and verify that
  `assert!(app.undo().is_err())` leaves history intact after a conflict.

## Image import
- [x] Test picking an external logo.svg while logo.svg already exists.
  Assert that picking writes nothing and saving retains both images.
- [x] In src/main.rs remember the native selection and issue a selection ID.
  In src/ui.html send the ID only for the unchanged image selection on Save.
  Create the destination exclusively with `tempfile::Builder`. Retry occupied
  names with a random suffix and disable cleanup only after the source save.
- [x] Run `cargo test --locked` and `git diff --check`. Verify the embedded
  browser script parses. Leave unrelated compiler and release work untouched.
