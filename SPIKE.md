# Phase 0 experiment — renderer decision

Historical comparison of the two prototype renderers. See the [Phase 2
report](PHASE2.md) for the first editor measurements and the [macOS
checklist](docs/macos-checks.md) for current verification.

Machine: MacBook Pro (Apple arm64), macOS 14.5, release builds (LTO, codegen-units=1).
Method: `scripts/bench.sh` (RUNS=10), `NIB_BENCH_FRAMES=3` (self-exit after 3 frames).
Raw data: `results/*.jsonl`, per-run stage logs in `results/*-run*.log` (gitignored).
**First run of each binary is a cold-cache outlier and inflates p95** (wgpu run 1: 364 ms);
medians below are the warm numbers.

## Cold start (warm, median of 10)

| | egui + glow | winit + wgpu + cosmic-text (glyphon) |
|---|---|---|
| launch → first frame | **102 ms** (min 98) | **98 ms** (min 93) |
| launch → interactive | 102 ms (= first update; egui has no focus hook here) | **116 ms** (window `Focused` event, ~19 ms after first frame) |

Neither hits 50 ms with text on screen. Stage breakdown (median deltas):

- **wgpu path:** event loop + window ≈ 36 ms → adapter/device ≈ 3 ms → `FontSystem::new()` (system font scan) ≈ 12 ms median but **10–144 ms across all runs/machines states** → sample shaping ≈ 3 ms → first present ≈ 10 ms.
- **egui path:** `run_native` → app created ≈ 76 ms (GL context + egui init) → first update ≈ 27 ms.

### Proposed Phase 2 budgets

50 ms *interactive with text* is not achievable with either stack on this machine as-is.
Two-stage startup can still honestly claim <50 ms to *first frame*:

1. Create window + GPU device, present an empty/chrome frame immediately (~40 ms by the wgpu stage numbers).
2. Load fonts + build text renderer, then show text (~100 ms total).

Proposed Phase-2 gates: launch→first frame **<50 ms median**; launch→text-interactive **<150 ms median, <250 ms p95 warm**. Treat the original "under 50 ms cold start" as satisfied only in the first-frame sense, and say so in the README so the claim stays honest.

Mitigation to verify first in Phase 2: replace `FontSystem::new()` (system scan, high variance) with **embedded fonts** (`new_with_fonts` + load_font_data for a mono font + fallback for emoji/Vietnamese). Embedding removes the most variable stage. Re-measure before locking the <150 ms number.

## Keystroke → pixel

Not directly measured by this spike (immediate-repaint frame times are polluted by a suspicious ~50 ms every-second-frame pattern in **both** apps — likely compositor/vsync, not app work). Phase 2 must instrument input-timestamp → present inside the app.

What *was* measured — cosmic-text shaping cost (`shaping-bench`):

| Operation | Time |
|---|---|
| Shape sample corpus (4 lines incl. emoji fallback discovery) | 2.6 ms |
| Shape 1k lines (whole buffer) | 189 ms |
| Shape 10k lines (whole buffer) | 1803 ms |
| Shape 10k buffer, viewport-only via `shape_until_scroll` | 18.9 ms (includes `set_text` over all 10k lines — a real editor won't do this) |
| Re-shape **one** edited line, warm | **0.14 ms/line** |

Conclusion: whole-document shaping is ~0.18 ms/line linear — shaping a 10k-line file on open would take ~2 s. The editor must shape **only visible lines, cached per line, invalidating only edited lines**, using its own line splitting from the rope (not one cosmic `Buffer` per document). With that design the per-keystroke shaping cost (~0.14 ms) is far inside the 10 ms budget.

## Prototype IME and shaping checks

Both spikes display the same corpus (Vietnamese precomposed + combining acute, 👨‍👩‍👧‍👦 ZWJ, 👋🏽, 🇻🇳, Hebrew/Arabic bidi, ligatures, tabs) and accept typed input. Automated screenshot verification was not possible in this session (window not capturable headlessly), and Telex/VNI needs a human at the keyboard. **Before Phase 2 locks the renderer**, run each spike interactively (`cargo run --release --manifest-path spikes/<x>/Cargo.toml`), enable the macOS Vietnamese input source, and check:

- [ ] Telex: `tieengs vieejt` commits as `tiếng việt`; VNI equivalent. Preedit/composition visible while composing; no doubled or lost characters on commit. (wgpu spike logs `ime_preedit` / `ime_commit` marks to stderr.)
- [ ] Vietnamese diacritics render correctly (not tofu / wrong tone marks) in both.
- [ ] Emoji: ZWJ family = single glyph, skin tone, flag; or tofu/mono fallback — record which.
- [ ] Bidi line reads in correct visual order.
- [ ] Tabs align columns; long collection of combining marks positions the cursor correctly.

Known asymmetries going in: egui's `TextEdit` gives IME/cursor/selection for free but its font atlas is fractional-grayscale (colour emoji likely poor); the wgpu spike renders IME preedit on its own line as a placeholder — a real editor must render marked text inline with underline, which is Phase-2 work in `nib-ui` either way.

## Decision

**Go with winit + wgpu + cosmic-text (glyphon) directly; do not build on egui first.**

- Cold start is a tie (98 vs 102 ms), so egui's main hoped-for advantage doesn't exist on this machine.
- Text rendering for an editor (per-line cached shaping, selection/cursor geometry, IME marked text, colour emoji) must be built on cosmic-text eventually; egui-first would pay that cost twice.
- wgpu stage costs are individually attackable (deferred/embedded fonts); egui's 76 ms creation block is opaque.
- Fallback trigger: if the manual IME check shows winit's macOS IME events are broken (lost commits, no preedit), switch the decision to egui/glow for v0.1 and revisit.

## Implications carried into Phase 1 (core)

1. `nib-core` owns line indexing + grapheme segmentation; shaping lives in `nib-ui` per visible line.
2. Font loading is async/deferred and embedded — never `FontSystem::new()` system scan on the startup path.
3. Bench harness (`NIB_BENCH_FRAMES`, stage marks, `scripts/bench.sh`) carries over: every phase re-runs launch + shaping numbers.
