<h1><img src="packaging/NibLogo.svg" alt="Nib" width="150"></h1>

A fast text editor for small projects, built in Rust. macOS first.

Nib combines multi-cursor editing, project search, code navigation, and a live
Markdown preview with a GPU renderer that shapes only visible lines. It supports
multiple project folders, tabs, and windows, with session restore and recovery
snapshots for unsaved work.

## Get started

Download the DMG for your Mac, open it, and drag **Nib.app** to **Applications**.
The packages are ad-hoc signed and ship without notarization. [Download Nib](https://github.com/dereknguyen269/nib-code/releases)

To build from source on macOS, install Rust with Cargo and the Xcode Command
Line Tools. Run these commands from the repository root.

```sh
# Open the sample file
cargo run --release -p nib -- results/sample.txt

# Open a project folder
cargo run --release -p nib -- path/to/project

# Resume the last session
cargo run --release -p nib
```

The standalone CLI accepts one optional file or folder path.

```sh
cargo build --release -p nib
./target/release/nib --help
```

Run `scripts/bundle-app.sh` to build `dist/Nib.app`. The app supports Finder’s
**Open With → Nib**, dragging a file onto the app icon or editor window, and
`open -a /Applications/Nib.app notes.txt`.

## Documentation

| Guide | Covers |
| --- | --- |
| [Editor guide](docs/editor.md) | Workspaces, tabs, shortcuts, search, navigation, terminal, and recovery |
| [macOS releases and updates](docs/releases.md) | App bundles, GitHub releases, and Sparkle updates |
| [macOS verification checklist](docs/macos-checks.md) | Native input, rendering, IME, and terminal checks |
| [Project review](REVIEW.md) | December 2026 review and follow-up on its findings |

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

The [CI workflow](.github/workflows/ci.yml) runs formatting, Clippy, tests, and
packaging on Apple Silicon and Intel Macs for pushes to `main`, release tags, and
manual runs on those refs. Follow the [macOS verification checklist](docs/macos-checks.md)
for rendering or input changes.

## Performance

The targets are a first frame under 50 ms, text ready under 150 ms, keystroke to
pixel under 10 ms at p95, and a 100 MB file open under one second. Phase 2
measured a 68 ms median first frame and an 80 ms median text-ready time for a
small file. See the [Phase 2 report](PHASE2.md), [Phase 3 results](PHASE3.md),
and [renderer experiment](SPIKE.md) for the recorded measurements and methods.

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
