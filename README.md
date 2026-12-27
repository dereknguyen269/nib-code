<h1><img src="packaging/NibLogo.svg" alt="Nib" width="150"></h1>

A fast text editor for small projects, built in Rust. macOS first.

Nib combines multi-cursor editing, project search, code navigation, and a live
Markdown preview with a GPU renderer that shapes only visible lines. It supports
multiple project folders, tabs, and windows, with session restore and recovery
snapshots for unsaved work.

## Features

- **Editing** — multi-cursor and column selection, bracket matching and
  auto-close, line comments, `.editorconfig` indentation, and one undo
  operation per user-visible edit.
- **Search** — incremental find and replace in a file, quick open by filename,
  ignore-aware find and replace across the workspace, and a command palette.
- **Code navigation** — syntax highlighting for common languages, go to
  definition, Find References, Show Completions, Rename Symbol, diagnostics,
  and formatting via installed language tools (gopls, rust-analyzer, Ruby LSP,
  and the TypeScript server), with per-window project trust.
- **Workspace** — multiple project folders per window, Git branch in the
  header, a gutter showing changes against HEAD, and a file tree with
  rename, move, and delete.
- **Built-in terminal** — multiple login-shell sessions with ANSI colors,
  tab completion, history, and 5,000 lines of scrollback.
- **Markdown preview** — a live preview beside the source on macOS, with remote
  images disabled by default.

## Get started

Download the DMG for your Mac from [GitHub Releases](https://github.com/dereknguyen269/nib-code/releases)
when a release is available. Open it and drag **Nib.app** to **Applications**.
If no release has been published, use the source build instructions below or
download packages from a successful [GitHub Actions run](https://github.com/dereknguyen269/nib-code/actions)
(GitHub sign-in may be required). The standard packages are ad-hoc signed and
ship without notarization.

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
| [Security policy](SECURITY.md) | Report security vulnerabilities privately |
| [Third-party notices](THIRD_PARTY_NOTICES.md) | Bundled fonts and framework notices |
| [macOS verification checklist](docs/macos-checks.md) | Native input, rendering, IME, and terminal checks |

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
RUNS=5 scripts/bench-core.sh
```

The [CI workflow](.github/workflows/ci.yml) runs formatting, Clippy, tests, and
packaging on Apple Silicon and Intel Macs for pushes to `main`, release tags, and
manual runs on those refs. A separate main-branch job exercises installed Go,
Rust, Ruby, and TypeScript language tools. Follow the [macOS verification checklist](docs/macos-checks.md)
for rendering or input changes. See [AGENTS.md](AGENTS.md) for coding style and
testing conventions.

## Performance

The targets are a first frame under 50 ms, text ready under 150 ms, keystroke to
pixel under 10 ms at p95, and a 100 MB file open under one second. Benchmark
inputs and recorded measurements live in `results/`. See [the performance guide](docs/performance.md) for current measurements and verification steps.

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
