# UI/UX regression checklist

This pass keeps the native renderer, workspace trust model and lightweight
dependency graph. Unicode columns in the status bar and Go to Line count
Unicode scalar values (not UTF-8 bytes); editor movement and editing continue
to use grapheme boundaries, and language-server coordinates remain UTF-16.

- Resize to 480 × 350, zoom text to 32 pt, open a file with seven-digit line
  numbers, enable the split and Find/Replace. The source must retain space
  for text. Split/Markdown preview temporarily hide when too narrow and
  return when widened. A compact search bar uses the full window width.
- Drag the split divider; wheel horizontally and vertically over the
  secondary preview. Clicking the secondary still explicitly swaps panes;
  true independently editable panes with stable left/right focus are not
  implemented by this change.
- Open Find, Replace, Quick Open, and project replacement. Navigate with
  arrows/Home/End, select with Shift, test combining accents, emoji/ZWJ,
  Vietnamese IME preedit and commit; composition must not run a search or
  rename until committed. Test clipboard and Escape behavior.
- Search for more than eight results: PgUp/PgDn and wheel navigate pages.
  Ranked file/command/function results are capped (256), with a limit
  indicator; project replace remains subject to existing completeness
  and confirmation checks. On a small window, long toolbar menus paginate.
- Open a nested file using Quick Open. Explorer reveals its parent chain
  and scrolls to the file. Use **Focus Explorer** in the command palette
  followed by arrows, Enter or F2; Escape/Tab returns to the editor.
  Create a file or folder from a tree context menu. Existing names must
  not be overwritten. Test scrolling and focus in both themes.
- Open duplicate filenames; parent labels disambiguate them. Use **Open
  Tabs**, **Move Tab Left/Right**, and **Close Other Tabs** in the command
  palette. A dirty tab must still prompt before close.
- Check **Problems in Current File** after diagnostics and a save failure.
  Status notices are clickable for full details and dismissible.
- Restart after opening several named tabs, changing explorer visibility and
  splitting named documents. The last workspace restores the tab order,
  positions and split (up to 128 named tabs and 256 MiB of additional file
  reads; missing/oversized files are reported). Existing recovery copies
  remain separate. Workspace trust is never stored in the session.
  Restoring all distinct windows is not implemented by this change.
- On macOS, verify Settings → System theme, Menlo/Monaco/JetBrains Mono,
  font fallback and live theme updates. Inspect both themes at Retina
  and non-Retina scaling.

A native visual pass on macOS is still required; Linux tests and an Apple
Silicon cross-target typecheck do not exercise AppKit rendering, IME
candidate positioning or VoiceOver. Full accessibility tree integration
requires separate platform work.
