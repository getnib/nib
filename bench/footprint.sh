#!/bin/sh
set -eu

ROOT="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
BIN="${NIB_BIN:-$ROOT/target/release/nib}"

if [ ! -x "$BIN" ]; then
  echo "Build release binary first: cargo build --release" >&2
  exit 1
fi

core_lines="$(awk '/^#\[cfg\(test\)\]/{exit} {c++} END{print c+0}' "$ROOT/src/main.rs")"
total_lines="$(wc -l < "$ROOT/src/main.rs" | tr -d ' ')"
src_bytes="$(wc -c < "$ROOT/src/main.rs" | tr -d ' ')"
tracked_files="$(git -C "$ROOT" ls-files | wc -l | tr -d ' ')"
bin_bytes="$(wc -c < "$BIN" | tr -d ' ')"
bin_mb="$(awk -v b="$bin_bytes" 'BEGIN { printf "%.2f", b / 1048576 }')"
direct_deps="$(awk '/^\[(.*\.)?dependencies\]/{f=1;next} /^\[/{f=0} f && /^[a-zA-Z0-9_-]+ *=/{c++} END{print c+0}' "$ROOT/Cargo.toml")"

# Median cold startup over 20 runs (ms)
cold_ms="$(python3 - "$BIN" <<'PY'
import statistics, subprocess, sys, time
bin_path = sys.argv[1]
times = []
for _ in range(20):
    t0 = time.perf_counter_ns()
    subprocess.run([bin_path, "--version"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
    times.append((time.perf_counter_ns() - t0) / 1e6)
print(f"{statistics.median(times):.2f}")
PY
)"

# Peak RSS (KB) via GNU time or BSD time
if /usr/bin/time -v "$BIN" --version >/dev/null 2>&1; then
  rss_kb="$(/usr/bin/time -v "$BIN" --version 2>&1 | awk -F: '/Maximum resident set size/ { gsub(/ /, "", $2); print $2 }')"
else
  rss_kb="$(/usr/bin/time -l "$BIN" --version 2>&1 | awk '/maximum resident set size/ { printf "%d", $1 / 1024 }')"
fi
rss_mb="$(awk -v k="${rss_kb:-0}" 'BEGIN { printf "%.2f", k / 1024 }')"

echo "nib footprint benchmark ($("$BIN" --version))"
echo "  core_lines:    $core_lines lines (src/main.rs before #[cfg(test)])"
echo "  total_lines:   $total_lines lines ($src_bytes bytes, including tests)"
echo "  direct_deps:   $direct_deps crates"
echo "  tracked_files: $tracked_files"
echo "  binary_size:   ${bin_mb} MB ($bin_bytes bytes)"
echo "  cold_start_ms: ${cold_ms} ms (median of 20)"
echo "  peak_rss:      ${rss_mb} MB (${rss_kb:-0} KB)"
