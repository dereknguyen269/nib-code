#!/usr/bin/env python3
"""Summarize bench JSONL results: median/p95 for first_frame, interactive, frame times."""
import json, math, statistics, sys
from pathlib import Path

def pct(vals, p):
    if not vals: return float("nan")
    s = sorted(vals); k = max(0, min(len(s) - 1, math.ceil(p / 100 * len(s)) - 1))
    return s[k]

def row(name, vals):
    return f"{name:14s} n={len(vals):2d}  median={statistics.median(vals):8.3f} ms  p95={pct(vals,95):8.3f} ms  min={min(vals):8.3f} ms  max={max(vals):8.3f} ms"

for path in sys.argv[1:]:
    lines = [json.loads(l) for l in Path(path).read_text().splitlines() if l.strip()]
    if not lines: continue
    print(Path(path).stem, f"({lines[0].get('renderer')})")
    print(" ", row("first_frame", [l["first_frame_ms"] for l in lines]))
    print(" ", row("interactive", [l["interactive_ms"] for l in lines]))
    frames = [t for l in lines for t in l.get("frame_times_ms", [])]
    if frames: print(" ", row("frame_dt", frames))
    print()
