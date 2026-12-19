<h1><img src="packaging/NibLogo.svg" alt="Nib" width="150"></h1>

A fast text editor for small projects, built in Rust. macOS first.

Nib combines multi-cursor editing, project search, code navigation, and a live
Markdown preview with a GPU renderer that shapes only visible lines. It supports
multiple project folders, tabs, and windows, with session restore and recovery
snapshots for unsaved work.

## Build and run

Install a Rust toolchain with Cargo. On macOS, building also requires the Xcode
Command Line Tools (`xcode-select --install`). Run these commands from the
repository root:

```sh
# Open the sample file
cargo run --release -p nib -- results/sample.txt

# Open a project folder
cargo run --release -p nib -- path/to/project

# Resume the last session
cargo run --release -p nib

# Build the standalone binary
cargo build --release -p nib
./target/release/nib --help
```

The CLI accepts one optional file or folder path: `nib [FILE|FOLDER]`.

## macOS app

```sh
scripts/bundle-app.sh              # dist/Nib.app (ad-hoc signed, ready to copy)
scripts/bundle-app.sh --install    # install into /Applications (or ~/Applications)
scripts/bundle-app.sh --dmg        # ...and build dist/Nib-0.1.0.dmg
scripts/bundle-app.sh --universal  # arm64 + x86_64 (both rustup targets needed)
scripts/bundle-app.sh --no-build   # reuse target/release/nib
```

Drag `dist/Nib.app` to Applications, or open the generated DMG and drag the app
from there. The bundle declares text/source document types and supports:

- Finder → **Open With → Nib**, or drag a file onto the app icon
- drag a file from Finder onto the open editor window
- `open -a /Applications/Nib.app notes.txt` from a terminal

The bundle is ad-hoc signed (`codesign --sign -`) and is not notarized.
Packaging requires macOS. A universal build requires both the
`aarch64-apple-darwin` and `x86_64-apple-darwin` Rust targets.

The app icon source is [AppIcon.svg](packaging/AppIcon.svg). Run
`scripts/make-icon.sh` to regenerate `packaging/AppIcon.icns`. Bundling
generates it automatically if it is missing. The matching wordmark is
[NibLogo.svg](packaging/NibLogo.svg).

## GitHub Actions releases

The [CI workflow](.github/workflows/ci.yml) checks formatting, runs Clippy and
tests, and builds macOS packages on Apple Silicon and Intel runners. CI runs
on pushes to `main` and on release tags. Successful runs upload
architecture-specific DMG and ZIP files as workflow artifacts.

To publish a [GitHub Release](https://github.com/dereknguyen269/nib-code/releases),
set the version in `nib/Cargo.toml`, commit and push the changes, then push a
matching `v` tag. For the current `0.1.0` version:

```sh
git tag v0.1.0
git push origin v0.1.0
```

After both builds and their checks succeed, the workflow uploads four packages
(`Nib-0.1.0-macos-arm64.dmg`, `.zip`, and the corresponding `x86_64` files) and
`SHA256SUMS`, then publishes the release with generated release notes. Tags must
match the app version exactly; versions such as `0.2.0-beta.1` publish as
prereleases. The workflow uses GitHub's automatic token; no release token secret
is needed. The macOS packages remain ad-hoc signed and are not notarized.

To retry a failed release, rerun the workflow for that tag (or use **Actions →
CI → Run workflow** with the tag selected). Existing drafts can resume; published
releases are preserved, so use a new version tag for a new build.

On macOS, choose **Nib → Settings…** or press **⌘,** to change the
color theme and editor text size across open windows.

## In-app updates on macOS

On macOS, choose **Nib → Check for Updates…** in the system menu bar.
Standard builds offer to open GitHub Releases in your browser. To install
updates directly from the menu, first install an updater-enabled build in
Applications. Sparkle verifies the signed update feed and download, then
handles installation and relaunch.

To package updates, extract an official [Sparkle distribution](https://github.com/sparkle-project/Sparkle/releases)
(version 2.9 or later) on a Mac with both Rust targets installed. Generate a
dedicated signing key in your login Keychain and set the deployment values:

```sh
export NIB_SPARKLE_DIR=/absolute/path/to/extracted/Sparkle
export NIB_UPDATE_KEY_ACCOUNT=nib-updates
"$NIB_SPARKLE_DIR/bin/generate_keys" --account "$NIB_UPDATE_KEY_ACCOUNT"
export NIB_UPDATE_PUBLIC_KEY="$("$NIB_SPARKLE_DIR/bin/generate_keys" --account "$NIB_UPDATE_KEY_ACCOUNT" -p)"
export NIB_UPDATE_FEED_URL=https://downloads.example.com/nib/appcast.xml
scripts/package-update.sh
```

The script produces a universal ZIP and its signed `appcast.xml` under
`dist/updates/<version>/`. Publish the ZIP beside the feed at the configured
HTTPS location, then publish `appcast.xml`. The host needs to serve both files
to every installed app. A private GitHub release alone cannot serve that role.
Keep the same feed URL and signing key for future updates. Bump the version in
`nib/Cargo.toml` for each update and update `Cargo.lock` to match. Preserve a
secure backup of the private key. Only the public key goes into the app.

Before publishing an update, test it on a Mac by installing an older
updater-enabled build, pointing both builds at the same staging feed, and
checking for updates with a document open. The regular GitHub Actions packages
use the default bundling configuration. Build and publish signed update feeds
separately with the script above.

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
workspace. Workspace search skips `.git`, `node_modules`, `target`, `.venv`, and
common generated/cache folders such as `tmp`, `log`, `vendor`, `dist`, and `build`.

Press **⌘Shift+F** (**Ctrl+Shift+F** elsewhere), or choose **File → Find in Project…**,
to search text across every project in the window. Type a keyword, use **↑/↓**
to browse matches, and press **Enter** to open the file and select the match.
Search defaults to literal, case-insensitive matching, includes unsaved edits in open files, and
shows a file, line, column, and preview for each match. With no project open, it
searches named open tabs. It skips binary/non-UTF-8 files and files over 2 MiB,
and uses the same excluded folders as Quick Open. Searches are bounded to 20,000
filesystem entries, 128 MiB of text, and 1,000 matches; the status bar reports
when the scan or match limit is reached. Narrow the keyword to refine results.

Press **⌘Shift+P** (**Ctrl+Shift+P** on other platforms) or type `>` in Quick Open
to search menu commands. Type part of a command name, then press **Enter** to run it.

Choose **View → Color Theme: Light** or **View → Color Theme: Dark** to change
the appearance of all open Nib windows. The View menu marks the active theme,
and Nib saves the selection for future launches. Both choices are also
available in the command palette.

The header shows the project name and current Git branch when available.
Press **Ctrl+`** or choose **View → Toggle Terminal Panel** to open the built-in
terminal. It runs your login shell in the active project folder (or the current
file's parent directory), with ANSI colors, tab completion, command history,
Ctrl+C, and 5,000 lines of scrollback. Click the terminal to focus it; click the
editor to return to editing. Drag across terminal text to select it and use
**Copy** or **⌘C** (**Ctrl+Shift+C** elsewhere) to copy the selection; with no
selection it copies the visible terminal output. Drag the panel's top edge to
resize it and scroll with the mouse wheel or Shift+PageUp/PageDown. Typing
returns to the live prompt. Use **⌘V** to paste (**Ctrl+Shift+V** elsewhere).

Click **+ New**, press **Ctrl+Shift+`**, or choose **View → New Terminal** to start
another shell in the current project folder. Switch with the terminal tabs or
**Ctrl+PageUp/PageDown** while the terminal is focused. If the tabs overflow,
use **‹ / ›** to reach the others. Each terminal keeps its own shell, working
directory, command history, and scrollback. The **×** on a terminal tab closes
that session; the other shells keep running.

**Restart** replaces only the selected shell in the current project folder.
**Hide** keeps all terminal sessions running; reopening the panel restores the
selected terminal. Closing the editor window ends all of its shells. The panel starts
closed and collapses when vertical space is limited. **View → Open in Terminal**
still launches a separate system terminal.

**View → Switch Color Theme** toggles between dark and light and remembers the choice.
The Find bar provides clickable match navigation, search options, and replace
controls alongside the keyboard shortcuts.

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

### Language tools

Open the command palette and run **Show Completions** (also **Ctrl+Space**),
**Show Symbol Information**, **Show Diagnostics**, **Find References**,
**Format Document**, or **Rename Symbol**. Nib uses an installed language tool
for Go (gopls), Rust (rust-analyzer), Ruby (Ruby LSP), and JavaScript or
TypeScript (typescript-language-server or tsserver). Available actions depend
on the server and project configuration.

**Show Diagnostics** checks the current buffer on demand and marks lines in the
gutter. Select a diagnostic or reference in the results to jump to it.
**Rename Symbol** asks for the new name and shows the number of affected files
before applying changes in unsaved tabs. Format and rename are undoable in
each affected tab.

### Replace in project

Open **Find in Project** and use **⌘⌥R** for regex or **⌘⌥C** for
case-sensitive matching. On other platforms use Ctrl+Alt. Search starts with
literal, case-insensitive matching. With a search term entered, press
**Shift+Enter**, enter the replacement, and press **Enter** to preview the
changes. Regex replacements support capture references such as `$1`. Use
**Shift+Enter** from the preview to confirm and apply the edits in unsaved
tabs. Changes use one undo operation per file. Narrow searches with incomplete
results before applying a replacement.

## Edit and find text

Shortcuts below use macOS notation: **⌘** Command, **⌥** Option, and **⇧** Shift.
Use **Ctrl** in place of **⌘**, and **Alt** in place of **⌥**, on other platforms.
**Ctrl+Tab** uses Control on every platform.

| Action | Shortcut |
| --- | --- |
| New file / open file / save | ⌘N / ⌘O / ⌘S |
| Undo / redo | ⌘Z / ⇧⌘Z |
| Select all | ⌘A |
| Select next occurrence / skip occurrence | ⌘D / ⌘K |
| Select all occurrences | ⇧⌘D |
| Add cursor above / below | ⌘↑ / ⌘↓ |
| Move lines up / down | ⌥↑ / ⌥↓ |
| Duplicate lines up / down | ⌥⇧↑ / ⌥⇧↓ |
| Delete lines / join lines | ⇧⌘K / ⌘J |
| Uppercase / lowercase selection | ⌘U / ⇧⌘U |
| Shrink / expand selection | ⌥⇧← / ⌥⇧→ |
| Find / replace | ⌘F / ⌘⌥F |
| Next / previous match | ⌘G / ⇧⌘G |
| Replace one / replace all (in Find) | ⌘Enter / ⌘⌥Enter |
| Toggle case / whole word / regex / preserve case (in Find) | ⌘⌥C / ⌘⌥W / ⌘⌥R / ⌘⌥P |
| Go to line or `line:column` | ⌘L |

Use **Option-click** to add or remove a caret, or **Option-drag** to select a
column. Click and drag to select text; **Shift** extends keyboard selections.
**Home/End** and **⌘←/⌘→** move to the start or end of a line.

Find scans incrementally while you type. Matching is per line, so regular
expressions cannot span newlines. Replace-all is disabled when results exceed
the 100,000 stored-match limit; replacing more than 10,000 matches requires a
second press to confirm. Each replace-all or multi-cursor edit is one undo
operation.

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

Use **⌘/** to toggle line comments for supported source types. In source
files, typing `(`, `[`, or `{` can insert the closing bracket or surround the
selection. Nib underlines the matching pair near the caret. Use **Jump to
Matching Bracket** in the command palette to move between them.

For project indentation, set `indent_style`, `indent_size`, and `tab_width` in
`.editorconfig`. Matching sections in nearer directories override parent
settings. For example, use `[*.rs]` with `indent_style = space` and
`indent_size = 4` to indent Rust files by four spaces.

## Adjust the editor view

On macOS, open a Markdown file and choose **View → Toggle Markdown Preview**
or press **⌘Shift+M**. The HTML preview opens beside the source in the same window and updates
as you edit, including unsaved changes. It follows the active Markdown tab and
renders tables, task lists, code blocks, and images. Preview supports Markdown
files up to 2 MiB. Drag the divider between source and preview to resize the
panes. Use the preview’s **×** button or the same shortcut to close it. Rendering
uses the system `libcmark-gfm` library and WebKit.

Use **View → Increase Editor Text Size**, **Decrease Editor Text Size**, or
**Reset Editor Text Size**. The shortcuts are **⌘=**, **⌘-**, and **⌘0**
(**Ctrl** on other platforms). Nib remembers the last text size you choose.

Use **⌘B** (**Ctrl+B**) to toggle the file sidebar. Click **Ln / Col** in the
status bar to jump to a line. Enter `line:column` to jump to a specific column.

Choose **View → Toggle Split Editor** to see another tab beside the active
editor. Scroll the right pane independently. Click it or choose **Switch Split
Pane** to bring that tab into the editable pane.

Choose **View → Show Git Changes** to list staged, unstaged, and untracked
changes across the workspace Git repositories. Select an existing file to
open it. The editor gutter marks changes against HEAD, including unsaved edits.
Markers refresh after a short pause while editing and when you save or switch files.

## Resume a coding session

Open **File → Recent Files** or press **⌘E** (**Ctrl+E** on other platforms).
Use **↑/↓** and **Enter** to switch, or click a file. Nib remembers the eight
most recently used files, including the current file, and restores their caret
and scroll positions when reopened. Launching Nib without a path reopens the
last active file if it still exists.

If the app closes unexpectedly, Nib offers to reopen recovered untitled drafts
at launch. For a saved file with recovery data, reopen that file to recover its
unsaved changes. Recovery snapshots cover modified buffers up to 20 MiB and
are written after a one-second idle interval.

Nib detects external file changes when the window regains focus. Clean buffers
reload from disk; modified buffers require an explicit choice before overwrite.
Binary files and files with invalid UTF-8 open as read-only placeholders.

## Development

| Path | Purpose |
| --- | --- |
| `nib/src/main.rs` | CLI entry point |
| `nib-core/` | UI-independent rope buffer, selections, search, and branching undo history |
| `nib-ui/` | Rendering, input, workspace behavior, and embedded fonts |
| `scripts/` | Benchmarks and macOS packaging |
| `packaging/` | App icon, wordmark, and bundle metadata |
| `results/` | Benchmark inputs and recorded measurements |
| `spikes/` | Renderer experiments, built separately from the main workspace |

```sh
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets

# Core-only tests and a 100 MB buffer smoke benchmark
cargo test -p nib-core
cargo run --release -p nib-core --example perf
```

GitHub Actions runs formatting, Clippy, workspace tests, and release packaging
on Apple Silicon and Intel Macs for pushes and pull requests. It can also be
started manually from the Actions tab. Each successful build uploads a
`Nib-macos-arm64` or `Nib-macos-x86_64` artifact containing the ad-hoc signed
DMG, available for 14 days.

For rendering or input changes, follow the manual visual and IME checklist in
[PHASE2.md](PHASE2.md). Vietnamese Telex/VNI composition and the remaining manual
checks are still pending verification. The roadmap and implementation reports
are in [PHASE3.md](PHASE3.md); the original renderer comparison is in
[SPIKE.md](SPIKE.md).

## Performance

The targets are a first frame under 50 ms, text ready under 150 ms, keystroke to
pixel under 10 ms at p95, and a 100 MB file open under one second. These are goals,
not guarantees. The recorded Phase 2 run measured a 68 ms median first frame
and 80 ms text-ready time for a small file; the first-frame target was not met.
See [PHASE2.md](PHASE2.md) and [PHASE3.md](PHASE3.md) for hardware context,
subsequent measurements, and limitations of the timing harness.

```sh
# Launch benchmark: release build, 10 runs (requires Python 3 and a GUI session)
scripts/bench-nib.sh results/sample.txt
RUNS=20 scripts/bench-nib.sh results/sample.txt

# Log input-to-present timings while editing
NIB_PERF=1 cargo run --release -p nib -- results/sample.txt

# Compare the original renderer experiments
scripts/bench.sh
```

`NIB_BENCH_FRAMES=3` makes the app emit a JSON timing record and exit after three
frames. `NIB_FIND=quick` opens Find with a query for scan benchmarks.
