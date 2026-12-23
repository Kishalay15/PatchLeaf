# Release and PDF integrity implementation plan

**Goal** Address findings 4–6 from the second audit.
**Architecture** Keep the existing build matrix. Publish once after all assets
are present. Use native TeX path separators and validate only the final export.

- [x] In src/latex.rs test missing labels and citations independently. Require
  preview to succeed and export to fail. Keep the forward-reference test.
- [x] Compile a real project with spaces and a nested package. Run this case
  on Windows in .github/workflows/release.yml with a basic TeX Live install.
- [x] Normalize Windows drive and UNC paths for TeX. Preserve recursive lookup,
  inherited TEXINPUTS and the trailing default search entry.
- [x] Check final LaTeX diagnostics before returning PDF bytes. Keep the
  preview open and show export failures in src/ui.html.
- [x] Upload each platform binary as an artifact. Require all three nonempty
  binaries before creating a draft and publishing it in one dependent job.
- [x] Run cargo test --locked, cross-check both targets, inspect the workflow
  graph and exercise the publication script locally with a fake gh command.
  Never push, tag or contact the release API during these checks.

## Verification

The original export accepted a missing label. All 66 Linux tests now pass.
Headless Helium showed the export error and kept the preview open. Windows
x64 and macOS ARM64 passed Rust type checks. The fake CLI blocked missing
and empty assets, stopped on upload failure and published only a complete
simulated set. Native Windows TeX execution and hosted Actions remain unverified.
