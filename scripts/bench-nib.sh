#!/usr/bin/env bash
# nib editor launch bench (macOS). Usage: RUNS=10 scripts/bench-nib.sh [file]
set -euo pipefail
cd "$(dirname "$0")/.."
RUNS="${RUNS:-10}"
FRAMES="${FRAMES:-3}"
FILE="${1:-results/sample.txt}"
mkdir -p results

cargo build --release -p nib 2>&1 | tail -1
out="results/nib-$(basename "$FILE" .txt).jsonl"
: > "$out"
for i in $(seq 1 "$RUNS"); do
  NIB_BENCH_FRAMES="$FRAMES" ./target/release/nib "$FILE" 2>"results/nib-run$i.log" >>"$out"
done
python3 scripts/summarize.py "$out"
python3 - "$out" <<'PY'
import json, statistics, sys
rows = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
vals = [r["text_ready_ms"] for r in rows if "text_ready_ms" in r]
if vals:
    print(f"text_ready          n={len(vals):2d}  median={statistics.median(vals):8.3f} ms  min={min(vals):8.3f} ms  max={max(vals):8.3f} ms")
PY
