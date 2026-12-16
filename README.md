<h1><img src="packaging/NibLogo.svg" alt="Nib" width="150"></h1>

A fast editor for small projects. Targets: first frame <50 ms, text-interactive <150 ms,
keystroke→pixel <10 ms p95, 100 MB file opens <1 s with lag-free scrolling.
See `SPIKE.md` for measurements and the renderer decision. macOS first.

## Phase 0 spike (current)

Two throwaway shells sharing the same test corpus & timing harness:

- `spikes/egui-spike` — eframe 0.29 + glow
- `spikes/wgpu-spike` — winit 0.30 + wgpu 25 + glyphon 0.9 (cosmic-text 0.14), plus a
  CPU-only `shaping-bench` binary

```sh
scripts/bench.sh            # release-build both, RUNS=10 launches each, summarize
RUNS=20 scripts/bench.sh    # more samples

# interactive (manual IME/shaping check — see SPIKE.md checklist)
cargo run --release --manifest-path spikes/wgpu-spike/Cargo.toml
cargo run --release --manifest-path spikes/egui-spike/Cargo.toml
```

Bench mode: set `NIB_BENCH_FRAMES=3` and the app prints one JSON line
`{renderer, first_frame_ms, interactive_ms, frame_times_ms}` and exits.
Stage timings are printed to stderr both modes.

## Phase 1: nib-core (done)

`nib-core/` — UI-free editor core: ropey buffer + incrementally maintained line
index (LF/CRLF/CR, byte-identical round-trip), grapheme-aware multi-cursor
selections, branching undo tree, plus a proptest suite that checks random edit
sequences against a naive model after every step.

```sh
cargo test -p nib-core                                        # unit + property tests
cargo run --release -p nib-core --example perf                # 100 MB buffer smoke bench
```

100 MB smoke (`results/core-perf.log`): load 63 ms, insert-at-EOF 0.001 ms/op,
replace+undo at middle 0.3 ms/op.

## Phase 2: editor window (done, IME gate pending manual check)

`nib-ui/` + `nib` binary: winit + wgpu + glyphon/cosmic-text, per-line shaping
cache driven by `nib-core` dirty-line signals, embedded Inter and JetBrains Mono,
mouse/keyboard/wheel input, native open/save dialogs. See `PHASE2.md` for
measurements and the manual IME/visual checklist.

```sh
cargo run --release -p nib -- path/to/file
scripts/bench-nib.sh results/sample.txt    # launch timings, 10 runs
```

Controls: File menu → New File / Open File / Open Folder · ⌘N new ·
⌘S save · ⌘O open · ⌘Z / ⇧⌘Z undo/redo · ⌘A select all ·
arrows/Home/End (⇧ extends, ⌘←/→ jump line start/end) · click-drag select ·
wheel scroll. Phase 3A editing: ⌘D select-next occurrence · ⌘K skip ·
⌘⇧D select all occurrences · ⌘↑/⌘↓ add cursor above/below · ⌥↑/⌥↓ move
lines · ⌥⇧↑/⌥⇧↓ duplicate lines · ⌘⇧K delete lines · ⌘J join lines ·
⌘U / ⌘⇧U case · ⌥⇧←/→ shrink/expand selection · ⌥-click toggle caret ·
⌘-drag or ⌥-drag column select. Phase 3B find: ⌘F find · ⌘⌥F replace · ⌘G / ⌘⇧G
next/prev · ⌘↩ replace one · ⌘⌥↩ replace all · ⌘⌥C/W/R/P case/whole-word/
regex/preserve-case · ⌘L go to line (`12` or `12:5`). Matching is per line
(no cross-line regex), and replace-all is capped at 100k stored matches.

```sh
NIB_FIND=quick NIB_BENCH_FRAMES=700 ./target/release/nib results/big.txt
# -> {"find_total":…,"find_done":…}; NIB_PERF=1 logs each 3 ms scan slice
```

## macOS app: copy or install

```sh
scripts/bundle-app.sh              # dist/Nib.app (ad-hoc signed, ready to copy)
scripts/bundle-app.sh --install    # ...and install into /Applications
scripts/bundle-app.sh --dmg        # ...and build dist/Nib-0.1.0.dmg
scripts/bundle-app.sh --universal  # arm64 + x86_64 (both rustup targets needed)
scripts/bundle-app.sh --no-build   # reuse target/release/nib
```

Drag `dist/Nib.app` to Applications (or `open dist/Nib-0.1.0.dmg` and drag), then
double-click. The bundle declares text/source document types, so these all work:

- Finder → **Open With → Nib**, double-click a .txt, or drag a file onto the icon
- drag a file from Finder onto the open editor window
- `open -a /Applications/Nib.app notes.txt` from a terminal

The app is ad-hoc signed (`codesign --sign -`), not notarized: locally built and
copied bundles launch fine; if you transfer the `.app`/`.dmg` through a download,
strip the quarantine flag first (`xattr -dr com.apple.quarantine Nib.app`).

The app icon source is [AppIcon.svg](packaging/AppIcon.svg). Run
`scripts/make-icon.sh` to regenerate `packaging/AppIcon.icns`. Bundling
generates it automatically if it is missing. The matching wordmark is
[NibLogo.svg](packaging/NibLogo.svg).

Finder open events are handled by a runtime subclass of winit's
`NSApplication` delegate — see the comment at the top of `nib-ui/src/macos_open.rs`.

## Browse a workspace

Choose **File → Open Folder…** or press **⌘Shift+O** (**Ctrl+Shift+O** on other platforms) to add a project to the current window. Use **+** in the Explorer header to open more projects alongside it. Right-click a project root and choose **Remove from Workspace** to hide it while keeping its files and open tabs.

Choose **Window → Open Folder in New Window…** to give a project its own window. **Window → New Window** opens a blank editor (**⌘Shift+N**, or **Ctrl+Shift+N**). Each window has its own project folders and tabs. On relaunch, Nib restores the last window’s project folders and active file. You can also run `nib path/to/folder` or drop a folder onto any editor window.

Click the project name or the sidebar icon to toggle the file tree. Click a folder to expand it and click a file to open it in a tab.

Drag the divider on the right edge of the sidebar to resize it. It can expand
with the window while leaving at least 320 pixels of space for the editor. Right-click
or Control-click on macOS to open the file tree menu. **Larger Tree Text** and
**Smaller Tree Text** change the size of file and folder names. Nib remembers
both the width and text size.

Right-click a file or subfolder to copy its full or workspace-relative path,
rename it, move it to another folder, or delete it. On macOS, deleted items go
to Trash. Open tabs follow moved and renamed files. If you delete a file
with unsaved changes, those changes stay open in an untitled tab.

Click **Search files and commands** or press **⌘P** (**Ctrl+P** on other platforms) to search
the current window’s projects by filename, relative path, or an abbreviation. Use **↑/↓** and
**Enter** to open a result. Quick open searches recent files when there is no
workspace. Workspace search skips `.git`, `node_modules`, `target`, and `.venv`.

Press **⌘Shift+F** (**Ctrl+Shift+F** elsewhere), or choose **File → Find in Project…**,
to search text across every project in the window. Type a keyword, use **↑/↓**
to browse matches, and press **Enter** to open the file and select the match.
Search is literal and case-insensitive, includes unsaved edits in open files, and
shows a file, line, column, and preview for each match. With no project open, it
searches named open tabs. It skips binary/non-UTF-8 files and files over 2 MiB,
and uses the same excluded folders as Quick Open. Searches are bounded to 20,000
filesystem entries, 128 MiB of text, and 1,000 matches; the status bar reports
when the scan or match limit is reached. Narrow the keyword to refine results.

Press **⌘Shift+P** (**Ctrl+Shift+P** on other platforms) or type `>` in Quick Open
to search menu commands. Type part of a command name, then press **Enter** to run it.

The header shows the project name and current Git branch when available.
**Open in Terminal** launches a separate terminal in the active project folder
or the file's parent directory. Use **View → Toggle Terminal Panel** to show or
hide the launcher. It starts closed and collapses automatically when the editor runs low on vertical space.

**View → Switch Color Theme** toggles between dark and light and remembers the choice.
Click the line and column
in the status bar to jump to a line. The Find bar provides clickable match navigation,
search options, and replace controls alongside the keyboard shortcuts.

## Read and navigate code

Nib highlights keywords, function calls, strings, constants, numbers and comments within each line.
It recognizes Rust, JavaScript and TypeScript (including JSX and TSX), Python,
C and C++, Go, Java, C#, Swift, Kotlin, Ruby, PHP, shell scripts, JSON, TOML,
YAML, Dockerfiles, dotenv files, HTML, XML, and CSS. Ruby highlighting includes
Gemfiles, Rakefiles, gemspecs, Rails ERB templates, and other common Ruby project files.

**⌘-click** a symbol on macOS (**Ctrl-click** elsewhere) to jump to its
definition. From the keyboard, use **F12** or choose **Go to Definition** in
the **File** menu with the caret on a symbol.

Nib uses installed language tools for Go, Ruby, and JavaScript/TypeScript:
**gopls**, **Ruby LSP**, and the **TypeScript server**. It can use the
TypeScript server bundled with VS Code when Node.js is available. This lets
Nib resolve imported aliases, distinguish same-named declarations, and use
unsaved edits from open tabs.

When a language tool is unavailable or returns no target, Nib searches
common declarations by name in the current file, open tabs, and workspace
(or neighboring files outside a workspace). It reports ambiguous matches
and skips source files over 2 MiB.

Choose **File → Search Functions…** or press **⌘T** (**Ctrl+T** elsewhere)
to search for named functions and methods across the workspace. Without a
workspace, Nib searches open source tabs. Results include the file and line
and reflect unsaved edits in open files. Use **↑/↓** and **Enter** or click
a result to jump to it. The search recognizes common declarations and skips
source files over 2 MiB.


Use **Option-click** (**Alt-click** elsewhere) to add or remove a caret.

## Work in tabs

Switch tabs with **Ctrl+Tab** and **Ctrl+Shift+Tab**. Close a tab with **⌘W**
(**Ctrl+W** on other platforms) or its **×** button. Each open tab keeps its
edits, undo history, and cursor position as you switch. Nib asks what to do
with unsaved changes when you close a modified tab or quit.

Choose **File → Reload from Disk…** to load the current on-disk version into
the active tab. Nib asks before discarding unsaved edits.

Use **⌘C**, **⌘X**, and **⌘V** to copy, cut, and paste (**Ctrl** on other
platforms). **Enter** carries the line's indentation forward. **Tab** indents
selected lines, and **Shift+Tab** removes one level of indentation.

## Adjust the editor view

On macOS, open a Markdown file and choose **View → Toggle Markdown Preview**
or press **⌘Shift+M**. The HTML preview opens beside the source in the same window and updates
as you edit, including unsaved changes. It follows the active Markdown tab and
renders tables, task lists, code blocks, and images. Preview supports Markdown
files up to 2 MiB. Drag the divider between source and preview to resize the
panes. Use the preview’s **×** button or the same shortcut to close it.

Use **View → Increase Editor Text Size**, **Decrease Editor Text Size**, or
**Reset Editor Text Size**. The shortcuts are **⌘=**, **⌘-**, and **⌘0**
(**Ctrl** on other platforms). Nib remembers the last text size you choose.

Use **⌘B** (**Ctrl+B**) to toggle the file sidebar. Click **Ln / Col** in the
status bar to jump to a line. Enter `line:column` to jump to a specific column.

## Resume a coding session

Open **File → Recent Files** or press **⌘E** (**Ctrl+E** on other platforms).
Use **↑/↓** and **Enter** to switch, or click a file. Nib remembers the eight
most recently used files, including the current file, and restores their caret
and scroll positions when reopened. Launching Nib without a path reopens the
last active file if it still exists.

If the app closes unexpectedly, Nib offers to reopen recovered untitled drafts
at launch. For a saved file with recovery data, reopen that file to recover its
unsaved changes.

## Next

The Phase 3 roadmap is tracked in `PHASE3.md`. The manual IME check is still pending.
# nib-code
