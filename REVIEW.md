# Nib project review

The December 17, 2026 review covered local editing on macOS, including projects
and documents obtained from other people. At the time, 109 workspace tests
passed, one was ignored, and Clippy reported no warnings. The review did not
include hands-on testing or a line-by-line audit of the buffer, editor,
terminal, rendering, or syntax code.

## Findings and follow-up

| Finding | Status in the current code |
| --- | --- |
| Saving split hard links and dropped Finder metadata. | On Unix, Nib stages the write and updates the original inode when a file has multiple hard links. On macOS, ordinary saves copy extended attributes and ACLs before replacing the file. Metadata copying is best-effort. Regression tests cover hard links and extended attributes. [Save implementation and tests](nib-ui/src/safety.rs) |
| Markdown previews fetched remote images. | Preview policy allows local and embedded images and blocks remote image requests. A regression test checks the policy. [Markdown preview and tests](nib-ui/src/editor/markdown.rs) |
| A transitive dependency, `block 0.1.6`, emitted a future Rust compatibility warning. | The workspace lockfile no longer includes that version. [Workspace lockfile](Cargo.lock) |

## Behavior inspected in the original review

- Markdown preview drops raw HTML, blocks scripts, uses a nonpersistent WebKit
  data store, and opens HTTP and HTTPS links in the default browser.
  [Markdown preview](nib-ui/src/editor/markdown.rs)
- Language server requests to apply edits are declined. Messages over 16 MiB
  are rejected. The review did not verify what Go tooling `gopls` might run
  for an untrusted project. [Language server integration](nib-ui/src/definition/semantic.rs)
- File renames reject path separators, moves refuse to overwrite existing
  destinations, and deletion on macOS moves items to Trash. Saving through a
  symlink preserves the symlink. Binary and invalid UTF-8 files open read-only.
  [Workspace operations](nib-ui/src/workspace.rs), [saving](nib-ui/src/safety.rs),
  [document loading](nib-ui/src/editor.rs)
- GitHub CI uses read-only permissions outside the release publishing job and
  preserves published releases. App bundles use ad-hoc signing and ship
  without notarization. [CI workflow](.github/workflows/ci.yml),
  [release guide](docs/releases.md)

## Remaining limitations

- Updating hard-linked files in place preserves the links but can leave a
  partial write if copying the staged content back fails. [Save implementation](nib-ui/src/safety.rs)
- Markdown rendering depends on the system `libcmark-gfm` library. If it
  cannot load, the preview shows an error. [Markdown preview](nib-ui/src/editor/markdown.rs)
- Standard GitHub release builds open the releases page when checking for
  updates. In-app installation requires a build with Sparkle configured.
  [Update guide](docs/releases.md#in-app-updates-on-macos)
