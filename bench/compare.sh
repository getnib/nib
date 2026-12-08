#!/bin/sh
set -eu

ROOT="$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)"
BIN="${NIB_BIN:-$ROOT/target/release/nib}"

if [ ! -x "$BIN" ]; then
  echo "Build release binary first: cargo build --release" >&2
  exit 1
fi

python3 - "$BIN" <<'PY'
import os, shutil, statistics, subprocess, sys, time

bin_path = sys.argv[1]
candidates = [
    ("nib (--version)", [bin_path, "--version"]),
    ("/bin/sh (-c '')", ["/bin/sh", "-c", ""]),
]
if shutil.which("python3"):
    candidates.append(("python3 (-c '')", [shutil.which("python3"), "-c", ""]))
if shutil.which("node"):
    candidates.append(("node (-e '')", [shutil.which("node"), "-e", ""]))

time_cmd = "/usr/bin/time" if os.path.exists("/usr/bin/time") else None

def measure_rss_mb(cmd):
    if not time_cmd:
        return None
    for flag, key, div in (("-v", "Maximum resident set size", 1024.0), ("-l", "maximum resident set size", 1048576.0)):
        p = subprocess.run([time_cmd, flag, *cmd], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        if p.returncode == 0 and key in p.stderr:
            for line in p.stderr.splitlines():
                if key in line:
                    val = line.split(":")[-1].strip().split()[0]
                    try:
                        return float(val) / div
                    except ValueError:
                        pass
    return None

print(f"{'Runtime':<20} {'Median Cold Start':>18} {'Peak RSS':>12}")
print("-" * 54)
for label, cmd in candidates:
    times = []
    for _ in range(20):
        t0 = time.perf_counter_ns()
        subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        times.append((time.perf_counter_ns() - t0) / 1e6)
    med_ms = statistics.median(times)
    rss = measure_rss_mb(cmd)
    rss_s = f"{rss:.2f} MB" if rss is not None else "n/a"
    print(f"{label:<20} {med_ms:>14.2f} ms {rss_s:>12}")
PY
