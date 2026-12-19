# Nib project review

Date: 2026-12-17. Scope: the whole repository. `cargo test --workspace` passes (109 tests, 1 ignored) and `cargo clippy --workspace --all-targets` reports no warnings.

## What this repo does

Nib is a fast, GPU-drawn text editor for macOS, written in Rust. It has multi-cursor editing, project search, go-to-definition through language servers, a built-in terminal, a Markdown preview, and session restore with snapshots of unsaved work.

Assumed load: one person running it on their own Mac, sometimes opening folders or files that other people wrote (cloned repos, downloaded README files).

## Is it valuable?

- **Engineering: yes, well above average.** The core text engine is tested against a model with random inputs (property tests). Files are saved safely: the editor writes a temp file, flushes it to disk, then swaps it in. Every `unsafe` block has a comment explaining why it is safe. The speed targets are backed by measurements: a 100 MB file loads in 63 ms, and launch to first frame is about 100 ms (see `SPIKE.md`).
- **As a product: limited for now.** The market is crowded (Zed, Sublime Text, CotEditor, VS Code), it is macOS-only, and the git history covers 2 days and 15 commits. Releases are ad-hoc signed and not notarized, so macOS warns users when they first open it, and only people comfortable bypassing that warning will try it. Its real value today is as a small, fast personal editor and as a clean Rust codebase to learn from.

## Is it secure?

Yes, for its purpose. These areas were checked and hold up:

- **Markdown preview** (`nib-ui/src/editor/markdown.rs`) drops raw HTML and `javascript:` links when it renders. The page also blocks all scripts through a content security policy (CSP), stores no browser data between runs, and sends clicked links to the default browser only if they are `http` or `https`.
- **Language servers** (`nib-ui/src/definition/semantic.rs`) start only from your PATH, nvm and Homebrew, never from inside the opened project. Requests from the server to edit files are refused (`applyEdit → applied: false`), and messages over 16 MiB are rejected.
- **File operations** (`nib-ui/src/workspace.rs`): rename rejects `../` and path separators. Move refuses to overwrite an existing file. Delete sends items to the Trash. Saving through a symlink keeps the link in place.
- **Binary or non-UTF-8 files** open read-only, so saving them cannot corrupt them.
- **Updates** (`nib-ui/src/macos_update.rs`, `scripts/package-update.sh`): Sparkle is loaded only from inside the app bundle, and the packaging script checks that the signing key matches.
- **CI** (`.github/workflows/ci.yml`) runs with read-only permissions by default, does not keep git credentials after checkout, and won't overwrite a release that is already published.

## Findings

### Should fix

1. **Saving drops hard links and Finder metadata** (`nib-ui/src/safety.rs:L83-L123`)
   - **What this is:** Every save writes a new temp file and renames it over the old one.
   - **Problem:** Only the permission bits are copied to the new file. If the file had a hard link (a second name for the same file), the two names silently split. Finder tags, ACLs (extra access rules) and other extended attributes are also lost on every save.
   - **Fix:** On macOS, before the rename, call `copyfile(old, tmp, NULL, COPYFILE_XATTR | COPYFILE_ACL)`. If the file has more than one link (`nlink > 1`), write it in place instead of swapping files.
   - **If we skip it:** Tags disappear without a sound, and setups that rely on hard links stop seeing edits.

### Nice to have

2. **The Markdown preview loads remote images** (`nib-ui/src/editor/markdown.rs:L222`)
   - **What this is:** The CSP rule `img-src … https:` allows images from any web server.
   - **Problem:** Previewing an untrusted README with `![](https://tracker/x.png)` tells that server your IP address and that you opened the file. VS Code behaves the same way by default, so this is a policy choice rather than a hole.
   - **Fix:** Remove `https:` from `img-src`, or add a setting that allows remote images.
   - **If we skip it:** Opening a file can be tracked, but no data is read or run.

3. **One dependency will stop compiling on a future Rust** (`Cargo.lock`, `block v0.1.6`)
   - **What this is:** It comes in through `wgpu → wgpu-hal → metal`, and the compiler already warns that a future Rust version will reject its code.
   - **Fix:** Upgrade `wgpu` once a release drops `metal 0.31`. Nothing to do in this repo before then.
   - **If we skip it:** A future Rust toolchain will fail to build the project.

### Other risks to know about

- The Markdown preview loads `/usr/lib/libcmark-gfm.dylib`, which is not a public Apple library. If a macOS update removes it, the preview shows "Could not render" instead of crashing.
- Builds downloaded from GitHub Releases have no auto-update. Sparkle only works if you build with its environment variables set.

## Verdict

Healthy and safe for its purpose. If you change anything, start with #1.

## Not checked

- I did not do a line-by-line read of `nib-ui/src/editor.rs` (3.9k lines), `nib-core/src/buffer.rs` (2.4k), `nib-ui/src/editor/terminal_panel.rs`, rendering or `nib-ui/src/syntax.rs`.
- Tests and Clippy passed, but I did not launch the app or test it by hand.
- I did not check whether `gopls` runs Go tooling against code in an untrusted repo when you use go-to-definition in a Go project.
