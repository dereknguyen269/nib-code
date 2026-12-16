#!/usr/bin/env bash
# Phase-0 renderer spike benchmark (macOS). Usage: RUNS=10 scripts/bench.sh
set -euo pipefail
cd "$(dirname "$0")/.."
RUNS="${RUNS:-10}"
FRAMES="${FRAMES:-3}"
mkdir -p results

echo "== building release =="
cargo build --release --manifest-path spikes/egui-spike/Cargo.toml 2>&1 | tail -1
cargo build --release --manifest-path spikes/wgpu-spike/Cargo.toml 2>&1 | tail -1

echo "== egui/glow x$RUNS =="
: > results/egui.jsonl
for i in $(seq 1 "$RUNS"); do
  NIB_BENCH_FRAMES="$FRAMES" ./spikes/egui-spike/target/release/egui-spike 2>results/egui-run$i.log >>results/egui.jsonl
done

echo "== wgpu+cosmic-text x$RUNS =="
: > results/wgpu.jsonl
for i in $(seq 1 "$RUNS"); do
  NIB_BENCH_FRAMES="$FRAMES" ./spikes/wgpu-spike/target/release/wgpu-spike 2>results/wgpu-run$i.log >>results/wgpu.jsonl
done

echo "== cosmic-text shaping (CPU) =="
./spikes/wgpu-spike/target/release/shaping-bench 2>results/shaping.log | tee results/shaping.json

echo
python3 scripts/summarize.py results/egui.jsonl results/wgpu.jsonl
