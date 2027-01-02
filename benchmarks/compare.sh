#!/usr/bin/env bash
# Compare two Cardinal binaries on benchmarks/vm.card using interleaved runs.
#
# Usage:
#   ./benchmarks/compare.sh <baseline-bin> <candidate-bin> [runs] [--only <filter>]
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: $0 <baseline-bin> <candidate-bin> [runs] [--only <filter>]" >&2
  exit 2
fi

BASE_BIN=$1
NEW_BIN=$2
shift 2

RUNS=3
EXTRA_ARGS=()
if [[ $# -gt 0 && $1 =~ ^[0-9]+$ ]]; then
  RUNS=$1
  shift
fi
if [[ $# -gt 0 ]]; then
  EXTRA_ARGS=("$@")
fi

BENCH="$(dirname "$0")/vm.card"

python3 - "$BASE_BIN" "$NEW_BIN" "$BENCH" "$RUNS" "${EXTRA_ARGS[@]}" <<'EOF'
import math, re, statistics, subprocess, sys

base_bin, new_bin, bench, runs_s, *extra = sys.argv[1:]
runs = int(runs_s)
line_re = re.compile(r"^(\S+)\s+[\d.]+\s+ms\s+\((\d+)\s+us\)$")

def run_once(bin_path):
    out = subprocess.check_output([bin_path, bench, *extra], text=True)
    res = {}
    for line in out.splitlines():
        m = line_re.match(line.strip())
        if m:
            res[m.group(1)] = int(m.group(2))
    return res

order = []
base_samples = {}
new_samples = {}

for _ in range(runs):
    b = run_once(base_bin)
    n = run_once(new_bin)
    if not order:
        order = list(b.keys())
    for k in order:
        base_samples.setdefault(k, []).append(b[k])
        new_samples.setdefault(k, []).append(n[k])

print(f"| {'Benchmark':<16} | {'Baseline':>10} | {'Candidate':>10} | {'Speedup':>8} | {'Delta':>8} |")
print(f"| {'-'*16} | {'-'*9}: | {'-'*9}: | {'-'*7}: | {'-'*7}: |")

ratios = []
for k in order:
    bm = statistics.median(base_samples[k])
    nm = statistics.median(new_samples[k])
    speedup = bm / nm
    delta = (nm - bm) / bm * 100.0
    ratios.append(speedup)
    print(f"| {k:<16} | {bm/1000:7.2f} ms | {nm/1000:7.2f} ms | {speedup:7.2f}x | {delta:+7.1f}% |")

geo = math.exp(sum(math.log(r) for r in ratios) / len(ratios))
print(f"\nGeometric mean speedup across {len(ratios)} benchmarks: {geo:.2f}x")
EOF
