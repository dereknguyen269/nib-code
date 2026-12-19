# Phase 3 plan and results — editing, search, and recovery

Historical plan and implementation notes. The baseline, proposed dependencies,
and limitations describe Phase 3. See the [editor guide](docs/editor.md) for
current behavior and the [macOS checklist](docs/macos-checks.md) for verification.

Selected scope: editing power + find/replace + fuzzy navigation + safety.
Explicitly **not** in Phase 3: syntax highlighting (Phase 4), tabs/config/theme
(Phase 5), LSP, terminal, git, minimap, split panes, plugins.

The original entry gate was the [Phase 2 manual IME and visual check](PHASE2.md#manual-verification).
Slice 3A's `nib-core` work is UI-free and can proceed regardless; wiring
multi-caret IME behavior in `nib-ui` waits until that gate passes (or the
egui/glow fallback in `SPIKE.md` is chosen).

## Guardrails (apply to every slice)

- Budgets carried over: text-interactive <150 ms median (small file), 100 MB
  file opens <1 s, keystroke→pixel <10 ms p95 on the *interactive*
  `NIB_PERF=1` measurement (bench-mode frame times are occluded-window
  artifacts, not signal).
- No whole-document shaping, scanning, or copying on the input path. Search
  and file enumeration run in bounded slices (time-sliced per frame) or on a
  worker thread, cancellable by buffer version + query.
- Every core command is a pure `nib-core` transform with unit tests;
  user-visible edits go through the existing undo tree as one edit group.
- Re-run after 3A and 3C: `cargo test --workspace`, clippy, fmt,
  `scripts/bench-nib.sh results/sample.txt` (10 runs), 100 MB spot run.

## Current baseline (verified in code)

- `nib-core`: `insert_str`/`delete_*`/moves already apply across all
  selections; `Selection::normalize` merges overlaps; branching undo tree.
  Missing: add-cursor-above/below, column selection, occurrence selection,
  expand-selection, line transforms, search, goal column for ↑/↓.
- `nib-ui`: single buffer, hard-coded keys (⌘S/⌘O/⌘Z/⇧⌘Z/⌘A/arrows/Home/End,
  ⌘←/→, Esc collapses to carets), click+drag selection, no overlays, no
  match highlighting, mouse modifiers unused beyond drag.

## Slice 3A — editing power (`nib-core` commands + key wiring)

Core (`buffer.rs` / `selection.rs`), all selections normalized + grapheme-snapped:

1. `add_cursor_above` / `add_cursor_below` using a stored goal column
   (also fixes the known ↑/↓ short-line column loss: `move_up`/`move_down`
   keep goal column, reset on horizontal moves/edits).
2. `add_cursors_in_column(anchor, head)` for rectangular ⌘-drag.
3. `select_next_occurrence` (word/slice under the primary selection, searching
   forward from the following selection, wrapping), `skip_occurrence`,
   `select_all_occurrences`. Selection text containing `\n` still works —
   occurrence search runs on the selected slice, not per line.
4. `expand_selection` / `shrink_selection` with an expansion stack cleared on
   edit or manual cursor move: word → bracket contents (incl. brackets) →
   line content → whole line → paragraph → whole file.
5. Line transforms over the lines touched by each selection:
   `duplicate_lines`, `move_lines_up/down`, `delete_lines`, `join_lines`,
   `sort_lines` (selection-scoped), `transform_case` (upper/lower/title).

UI wiring (`editor.rs`): ⌘/Ctrl+click toggles an extra caret; ⌘-drag starts a
column selection; ⌘D select-next, ⌘K skip, ⌘⇧D select-all-occurrences,
⌘↑/⌘↓ add cursor above/below; line/expand/case commands get keys + palette
entries in 3C. IME: commit applies at all carets, preedit anchored at the
first caret — **flagged risk**, verified at the Phase 2 gate; if winit can't
anchor preedit sanely, multi-caret composition is disabled until fixed.

Tests: unit per command; property tests extended with the new ops checked
against a naive model (normalize/boundary invariants after every step).

**3A gate:** keyboard-only rename across a file — select word, ⌘D ×3, type,
one ⌘Z restores everything; 100 MB insert benchmark unchanged.

## Slice 3B — find/replace + go-to-line

Core (`search.rs` new): `find_matches` over line ranges with
{case-sensitive, whole-word, regex} options; non-overlapping, char-snapped
results; `find_next`/`find_prev` with wrap from a head offset;
`replace_all_matches` as a **single undo group**, literal preserve-case
(lower/UPPER/Capitalized), regex `$1` expansion via the `regex` crate.
V1 limitation, documented in-app: regex/literal document search is per-line
(no cross-line matches); selection-slice occurrence search (3A) is exempt.

UI: find bar overlay (query, Aa/word/regex toggles, `n/m` status, live
preview selection, Esc restores the pre-find selection), ⌘F find,
⌘⌥F replace fields, ⌘G/⌘⇧G next/prev, replace-one / replace-all buttons
(replace-all confirms when matches >10k — undo payload size). Match
highlighting renders rects only for matches intersecting visible lines.
Goto-line overlay (`12` or `12:5`, clamped, error shown in status bar).

Perf: match enumeration is time-sliced (scan budget per frame, first matches
rendered immediately, count fills in); cancelled on query or buffer-version
change. **Gate:** find on `results/big.txt` reaches a full count with no
input-path frame spikes in the `NIB_PERF=1` log.

## Slice 3C — fuzzy open + command palette

Architecture first (small): `nib-ui/src/commands.rs` — a command registry
{id, title, keywords, keybinding label, run fn}. Existing hard-coded keys
route through it where practical; every 3A/3B command registers. One shared
overlay state machine (`overlay.rs`): keyboard-first list, ↑/↓+Enter,
Esc semantics, mouse click optional. Rendered with the existing rect+glyphon
path (no new pipeline work expected in `gpu.rs`).

- **File open (⌘P):** folder from `nib <dir>` arg or palette “Open Folder”.
  Enumeration via `ignore::WalkBuilder` (respects `.gitignore`/`.ignore`,
  skips hidden by default) on a worker thread → channel → UI; cap 100k
  entries with a truncation note. Matching via `nucleo` on a background
  slice budget; ranking = fuzzy score + frecency (count + recency persisted
  as TSV in the app-support dir — no config framework yet, that's Phase 5).
  Single-file launch does **no** directory walk (startup budget intact).
- **Buffer switching:** still one visible buffer (tabs are Phase 5). Opened
  buffers are stashed in a path→(Buffer, caret) map so switching via ⌘P
  never loses edits; a dirty untitled buffer blocks switching with a status
  error (“save first”) instead of silent loss.
- **Palette (⌘⇧P):** all registered commands fuzzy-matched by title/keywords;
  empty query shows commands + recent files. Also the home for
  “Reload File”, “Save Anyway”, recovery actions (3D).

Deps added to `nib-ui`: `ignore`, `nucleo`, `regex` (3B).

**3C gate:** open a project folder, ⌘P → partial path → open; palette runs
every 3A/3B command; `scripts/bench-nib.sh` small-file median still <150 ms.

## Slice 3D — safety

1. **Atomic save:** write temp sibling → flush → preserve original file mode →
   rename over target; CRLF bytes unchanged (core `write_to`). Failure removes
   the temp and surfaces in the status bar.
2. **Crash recovery:** debounced (1 s) recovery copy per buffer in app-support
   (`~/Library/Application Support/nib/recovery/`, keyed by path hash), v1
   capped at 20 MB buffers (documented). On open, a recovery newer than the
   file loads as modified content with a status-bar notice; palette actions
   “Recovered: Keep / Discard”. Successful save or clean unmodified quit
   deletes the recovery.
3. **Session restore:** last session (open paths + caret offsets + scroll)
   written on quit/edit debounce; bare `nib` reopens it, explicit file arg
   wins. Lazy: only the first buffer loads eagerly.
4. **External changes:** mtime+length poll on window focus and pre-save.
   Unmodified buffer → auto-reload, caret clamped. Modified buffer → save
   blocked with status error; palette “Reload File” / “Save Anyway” decides.
5. **Invalid UTF-8/binary:** NUL sniff in the first 8 KB or decode error →
   read-only placeholder with a clear status message; edits disabled rather
   than corrupting bytes.

*Stretch (not gating):* undo-history browser (palette list + jump). Needs a
tree-snapshot API in `undo.rs` (node summaries: range, size, child count)
since today only `step_back`/`step_forward` exist; do only if 3A–3D land clean.

**3D gate:** `kill -9` mid-edit → relaunch recovers the text; external edit
while open is handled both ways; save preserves mode + CRLF (existing tests +
manual check).

## Slice 3A results (implemented)

Core (`nib-core/src/buffer.rs`):

- Goal columns: per-selection desired column (parallel to `selections`),
  kept across ↑/↓ and add-cursor, reset by any other command — including
  no-op edits/undo, which the property model now mirrors exactly.
- `add_cursor_above`/`add_cursor_below` grow from the topmost/bottommost
  selection (repeated presses walk outward); caret anchors track the goal
  column so clamped short lines don't corrupt later adds.
- `add_cursors_in_column(anchor, head)`: one selection per line between the
  two points, clamped per line.
- Occurrence selection is plain **substring** search (so `foo` matches inside
  `foo_1` once selected; the first press from a caret selects the whole word,
  word chars = alphanumeric + `_`). Single-line needles scan line slices —
  no whole-document copy on the ⌘D path.
- `expand_selection`/`shrink_selection` with a 32-deep stack, cleared on
  edit/manual move: word → bracket inner → bracket incl. → line content →
  line incl. → paragraph → file. Bracket pairs are found in a ±200-line
  window (v1 limitation); strings/comments aren't parsed.
- Line transforms (`duplicate_lines`, `delete_lines`, `move_lines_up/down`,
  `join_lines`, `sort_lines`, `transform_selection_case`): terminator-aware
  (contents swapped with the terminator staying between lines; deleting an
  unterminated last line takes the preceding terminator; CRLF preserved),
  one undo group each, with intended post-edit selections recorded in the
  undo node via `apply_ranges_with_after`.

UI (`nib-ui/src/editor.rs`): ⌘D next / ⌘K skip / ⌘⇧D all occurrences /
⌘⇧K delete lines / ⌘J join / ⌘U upper / ⌘⇧U lower; ⌘↑/⌘↓ add cursor;
⌥↑/⌥↓ move lines; ⌥⇧↑/⌥⇧↓ duplicate; ⌥⇧←/→ shrink/expand; ⌘-click toggles
a caret, ⌘-drag builds a column. Multi-caret IME commit inserts at all
carets (preedit anchored at the first) — still covered by the Phase 2
manual gate.

Verification: 22 unit tests (10 new) + 2 proptest suites (exact-model with
goal tracking; invariant-only interleavings of all 3A ops) pass; clippy
clean. Bench after 3A (release, warm): small-file text-ready median 87 ms
(10 runs, <150 ms gate; min 82 ms), 100 MB median 178 ms (≪1 s);
core perf smoke unchanged (load 70 ms, EOF insert 0.001 ms/op).

**Pending manual check** (same headless limitation as Phase 2): the 3A gate
by hand — select a word, ⌘D ×3, type a replacement (all change), one ⌘Z
restores all; ⌘-click/⌘-drag column on screen; ⌥-arrow line moves. The
core-level equivalent is covered by `occurrence_select_next_skip_all_and_rename`.

## Slice 3B results (implemented)

Core — `nib-core/src/search.rs` (new):

- `Matcher::new(query, SearchOptions{case_sensitive, whole_word, regex})`
  picks one of three engines: exact `Literal`, ASCII-lowercased
  `LiteralAsciiInsensitive` (fast path), or `regex::Regex` (also the fallback
  for case-insensitive non-ASCII, since Unicode folding is only correct there).
  Zero-width matches are skipped; whole-word requires a non-word char (or an
  edge) on both sides.
- `for_each_in(text, base, f)` is allocation-free so whole-document counting
  never collects; `find_in` is the collecting wrapper. `expand_replacement`
  (`$1` groups) and `preserve_case` (lower/UPPER/Capitalized) live here too,
  both unit-tested.
- Buffer API: `find_in_line` / `find_in_line_into` (append without a per-line
  temporary `Vec`, using the rope slice directly when contiguous),
  `find_matches`, `count_matches`, `replace_matches` (sorted, de-duplicated,
  overlap-safe, one undo group). Per-line by construction: terminators are
  excluded, so CRLF/LF/CR files all round-trip.
- Bulk path: any edit group with >64 replacements (replace-all, and the same
  rule on undo/redo) skips per-splice line-index maintenance and rebuilds the
  index once, marking the whole shaped-line cache dirty.

UI — `nib-ui/src/find.rs` (new) + `editor.rs`:

- `FindState`: compiles the query, then scans **from the caret line to EOF,
  wrapping back to the caret**, storing matches in navigation order; a 3 ms
  per-frame budget keeps typing flat; matches beyond a 100k storage cap are
  still counted (`n/total+`) but replace-all refuses (`truncated`).
  `replace_one`/`replace_all` re-run the scan after the edit, so the bar never
  shows stale offsets; both go through the undo tree (replace-all = one group).
- Bar overlay (rect + the existing glyphon path, no new pipeline): query and
  replacement fields, `[Aa][W/w][.*][P/p]` toggles, regex errors, `n/m` counter,
  per-frame scan progress (`n/…`), and match rects for visible lines only
  (current match brighter). `Esc` restores the pre-find selection when the
  buffer version is unchanged. `NIB_FIND=query` opens the bar pre-seeded for
  benchmarking.
- Goto-line overlay: `line` or `line:col` (1-based), clamped to the last
  line/column, errors stay in the bar for correction.
- Keys: ⌘F find · ⌘⌥F replace field · ⌘G / ⌘⇧G next/prev (also from normal
  mode) · ↵ next, ⇧↵ prev · Tab field · ⌘↩ replace one · ⌘⌥↩ replace all
  (second press required above 10 000 matches) · ⌘⌥C/W/R/P case/word/regex/
  preserve-case · ⌘L goto line · Esc close. IME commits into the focused field.
- `nib-ui/tests/find_scan.rs`: drives the real `step()` on a 2 MB / 40k-line
  buffer plus a 20k-match regex scan and asserts the document is fully scanned,
  the count is exact, and no single step approaches a stalled frame.

Verification (release, warm):

| measurement | result |
| --- | --- |
| find scan step, 100 MB (700 frames) | median 3.001 ms, p95 3.004 ms, max 3.046 ms |
| full count on `results/big.txt` | 1 807 890 matches, `find_done=true` |
| replace-all, 200 edits (bulk path) | 22.4 ms; undo 21.4 ms |
| whole-doc `count_matches` (sync API) | 878 ms literal / 865 ms regex |
| small-file text-ready (10 runs) | median 82.5 ms (min 78.6) — <150 ms gate |
| 100 MB text-ready (7 runs) | median 197 ms (186–405) — <1 s gate |
| steady frames after load | 4.7 ms median (bench frames are vsync/occlusion-limited) |

Known limitations (documented, not silent): matching is per-line, so a regex
cannot span a newline; replace-all is disabled past the 100k storage cap;
the bars accept appended text + backspace only (no in-bar caret/mouse
selection); find preedit is not drawn (IME commit works); the bar covers the
status line while open.

**Pending manual check** (headless): ⌘F on a large file while typing — counter
fills in without keystroke lag; ⌘↩ / ⌘⌥↩ replace; ⌘L `12:5`; Esc restores the
original selection.

## Slice 3D results (implemented)

- Save writes a synced temporary sibling, preserves the original file mode,
  then renames it over the target. External changes detected by size/mtime
  reload clean buffers on focus and require an explicit overwrite choice for
  edited buffers.
- Modified buffers up to 20 MiB get recovery snapshots after a one-second
  idle period. Startup offers newer recovery content for named files; a
  previously active untitled buffer can also be recovered. Save, explicit
  discard, and clean quit remove the active recovery file.
- The last active path, caret byte offset, and vertical scroll position are
  saved on quit and after edits; bare `nib` restores the session, while an
  explicit file argument takes precedence.
- Files with NUL in the first 8 KiB or invalid UTF-8 open as read-only
  placeholders. The File menu now offers New File, Open File, and Add Folder to
  Workspace; the selected workspace folder is persisted for the next launch.

Verification: `cargo check --workspace` passes. Manual recovery, external-edit,
permission-preservation, binary-file, and File-menu checks remain to be run on
macOS. The 20 MiB recovery cap is intentional for this version.

## Definition of done (Phase 3)

Rename-across-file entirely by keyboard (3A), find/replace on the 100 MB file
without input lag (3B), project files opened via ⌘P/palette (3C), and no data
loss across crash/external-edit (3D) — with the workspace test/clippy/bench
suite green at each slice boundary. As each slice lands, update this file with
results in the `PHASE2.md` report style.
