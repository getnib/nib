#!/usr/bin/env python3
"""Reproducible context-compaction benchmark across 3 public coding tasks.

Compares three strategies using the real `nib` binary:
  1. baseline:        no compaction (context_window=200000)
  2. auto-elide-75pct: nib's built-in 75%-window stale-output elision (elide_old)
  3. model-edited:    model prunes bulky outputs from .nib/agents/main/transcript.json

Default `--mode mock` runs against a local $0 OpenAI-compatible mock server.
Use `--mode live` with NIB_MODEL and OPENAI_API_KEY / ANTHROPIC_API_KEY / NIB_API_BASE.
"""

import argparse
import http.server
import json
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time

TASKS = {
    "semver-fix": {
        "buggy_file": "semver.py",
        "buggy_code": (
            "def parse(version: str):\n"
            "    core, *pre = version.lstrip('v').split('-', 1)\n"
            "    parts = [int(x) for x in core.split('.')]\n"
            "    while len(parts) < 3:\n"
            "        parts.append(0)\n"
            "    return tuple(parts[:3]), (pre[0].split('.') if pre else [])\n\n"
            "def compare(a: str, b: str) -> int:\n"
            "    pa, pre_a = parse(a)\n"
            "    pb, pre_b = parse(b)\n"
            "    if pa != pb:\n"
            "        return -1 if pa < pb else 1\n"
            "    if pre_a == pre_b:\n"
            "        return 0\n"
            "    return -1 if pre_a < pre_b else 1\n"
        ),
        "fixed_code": (
            "def parse(version: str):\n"
            "    core, *pre = version.lstrip('v').split('-', 1)\n"
            "    parts = [int(x) for x in core.split('.')]\n"
            "    while len(parts) < 3:\n"
            "        parts.append(0)\n"
            "    return tuple(parts[:3]), (pre[0].split('.') if pre else [])\n\n"
            "def _key(p: str):\n"
            "    return (0, int(p)) if p.isdigit() else (1, p)\n\n"
            "def compare(a: str, b: str) -> int:\n"
            "    pa, pre_a = parse(a)\n"
            "    pb, pre_b = parse(b)\n"
            "    if pa != pb:\n"
            "        return -1 if pa < pb else 1\n"
            "    if pre_a == pre_b:\n"
            "        return 0\n"
            "    if not pre_a:\n"
            "        return 1\n"
            "    if not pre_b:\n"
            "        return -1\n"
            "    for x, y in zip(pre_a, pre_b):\n"
            "        kx, ky = _key(x), _key(y)\n"
            "        if kx != ky:\n"
            "            return -1 if kx < ky else 1\n"
            "    return -1 if len(pre_a) < len(pre_b) else 1\n"
        ),
        "test_code": (
            "import unittest\n"
            "from semver import compare\n\n"
            "class TestSemver(unittest.TestCase):\n"
            "    def test_order(self):\n"
            "        self.assertEqual(compare('1.2.3', '1.2.4'), -1)\n"
            "        self.assertEqual(compare('1.0.0-alpha', '1.0.0'), -1)\n"
            "        self.assertEqual(compare('1.0.0', '1.0.0-alpha'), 1)\n"
            "        self.assertEqual(compare('1.0.0-2', '1.0.0-10'), -1)\n"
            "        self.assertEqual(compare('1.0.0-1', '1.0.0-alpha'), -1)\n\n"
            "if __name__ == '__main__':\n"
            "    unittest.main()\n"
        ),
        "goal": "Fix semver.py so all unit tests pass (`python3 -m unittest -v`). Inspect build.log first for context.",
    },
    "csv-rollup": {
        "buggy_file": "rollup.py",
        "buggy_code": (
            "def sum_by_region(csv_text: str) -> dict[str, int]:\n"
            "    totals = {}\n"
            "    for line in csv_text.splitlines():\n"
            "        region, val = line.split(',')\n"
            "        totals[region] = totals.get(region, 0) + int(val)\n"
            "    return totals\n"
        ),
        "fixed_code": (
            "def sum_by_region(csv_text: str) -> dict[str, int]:\n"
            "    totals: dict[str, int] = {}\n"
            "    for raw in csv_text.splitlines():\n"
            "        line = raw.strip()\n"
            "        if not line or line.startswith('#') or line.lower().startswith('region,'):\n"
            "            continue\n"
            "        parts = [p.strip() for p in line.split(',')]\n"
            "        if len(parts) != 2:\n"
            "            continue\n"
            "        try:\n"
            "            amt = int(parts[1])\n"
            "        except ValueError:\n"
            "            continue\n"
            "        totals[parts[0]] = totals.get(parts[0], 0) + amt\n"
            "    return totals\n"
        ),
        "test_code": (
            "import unittest\n"
            "from rollup import sum_by_region\n\n"
            "class TestRollup(unittest.TestCase):\n"
            "    def test_rollup(self):\n"
            "        data = '# header note\\nregion,amount\\n\\nwest, 10\\neast,5\\nwest,15\\nbad_row\\neast,NaN\\n'\n"
            "        self.assertEqual(sum_by_region(data), {'west': 25, 'east': 5})\n\n"
            "if __name__ == '__main__':\n"
            "    unittest.main()\n"
        ),
        "goal": "Fix rollup.py so all unit tests pass (`python3 -m unittest -v`). Inspect build.log first for context.",
    },
    "log-filter": {
        "buggy_file": "logstats.py",
        "buggy_code": (
            "def top_errors(text: str, limit: int = 2) -> list[tuple[str, int]]:\n"
            "    counts = {}\n"
            "    for line in text.splitlines():\n"
            "        code = line.split()[1]\n"
            "        counts[code] = counts.get(code, 0) + 1\n"
            "    return list(counts.items())[:limit]\n"
        ),
        "fixed_code": (
            "def top_errors(text: str, limit: int = 2) -> list[tuple[str, int]]:\n"
            "    counts: dict[str, int] = {}\n"
            "    for raw in text.splitlines():\n"
            "        parts = raw.split()\n"
            "        if len(parts) < 3 or parts[0] != '[ERROR]':\n"
            "            continue\n"
            "        code = parts[2]\n"
            "        counts[code] = counts.get(code, 0) + 1\n"
            "    return sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[:limit]\n"
        ),
        "test_code": (
            "import unittest\n"
            "from logstats import top_errors\n\n"
            "class TestLogStats(unittest.TestCase):\n"
            "    def test_top_errors(self):\n"
            "        sample = (\n"
            "            '[INFO] 10:00 OK\\n'\n"
            "            '[ERROR] 10:01 E_TIMEOUT db\\n'\n"
            "            '[ERROR] 10:02 E_CONN cache\\n'\n"
            "            '[ERROR] 10:03 E_TIMEOUT api\\n'\n"
            "            '[WARN] 10:04 slow\\n'\n"
            "            '[ERROR] 10:05 E_AUTH token\\n'\n"
            "            '[ERROR] 10:06 E_CONN edge\\n'\n"
            "        )\n"
            "        self.assertEqual(top_errors(sample, 2), [('E_CONN', 2), ('E_TIMEOUT', 2)])\n\n"
            "if __name__ == '__main__':\n"
            "    unittest.main()\n"
        ),
        "goal": "Fix logstats.py so all unit tests pass (`python3 -m unittest -v`). Inspect build.log first for context.",
    },
}


def build_mock_turns(task: dict, strategy: str) -> list[tuple[str, str]]:
    """Return deterministic multi-turn bash commands so all 3 strategies exercise real nib loops."""
    prune_cmd = (
        "python3 -c 'import json,pathlib; "
        "p=pathlib.Path(\".nib/agents/main/transcript.json\"); "
        "d=json.loads(p.read_text()); "
        "pruned=[d[0], d[1], d[-1]]; "
        "p.write_text(json.dumps(pruned, indent=2)); "
        "print(f\"pruned {len(d)} -> {len(pruned)}\")'"
    )
    f = task["buggy_file"]
    fix_cmd = f"cat <<'EOF' > {f}\n{task['fixed_code']}EOF"
    turns = [
        ("python3 -m unittest -v", "Running initial unit tests."),
        ("cat build.log", "Inspecting build.log."),
        (prune_cmd if strategy == "model-edited" else "ls -la", "Managing context or workspace check."),
        (f"head -n 20 {f}", f"Reading {f}."),
        ("python3 --version", "Checking Python version."),
        (fix_cmd, f"Updating {f}."),
        ("python3 -m unittest -v", "Verifying unit tests after edit."),
        ("wc -l *.py", "Checking line counts."),
        ("python3 -m unittest -v", "Final test verification."),
    ]
    return turns


def make_handler(turns: list[tuple[str, str]], req_log: list[dict]):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            return

        def do_POST(self):
            n = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(n).decode("utf-8"))
            idx = len(req_log)
            req_log.append({"turn": idx + 1, "messages": len(body.get("messages", [])), "bytes": n})
            prompt_tok = max(120, n // 4)
            if idx < len(turns):
                cmd, thought = turns[idx]
                comp_tok = 48
                resp = {
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": thought,
                            "tool_calls": [{
                                "id": f"call_{idx + 1}",
                                "type": "function",
                                "function": {"name": "bash", "arguments": json.dumps({"command": cmd})},
                            }],
                        },
                    }],
                    "usage": {"prompt_tokens": prompt_tok, "completion_tokens": comp_tok},
                }
            else:
                comp_tok = 28
                resp = {
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": "All tests pass."},
                    }],
                    "usage": {"prompt_tokens": prompt_tok, "completion_tokens": comp_tok},
                }
            raw = json.dumps(resp).encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

    return Handler


def find_nib_bin(explicit: str | None) -> str:
    if explicit:
        return str(pathlib.Path(explicit).resolve())
    if os.environ.get("NIB_BIN"):
        return str(pathlib.Path(os.environ["NIB_BIN"]).resolve())
    local = pathlib.Path(__file__).resolve().parent.parent / "target/release/nib"
    if local.is_file():
        return str(local)
    which = shutil.which("nib")
    if which:
        return which
    raise FileNotFoundError("Build nib first (`cargo build --release`) or pass --nib-bin")


def setup_workspace(root: pathlib.Path, task: dict) -> None:
    (root / task["buggy_file"]).write_text(task["buggy_code"], encoding="utf-8")
    (root / f"test_{task['buggy_file']}").write_text(task["test_code"], encoding="utf-8")
    noisy = "\n".join(f"[build-step {i:04d}] ok: cached artifact chunk_{i % 31}" for i in range(420)) + "\n"
    (root / "build.log").write_text(noisy, encoding="utf-8")


def run_task(nib_bin: str, name: str, task: dict, strategy: str, mode: str, window_auto: int) -> dict:
    with tempfile.TemporaryDirectory(prefix=f"nib-bench-{name}-{strategy}-") as td:
        root = pathlib.Path(td)
        setup_workspace(root, task)

        ctx_win = window_auto if strategy == "auto-elide-75pct" else 200000
        env = os.environ.copy()
        env["NIB_QUIET"] = "1"
        req_log: list[dict] = []
        srv = None
        if mode == "mock":
            srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), make_handler(build_mock_turns(task, strategy), req_log))
            t = threading.Thread(target=srv.serve_forever, daemon=True)
            t.start()
            port = srv.server_address[1]
            env["NIB_API_BASE"] = f"http://127.0.0.1:{port}/v1"
            env["NIB_API_KEY"] = "mock-key"
            env["NIB_MODEL"] = "mock-compaction"
            env["NIB_API_FORMAT"] = "openai"
        else:
            if not env.get("NIB_MODEL"):
                raise RuntimeError("--mode live requires NIB_MODEL to be set")

        subprocess.run([nib_bin, "init"], cwd=root, env=env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if mode == "live" and strategy == "baseline":
            (root / ".nib/prompt.md").write_text(
                "You are an agent running in nib. Tool: bash(command, timeout_s?, background?). "
                "Do NOT edit transcript.json. Solve the goal and reply when tests pass.",
                encoding="utf-8",
            )

        t0 = time.perf_counter()
        try:
            proc = subprocess.run(
                [nib_bin, "run", task["goal"], f"context_window={ctx_win}", "max_turns=25", "output_max_chars=30000"],
                cwd=root,
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                text=True,
                timeout=120,
            )
        finally:
            if srv is not None:
                srv.shutdown()
                srv.server_close()
        wall_s = time.perf_counter() - t0

        meta_path = root / ".nib/agents/main/meta.json"
        if not meta_path.is_file():
            raise RuntimeError(f"nib exited {proc.returncode} without meta.json: {proc.stderr.strip()}")
        grade = subprocess.run(
            [sys.executable, "-m", "unittest", "discover", "-s", ".", "-p", "test_*.py"],
            cwd=root,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        passed = grade.returncode == 0 and proc.returncode == 0
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        events = [json.loads(ln) for ln in (root / ".nib/agents/main/events.jsonl").read_text(encoding="utf-8").splitlines() if ln.strip()]
        elided = sum(1 for e in events if e.get("kind") == "elided")
        edited = sum(1 for e in events if e.get("kind") == "transcript_edited")
        total_http_bytes = sum(r["bytes"] for r in req_log)
        return {
            "task": name,
            "strategy": strategy,
            "passed": passed,
            "turns": int(meta.get("turn", 0)),
            "tok_in": int(meta.get("tok_in", 0)),
            "tok_out": int(meta.get("tok_out", 0)),
            "http_bytes": total_http_bytes,
            "elided_events": elided,
            "edited_events": edited,
            "wall_s": round(wall_s, 3),
        }


def main() -> int:
    ap = argparse.ArgumentParser(description="Benchmark nib context-compaction strategies across coding tasks")
    ap.add_argument("--mode", choices=["mock", "live"], default="mock", help="mock ($0 local server) or live (real API)")
    ap.add_argument("--nib-bin", help="Path to nib binary")
    ap.add_argument("--auto-window", type=int, default=4000, help="context_window for auto-elide-75pct strategy")
    ap.add_argument("--json", dest="json_out", help="Optional path to save full JSON report")
    args = ap.parse_args()

    nib_bin = find_nib_bin(args.nib_bin)
    strategies = ["baseline", "auto-elide-75pct", "model-edited"]
    rows = []
    for strat in strategies:
        for task_name, task in TASKS.items():
            rows.append(run_task(nib_bin, task_name, task, strat, args.mode, args.auto_window))

    summary = []
    base_tok = None
    for strat in strategies:
        sub = [r for r in rows if r["strategy"] == strat]
        tot_tok = sum(r["tok_in"] + r["tok_out"] for r in sub)
        if base_tok is None:
            base_tok = tot_tok or 1
        delta_pct = 100.0 * (tot_tok - base_tok) / base_tok
        summary.append({
            "strategy": strat,
            "pass": f"{sum(1 for r in sub if r['passed'])}/{len(sub)}",
            "tok_total": tot_tok,
            "vs_baseline_pct": round(delta_pct, 1),
            "http_bytes": sum(r["http_bytes"] for r in sub),
            "elided": sum(r["elided_events"] for r in sub),
            "transcript_edited": sum(r["edited_events"] for r in sub),
            "median_wall_s": round(statistics.median(r["wall_s"] for r in sub), 3),
        })

    print(f"nib compaction benchmark (mode={args.mode}, tasks={len(TASKS)}, auto_window={args.auto_window})")
    print("| Strategy | Pass | Total Tokens | vs Baseline | Total HTTP Bytes | Elided | Edited | Median Wall |")
    print("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for s in summary:
        print(
            f"| {s['strategy']} | {s['pass']} | {s['tok_total']:,} | {s['vs_baseline_pct']:+.1f}% | "
            f"{s['http_bytes']:,} | {s['elided']} | {s['transcript_edited']} | {s['median_wall_s']:.2f}s |"
        )

    if args.json_out:
        pathlib.Path(args.json_out).write_text(
            json.dumps({"mode": args.mode, "summary": summary, "runs": rows}, indent=2) + "\n",
            encoding="utf-8",
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
