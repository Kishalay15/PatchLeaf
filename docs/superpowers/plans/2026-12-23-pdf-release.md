# PDF and release implementation plan

**Goal** Resolve LaTeX references and contents before shipping PDFs. Require passing tests before release.
**Spec** Patchleaf audit findings 9 and 10.
**Architecture** Keep preview and export on the same bounded build in src/latex.rs.
Use the existing Rust tests and the tag workflow in .github/workflows/release.yml.

## PDF correctness
- [x] Use real pdftotext output to check a forward reference and a standalone
  table of contents. Check a document that keeps requesting another pass.
  Run cargo test --locked to reproduce the failures.
- [x] Reuse the temporary build directory and compiler arguments for up to
  three passes. Rerun on a LaTeX request or changed contents. Validate
  each fresh PDF and fail if LaTeX never settles.
- [x] Verify the final PDF text and run the full suite.

## Release
- [x] Run cargo test --locked on Ubuntu with TeX Live, Poppler, fonts and
  Linux build dependencies installed. Require the test job for every build.
- [x] Parse the workflow and verify the test command, build dependency,
  three targets and publication order. Run git diff --check.

## Verification

The original build failed all three new tests. The fixed build passed all
57 tests on Linux. A local YAML check verified the test dependency for
all three release targets and the locked build command. Git diff checks
passed. Hosted release jobs were not run.
