# Phase 2 — window + render: report

Built: `nib-ui` (winit 0.30 + wgpu 25 + glyphon 0.9/cosmic-text 0.14) and the
`nib` binary. You can open a file, edit it, and save it.

```sh
cargo run --release -p nib -- path/to/file     # or just `nib` for untitled
NIB_PERF=1 cargo run --release -p nib          # per-keystroke input→present timings
scripts/bench-nib.sh results/sample.txt        # launch bench (10 runs)
```

## Implementation notes

- **Per-line shaping cache**, invalidated from `nib-core`'s new
  `version()` / `take_dirty_from_line()` signal: entries at/after the first
  edited line drop; only visible lines are (re)shaped. No whole-document
  shaping anywhere (the spike showed that costs ~0.18 ms/line).
- **Two-stage startup**: window + GPU + rect pipeline present a chrome frame
  first; fonts load after. Fonts are **embedded JetBrains Mono** (Regular+Bold,
  `nib-ui/assets/fonts/`) + on-demand macOS fallbacks (Menlo, Arial Unicode) —
  no full system-font scan on the startup path.
- Rendering: one glyphon prepare for all visible lines + title/status bars;
  custom quad pipeline for backgrounds, current-line highlight, selection,
  caret (blinking, 530 ms), IME-preedit underline, scrollbar.
- Input: keyboard (⌘S save, ⌘O open dialog via `rfd`, ⌘Z/⇧⌘Z undo/redo, ⌘A,
  arrows/Home/End with ⇧-extend, ⌘←/→ line start/end), mouse click + drag
  selection (hit-tested against shaped glyphs, snapped to graphemes),
  wheel scrolling, horizontal scroll follows caret.
- IME: `Ime::Preedit` renders inline at the caret with an underline;
  `Ime::Commit` inserts. Plain `KeyEvent.text` insertion is suppressed while
  a preedit is active to avoid double-insert. **Not yet human-verified** (see
  checklist below) — this remains the Phase-2 exit gate item.

## Measured (release, this Mac, warm; `scripts/bench-nib.sh`)

| Case | first frame (chrome) | text-ready | notes |
|---|---|---|---|
| small file, median of 10 | 68 ms (p95 120) | **80 ms** | stage split: event loop ~21–47 ms + window ~35 ms = platform floor; GPU/pipeline ~4 ms; embedded-font init ~12 ms |
| 100 MB file, median of 3 | 159 ms (incl. load) | **171 ms** (≪ 1 s gate) | viewport-only shaping; steady frames 4–6 ms |

Frame times in bench mode show the same ~30 ms occluded-window throttling
pattern seen in the spike (windows launched unfocused in a loop); the
trustworthy signal is steady-state frames at **3–6 ms**, i.e. inside the
16 ms scroll budget. True keystroke→pixel p95 needs the `NIB_PERF=1`
interactive measurement below.

**Budget honesty:** launch→first-frame <50 ms is *not* met (median 68 ms) —
winit `EventLoop::new` + macOS window creation alone measured 56 ms+ warm.
The amended target from `SPIKE.md` (text-interactive <150 ms median) **is**
met at 80 ms. First run after a rebuild is a cold-shader outlier (~230/535 ms).

## Manual gate — please run (IME + visual)

```sh
cargo run --release -p nib -- results/sample.txt
```

1. Enable the macOS **Vietnamese** input source (Telex or VNI). Click into the
   text, type `tieengs vieejt` (Telex): composition/preedit should show inline
   with underline, commit should produce `tiếng việt` exactly once. Watch
   stderr for `nib:ime_preedit` / `nib:ime_commit`.
2. Sample-file rendering: Vietnamese `đường trường được`, 👨‍👩‍👧‍👦 / 👋🏽 / 🇻🇳
   (record tofu vs glyph), combining `é`.
3. Edit + ⌘S: file on disk updated, `● modified` clears. ⌘O opens a picker.
4. Mouse: click-place caret, drag-select, wheel-scroll a big file
   (`results/big.txt`), arrows/Home/End/⇧-arrows.
5. With `NIB_PERF=1`, type on a 10k-line file and check the
   `input_to_present` log stays <10 ms typically.

If IME commit/preedit misbehaves under winit, the fallback recorded in
`SPIKE.md` is egui/glow for the input layer — decide before Phase 3 builds
multi-cursor/fuzzy UI on top.

## Built-in terminal — macOS manual checklist

Automated checks cover PTY startup, working directory, resize, input, exit,
cleanup, bounded scrollback, ANSI parsing, and terminal text layout. Native
pointer interaction and IME still require a human pass:

1. Open a project, press Ctrl+backtick, and run `pwd`, `stty size`, and a command
   with colored output. Tab completion and Up/Down should use shell history.
2. Drag the panel's top edge and resize the window. `stty size` should track the
   visible rows and columns. Hide and reopen the panel; the shell should persist.
3. Run `sleep 30`, then Ctrl+C. The prompt should return. Ctrl+A/E/U/L/D should
   reach the shell without changing the document or invoking editor commands.
4. Paste with Cmd+V; Copy/Cmd+C should copy the visible terminal output. Click
   the editor, type, undo, and return to the terminal; input must follow focus.
5. With Vietnamese Telex/VNI enabled, compose `tiếng việt` in the terminal.
   Preedit should appear at its cursor with an underline and commit exactly once.
6. Produce several pages of output; wheel and Shift+PageUp/PageDown should browse
   history. Type to return to the prompt. Try `less` or `vim` and verify that
   quitting restores the normal screen. Run `exit`, then use Restart.
7. Use + New, Ctrl+Shift+backtick, and View → New Terminal to start several
   shells. Set different variables/directories in each and switch with the tabs
   and Ctrl+PageUp/PageDown; their input, output, and scrollback must stay separate.
   Start a command in one tab and switch away; it must continue in the background.
   Create enough tabs to overflow the strip and verify the navigation arrows.
   Close one tab with its ×, restart another, and hide/reopen the panel; the other
   shells should retain their state. Closing the last tab should hide the panel.

The native terminal checklist has not been human-verified.

## Known Phase-2 shortcuts

- No syntax highlighting (Phase 4), no tabs/config/theme (Phase 5), no desired-
  column memory for ↑/↓ across short lines, no wrap (long lines h-scroll),
  modified flag is version-based (undoing back to the saved text still shows ●),
  ⌘Q exits immediately via `std::process::exit` (no dirty prompt yet).
