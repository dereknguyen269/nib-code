# Nib editor guide

[Build or install Nib](../README.md#get-started).

Shortcuts use **⌘** for Command, **⌥** for Option, and **⇧** for Shift. On
other platforms, substitute Ctrl for ⌘ and Alt for ⌥. Shortcuts written with
Ctrl use Control on every platform.

## Browse a workspace

Choose **File → Open Folder…** or press **⌘Shift+O** to add a project to the current window. Use **+** in the Explorer header to open more projects alongside it. Right-click a project root and choose **Remove from Workspace** to hide it while keeping its files and open tabs.

Choose **Window → Open Folder in New Window…** to give a project its own window. **Window → New Window** opens a blank editor (**⌘Shift+N**). Each window has its own project folders and tabs. On relaunch, Nib restores the last window’s project folders and active file. You can also run `nib path/to/folder` or drop a folder onto any editor window.

Use the sidebar button or **⌘B** to toggle the file tree. Click a folder to
expand it or a file to open it in a tab. The tree refreshes itself when files
or folders are added, removed, or renamed on disk — in another app, by git,
or in the built-in terminal — so no manual refresh is needed. Unexpanded
folders show their current contents when you expand them.

Drag the divider on the right edge of the sidebar to resize it. It can expand
with the window while leaving at least 320 logical pixels of space for the editor. Right-click
or Control-click on macOS to open the file tree menu. **Larger Tree Text** and
**Smaller Tree Text** change the size of file and folder names. Nib remembers
both the width and text size.

Right-click a file or subfolder to copy its full or workspace-relative path,
rename it, move it to another folder, or delete it. On macOS, deleted items go
to Trash. Open tabs follow moved and renamed files. If you delete a file
with unsaved changes, those changes stay open in an untitled tab.

The header shows the project name and current Git branch when available.

## Work in tabs

Switch tabs with **Ctrl+Tab** and **Ctrl+Shift+Tab**. Close a tab with **⌘W**
(**Ctrl+W** on other platforms) or its **×** button. Each open tab keeps its
edits, undo history, and cursor position as you switch. Nib asks what to do
with unsaved changes when you close a modified tab or quit. The branching undo
history uses an approximate 64 MiB per-document budget, pruning old history
while retaining the current text and latest undo transaction. Set
`NIB_UNDO_BUDGET_MB` (1–4096) before launch to change it.

Choose **File → Reload from Disk…** to load the current on-disk version into
the active tab. Nib asks before discarding unsaved edits.

## Edit text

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
| Find in file / replace | ⌘F / ⌘⌥F |
| Next / previous match | ⌘G / ⇧⌘G |
| Replace one / replace all (in Find) | ⌘Enter / ⌘⌥Enter |
| Toggle case / whole word / regex / preserve case (in Find) | ⌘⌥C / ⌘⌥W / ⌘⌥R / ⌘⌥P |
| Go to line or `line:column` | ⌘L |

Use **⌥-click** to add or remove a caret and **⌥-drag** to select a column.
Drag to select text. **⇧-click** extends the selection from its anchor.
Double-click selects a word and triple-click selects a line. Drag after a
double- or triple-click to extend the selection by whole words or lines.
**Home/End** and **⌘←/⌘→** move to the start or end of a line.

Use **⌘C**, **⌘X**, and **⌘V** to copy, cut, and paste. **Enter** carries the
line’s indentation forward. **Tab** indents selected lines, and **Shift+Tab**
removes one level of indentation.

Use **⌘/** to toggle line comments for supported source types. In source
files, typing `(`, `[`, or `{` can insert the closing bracket or surround the
selection. Nib underlines the matching pair near the caret. Use **Jump to
Matching Bracket** in the command palette to move between them.

For project indentation, set `indent_style`, `indent_size`, and `tab_width` in
`.editorconfig`. Matching sections in nearer directories override parent
settings. To indent Rust files by four spaces, use a `[*.rs]` section with
`indent_style = space` and `indent_size = 4`.

### Find and replace in a file

Press **⌘F** to open Find or **⌘⌥F** to show the replacement field. Use the
bar’s buttons or the keyboard shortcuts to change search options and navigate
matches. Press **Tab** to switch fields when both are visible. Press **⌘A**
in a field to select its contents. Click the document to resume editing with
the bar still open. Press **Esc** to close it.

Find scans incrementally as you type and wraps from the caret. Matching is
line by line, so regular expressions cannot span newlines. Replace All is
disabled above the 100,000 stored-match limit. Replacing more than 10,000
matches requires a second confirmation. Each Replace All or multi-cursor
edit is one undo operation.

## Search a workspace

Click **Search files and commands** or press **⌘P** to search
the current window’s projects by filename, relative path, or an abbreviation. Use **↑/↓** and
**Enter** to open a result. Quick open searches recent files when there is no
workspace. Workspace search skips `.git`, `node_modules`, `target`, `.venv`, and
common generated/cache folders such as `tmp`, `log`, `vendor`, `dist`, and `build`.
It also honors nested `.gitignore`, `.ignore`, and repository-local Git excludes.
Add a `.nibignore` file to any project folder for Nib-specific exclusions using
Git ignore syntax (for example, `secrets/` or `*.generated.ts`).
Hidden files are included unless excluded by an ignore rule. Open unsaved
buffers override disk content only for included files. Close and reopen search
after changing ignore files.

Press **⌘Shift+F**, or choose **File → Find in Project…**,
to search text across every project in the window. Type a keyword, use **↑/↓**
to browse matches, and press **Enter** to open the file and select the match.
Search defaults to literal, case-insensitive matching, includes unsaved edits in open files, and
shows a file, line, column, and preview for each match. With no project open, it
searches named open tabs regardless of workspace ignore rules. It skips binary/non-UTF-8 files and files over 2 MiB,
and uses the same excluded folders as Quick Open. Searches are bounded to 20,000
non-ignored filesystem entries, 128 MiB of text, and 1,000 matches. The status bar reports
when the scan or match limit is reached. Narrow the keyword to refine results.

Press **⌘Shift+P** or type `>` in Quick Open
to search menu commands. Type part of a command name, then press **Enter** to run it.

### Replace across files

Open **Find in Project** and use **⌘⌥R** for regex or **⌘⌥C** for
case-sensitive matching. Search starts with
literal, case-insensitive matching. With a search term entered, press
**Shift+Enter**, enter the replacement, and press **Enter** to preview the
changes. Regex replacements support capture references such as `$1`. Use
**Shift+Enter** from the preview to confirm and apply the edits in unsaved
tabs. Changes use one undo operation per file. Narrow searches with incomplete
results before applying a replacement.

## Read and navigate code

Nib highlights keywords, function calls, strings, constants, numbers and comments within each line.
It recognizes Rust, JavaScript and TypeScript (including JSX and TSX), Python,
C and C++, Go, Java, C#, Swift, Kotlin, Ruby, PHP, shell scripts, JSON, TOML,
YAML, Dockerfiles, dotenv files, HTML, XML, and CSS. Ruby highlighting includes
Gemfiles, Rakefiles, gemspecs, Rails ERB templates, and other common Ruby project files.

**⌘-click** a symbol on macOS (**Ctrl-click** elsewhere) to jump to its
definition. From the keyboard, use **F12** or choose **Go to Definition** in
the **File** menu with the caret on a symbol.

Nib can use installed language tools for Go, Rust, Ruby, and
JavaScript/TypeScript. It can use the
TypeScript server bundled with VS Code when Node.js is available. The first
request to launch an external language tool asks whether you trust the exact
project folder for the current window session. Tools can run build
scripts or plugins, so choose **Restricted Mode** for unfamiliar repositories.
Go to Definition still uses Nib's text-based fallback in restricted mode.
Use **File → Reset Workspace Trust** to clear choices for future requests; trust
is not saved across launches. Trusted language tools let Nib resolve imported
aliases, distinguish same-named declarations, and use
unsaved edits from open tabs.

When a language tool is unavailable or returns no target, Nib searches
common declarations by name in the current file, open tabs, and workspace
(or neighboring files outside a workspace). It reports ambiguous matches
and skips source files over 2 MiB.

Choose **File → Search Functions…** or press **⌘T**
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

## Adjust the editor view

On macOS, open a Markdown file and choose **View → Toggle Markdown Preview**
or press **⌘Shift+M**. The HTML preview opens beside the source in the same window and updates
as you edit, including unsaved changes. It follows the active Markdown tab and
renders tables, task lists, code blocks, and images. Preview supports Markdown
files up to 2 MiB. Drag the divider between source and preview to resize the
panes. Use the preview’s **×** button or the same shortcut to close it. Rendering
uses the system `libcmark-gfm` library and WebKit. The preview displays local and embedded Markdown images by default.
Raw HTML is omitted, scripts and external navigation inside the embedded view
are blocked, and remote images do not load automatically. Use
**View → Toggle Remote Markdown Images** to explicitly allow HTTPS images
for the current Markdown file until the preview closes; toggle again to disable.
Ordinary external links open in your browser only when clicked.

Choose **Nib → Settings…** on macOS or press **⌘,** to change the color theme
and text size across open windows. The **View** menu offers **Color Theme:
Light** and **Color Theme: Dark**. The command palette also offers **Switch
Color Theme**. Nib remembers the chosen theme.

Use **View → Increase Editor Text Size**, **Decrease Editor Text Size**, or
**Reset Editor Text Size**. The shortcuts are **⌘=**, **⌘-**, and **⌘0**.
Nib remembers the last text size you choose.

Click **Ln / Col** in the status bar to jump to a line. Enter `line:column` to jump to a specific column.

Choose **View → Toggle Split Editor** to see another tab beside the active
editor. Scroll the right pane independently. Click it or choose **Switch Split
Pane** to bring that tab into the editable pane.

Choose **View → Show Git Changes** to list staged, unstaged, and untracked
changes across the workspace Git repositories. Select an existing file to
open it. The editor gutter marks changes against HEAD, including unsaved edits.
Markers refresh after a short pause while editing and when you save or switch files.

## Use the terminal

Press `` Ctrl+` `` or choose **View → Toggle Terminal Panel** to open the built-in
terminal. It runs your login shell in the active project folder (or the current
file's parent directory), with ANSI colors, tab completion, command history,
Ctrl+C, and 5,000 lines of scrollback. Click the terminal to focus it or click
the editor to return to editing. Drag to select terminal text, then use
**Copy** or **⌘C** (**Ctrl+Shift+C** elsewhere). With no selection, Copy takes
the visible output. Drag the panel's top edge to
resize it and scroll with the mouse wheel or Shift+PageUp/PageDown. Typing
returns to the live prompt. Use **⌘V** to paste (**Ctrl+Shift+V** elsewhere).

Full-screen terminal apps (`vim`, `less`, `opencode`, `codex`, …) render in
the alternate screen, which has no scrollback of its own, so while one is
running the wheel belongs to the app: it is forwarded as mouse reports when
the app asked for mouse tracking, or as ↑/↓ arrow keys in the alternate
screen when the app has not turned that off (DECSET 1007). Shift+PageUp/
PageDown likewise sends PageUp/PageDown to the app instead of scrolling
locally. Ordinary shell output keeps using the terminal's own 5,000-line
scrollback.

Click **+ New**, press `` Ctrl+Shift+` ``, or choose **View → New Terminal** to start
another shell in the current project folder. Switch with the terminal tabs or
**Ctrl+PageUp/PageDown** while the terminal is focused. If the tabs overflow,
use **‹ / ›** to reach the others. Each terminal keeps its own shell, working
directory, command history, and scrollback. The **×** on a terminal tab closes
that session while the other shells keep running.

**Restart** replaces only the selected shell in the current project folder.
**Hide** keeps all terminal sessions running. Reopening the panel restores the
selected terminal. Closing the editor window ends all of its shells. The panel starts
closed and collapses when vertical space is limited. **View → Open in Terminal**
still launches a separate system terminal.

## Resume a coding session

Open **File → Recent Files** or press **⌘E**.
Use **↑/↓** and **Enter** to switch, or click a file. Nib remembers the eight
most recently used files, including the current file, and restores their caret
and scroll positions when reopened. Launching Nib without a path reopens the
last active file if it still exists.

If the app closes unexpectedly, Nib offers to reopen recovered untitled drafts
at launch. For a saved file with recovery data, reopen that file to recover its
unsaved changes. Choose **Recover Copy** to open the snapshot as a separate
unsaved tab without replacing the current disk file, **Keep for Later** to retain
the snapshot, or **Discard Snapshot** to explicitly remove it. A newer disk
timestamp does not discard recovered edits. Recovery snapshots cover modified
buffers up to 20 MiB and are written by a background worker after a one-second idle interval. On macOS
and Linux, Nib writes its private state with owner-only file and directory
permissions; existing document permissions are preserved on normal saves.

Nib detects external file changes when the window regains focus. Clean buffers
reload from disk. Nib asks before a save overwrites external changes.
Binary files and files with invalid UTF-8 open as read-only placeholders.

Very long physical lines (over 32 KiB) use bounded horizontal shaping windows
without syntax highlighting, with approximate virtual character coordinates
outside the shaped viewport. The original UTF-8 bytes and grapheme-aware editing
are unchanged. Regular lines still use the normal exact shaped layout.
