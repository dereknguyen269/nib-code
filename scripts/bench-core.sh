#!/usr/bin/env bash
# Reproducible core benchmark. Build once, then benchmark on an otherwise idle machine.
set -euo pipefail
cd "$(dirname "$0")/.."
runs="${RUNS:-5}"
out="${OUT:-results/core-perf-new.jsonl}"
cargo build --locked --release -p nib-core --example perf
mkdir -p "$(dirname "$out")"
: > "$out"
for ((i=0; i<runs; i++)); do
  "${CARGO_TARGET_DIR:-target}/release/examples/perf" | tee /dev/stderr | grep '^{' >> "$out"
done
python3 - "$out" <<'PY'
import json, statistics, sys
rows = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
for metric in rows[0]:
    if metric.endswith("_ms"):
        values = [r[metric] for r in rows]
        print(f"{metric:28s} median={statistics.median(values):10.3f} ms min={min(values):10.3f} max={max(values):10.3f}")
PY
