# Repository Guidelines

## Project Structure

- `nib/src/main.rs` is the CLI entry point. It passes an optional file or folder path to the editor.
- `nib-core/src/` contains the UI-independent text buffer, selections, search, and undo history.
- `nib-ui/src/` handles rendering, input, and workspace behavior. Embedded fonts live in `nib-ui/assets/fonts/`.
- `scripts/` contains benchmark and packaging tools. `packaging/` holds macOS bundle assets, and `results/` contains benchmark inputs and measurements. Renderer experiments under `spikes/` build separately from the main workspace.

## Build, Test, and Development

Run these commands from the repository root.

- `cargo run --release -p nib -- results/sample.txt` opens the sample file in the editor.
- `cargo build --release -p nib` builds `target/release/nib`.
- `cargo test --workspace` runs the workspace tests. Use `cargo test -p nib-core` for core-only changes.
- `cargo fmt --all -- --check` checks formatting. `cargo clippy --workspace --all-targets` runs lint checks.
- `scripts/bundle-app.sh` builds the macOS app at `dist/Nib.app`. Use `scripts/bench-nib.sh results/sample.txt` to measure launch performance.

## Coding Style

Use Rust 2021 and format with `cargo fmt --all`. Use four-space indentation, `snake_case` for modules and functions, and `UpperCamelCase` for types. Keep editing transforms in `nib-core` and group each user-visible edit into one undo operation. Keep whole-document scans and shaping off the input path.

## Testing

Keep unit tests beside the implementation in `#[cfg(test)]` modules. Use
descriptive names such as `regex_find_steps_are_bounded_too`. Extend the
Proptest model in `nib-core/tests/property.rs` when changing buffer or undo
invariants. See `nib-ui/tests/find_scan.rs` for incremental search tests.
For rendering or input changes, follow the
[macOS verification checklist](docs/macos-checks.md).

## Commits and Pull Requests

Use short, imperative commit subjects such as `Preserve caret column across short lines`. In the PR, describe the behavior change, link related issues when available, and report automated and manual checks. Include screenshots for visible changes and benchmark results for performance-sensitive changes.
