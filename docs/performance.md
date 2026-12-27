# Performance verification

Nib prioritizes responsive editing, small native packages and bounded memory
while preserving original document bytes, Unicode editing and crash recovery.

## Architecture changes

- The rope's CR/LF-aware tree indexes line offsets directly; no second
  document-sized offset array or suffix rewrite is needed for each edit.
  Grapheme navigation uses a cursor across rope chunks rather than materializing
  every grapheme in the current line.
- The renderer shapes only nearby lines; lines longer than 32 KiB use a
  bounded horizontal UTF-8 window and virtual character positions outside it.
  Long find scans run on a worker; paint visits only matches intersecting each
  visible line/window. The match cap still prevents truncated replacement.
- Launch overlaps initial file loading with GPU and font setup and presents
  chrome before waiting for the file. Idle recovery snapshots use a
  copy-on-write rope on a worker. Save, discard and path moves synchronize
  before deleting or transferring recovery files.
- Expanded file-tree refresh is limited to changed subtrees. Quick Open
  revalidates the ignored-file path set before reusing ranking metadata.
  Terminal output reuses unchanged shaped rows. Unfocused windows do not
  continuously repaint the caret.
- Undo retains an approximate 64 MiB budget per buffer; the newest undo
  transaction remains available even if it exceeds the budget. Revision IDs
  are never recycled. Change the budget via `NIB_UNDO_BUDGET_MB`.
- One language server may remain warm per window for up to 20 seconds after
  a completed request, only for the exact same approved root, language,
  canonical paths and unsaved text. Changes start a fresh server; diagnostics
  are not pooled. Resetting workspace trust or closing a window clears its
  cache. The cached source data is bounded to 4 MiB.
- Mac builds enable only Metal, WGSL and required native support in wgpu and
  strip symbols before packaging. The immutable font database and embedded
  font bytes are shared across windows, while mutable shaping caches and
  GPU surfaces remain isolated.

## Core measurements

Run on the same machine, with the same toolchain and no other builds running:

```sh
RUNS=5 scripts/bench-core.sh
```

The script builds once, runs the reproducible 100 MiB fixture, includes the
cost of editing at the beginning/middle/end, counts matches, and checks a
2 MiB physical line. Compare medians, not one number from a different machine.

## Native macOS measurements

```sh
RUNS=20 scripts/bench-nib.sh results/sample.txt
scripts/bundle-app.sh --dmg
du -sk dist/Nib.app
ls -l dist/*.dmg
```

The `text_ready_ms` field now marks the first successfully presented content
frame (previously it marked font initialization). Historical values are not
directly comparable. Measure input-to-present p95 with `NIB_PERF=1` and follow
[macOS verification](macos-checks.md); compare the actual signed DMG and
architecture-specific app payload, not a compressed CI artifact containing
both a ZIP and DMG. GPU rendering and shipping package sizes need native
macOS verification, even when cross-target type checking succeeds.

Use the same display scale, file fixture, terminal workload, and power mode
for before/after runs. Keep the app responsive while opening a large file,
searching a long line, typing Unicode, switching tabs, and printing colored
terminal output. Do not sacrifice recovery or workspace trust to meet a
benchmark target.
