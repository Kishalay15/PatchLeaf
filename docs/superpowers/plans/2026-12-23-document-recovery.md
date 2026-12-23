# Document identity and recovery implementation plan

**Goal** Protect the active source from stale tabs and keep committed edits recoverable.
**Spec** Second audit, findings 1–3.
**Architecture** Use the existing serialized request handler and native file replacement.
No new dependencies or background compiler.

## Bind browser actions to their preview
- [x] In src/main.rs test opening two doc.typ files with identical content.
  Reject stale and absent IDs before edit, image selection, Undo or PDF export.
  Give each pending file selection its own ID for Open and Retry.
- [x] In src/ui.html send the ID from the preview that initiated the action.
  Update the PDF link on render. Test current and stale requests.

## Separate writes from rendering
- [x] Remove a dependency after Save. Undo must restore the source and report
  the preview error separately. Run cargo test --locked before changing the writer.
- [x] Reuse Typst preview pages computed under the override. Return Undo success,
  recovery paths and a preview warning if rendering fails. Show Retry in the UI.

## Keep displaced files
- [x] Hold an external file descriptor across Save and write through it afterwards.
  Verify the old file remains reachable and changed copies survive eviction.
- [x] Retain the last five displaced files per running editor. Compare bytes before
  removing expired copies. Keep and report changed or unreadable copies.
- [x] Run the locked suite, browser checks, target checks and git diff --check.

## Verification

The original Undo and delayed-writer cases failed before the patch. All 64
tests passed on Linux after the changes. Headless Helium verified Save,
PDF export, the committed Undo warning and Retry after restoring the include.
Windows x64 and macOS ARM64 passed cargo check --tests. Native execution
remains unverified. The five-version window is per running instance.
Files left at shutdown remain for manual recovery.
