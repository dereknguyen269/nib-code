# macOS verification checklist

Run these checks after changes to rendering, input, or the terminal. Work in a
temporary copy of the sample file so save and recovery checks leave the tracked
fixture intact.

```sh
nib_check_dir="$(mktemp -d)"
cp results/sample.txt "$nib_check_dir/sample.txt"
cargo run --release -p nib -- "$nib_check_dir/sample.txt"
```

## Editor input and rendering

1. Verify that Vietnamese text such as `đường trường được` and a decomposed
   combining character such as `é` render correctly. Check 👨‍👩‍👧‍👦, 👋🏽,
   and 🇻🇳 and record any missing glyphs or fallback rendering.
2. Enable the macOS Vietnamese Telex or VNI input source. For Telex, type
   `tieengs vieejt`. The composition should appear underlined at the caret
   and commit as `tiếng việt` exactly once. Check stderr for
   `nib:ime_preedit` and `nib:ime_commit`.
3. Click to place the caret. Drag to select text, **⇧-click** to extend it,
   double-click to select a word, and triple-click to select a line. Verify
   **⌥-click** for a second caret and test an IME commit with both carets.
4. Move with the arrow keys and **Home/End**. Hold **⇧** to extend selections.
   Scroll a large text file with the wheel and scrollbar. Resize the window
   and check tabs, the sidebar, and the split pane.
5. Open Find with **⌘F**, type a search, and navigate with **Enter** and
   **⇧Enter**. Select the query with **⌘A** and replace it. Click the document
   and type again. The edit should go into the document while Find remains
   visible. Shrink the window with Replace open and check that the fields
   and controls remain usable.
6. Save a change with **⌘S**. Verify the file on disk and that the modified
   indicator clears. Press **⌘O** and confirm that the file picker opens.

For latency checks, generate a 10,000-line fixture and open it with timing
enabled.

```sh
awk 'BEGIN { for (i = 1; i <= 10000; i++) print "Sample line " i }' > "$nib_check_dir/large.txt"
NIB_PERF=1 cargo run --release -p nib -- "$nib_check_dir/large.txt"
```

Type in the focused window and compare the `input_to_present` timings with the
10 ms p95 target. Record the machine, build, and timings with the results.

For long-line regression checks, write a temporary line using
`python3 -c 'print("abc\tđi界🙂" * 50000)' > "$nib_check_dir/long.txt"`.
Open it, scroll horizontally in both directions, jump with Home/End and
Go to Line/Column, select and edit at distant positions, and switch split
panes. Verify the caret stays visible, characters round-trip on save, and
Find remains responsive while scanning frequent matches. While an idle
recovery snapshot is written, switch tabs and immediately save or discard:
no obsolete snapshot should reappear. Measure CPU while Nib is unfocused.

## Terminal

Automated checks cover PTY startup, working directory, resize, input, exit,
cleanup, bounded scrollback, ANSI parsing, and terminal text layout. Run the following checks in a native window.

1. Open a project, press Ctrl+backtick, and run `pwd`, `stty size`, and a command
   with colored output. Verify Tab completion and Up/Down history navigation.
2. Drag the panel's top edge and resize the window. `stty size` should track the
   visible rows and columns. Verify that the shell persists when you hide and reopen the panel.
3. Run `sleep 30`, then Ctrl+C. The prompt should return. Ctrl+A/E/U/L/D should
   reach the shell without changing the document or invoking editor commands.
4. Paste with **⌘V**. **Copy** or **⌘C** should copy selected text, or the
   visible output when there is no selection. Click the editor, type, undo,
   and return to the terminal. Input should follow focus.
5. With Vietnamese Telex/VNI enabled, compose `tiếng việt` in the terminal.
   Preedit should appear at its cursor with an underline and commit exactly once.
6. Produce several pages of output. Browse history with the wheel or
   Shift+PageUp/PageDown. Type to return to the prompt. Try `less` or `vim` and verify that
   quitting restores the normal screen. Run `exit`, then use Restart.
   With an alternate-screen TUI that tracks the mouse (`opencode`, `codex`),
   verify that the wheel (and Shift+PageUp/PageDown) scrolls the app's own
   content rather than doing nothing, and that quitting the app restores the
   shell and its scrollback.
7. Use + New, Ctrl+Shift+backtick, and View → New Terminal to start several
   shells. Set different variables/directories in each and switch with the tabs
   and Ctrl+PageUp/PageDown. Verify that their input, output, and scrollback
   stay separate and that a command continues running when you switch tabs.
   Create enough tabs to overflow the strip and verify the navigation arrows.
   Close one tab with its **×**, restart another, then hide and reopen the
   panel. The other shells should retain their state. Closing the last tab should hide the panel.
