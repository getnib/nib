#!/usr/bin/env python3
"""Reproduce a deterministic, zero-API-key self-compacting nib trace locally.

Starts a local mock OpenAI-compatible HTTP server, runs the real `nib` binary
inside a temporary Python project with failing tests and a 25 KB build log,
and records real bash execution + synchronous `transcript.json` editing.
"""
import argparse
import http.server
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading

SEMVER_BUGGY = """def parse(version: str):
    core, *pre = version.lstrip("v").split("-", 1)
    parts = [int(x) for x in core.split(".")]
    while len(parts) < 3:
        parts.append(0)
    pre_parts = pre[0].split(".") if pre else []
    return tuple(parts[:3]), pre_parts


def compare(a: str, b: str) -> int:
    (ma, mi_a, pa), pre_a = parse(a)
    (mb, mi_b, pb), pre_b = parse(b)
    if (ma, mi_a, pa) != (mb, mi_b, pb):
        return -1 if (ma, mi_a, pa) < (mb, mi_b, pb) else 1
    if pre_a == pre_b:
        return 0
    return -1 if pre_a < pre_b else 1
"""

SEMVER_FIXED = """def parse(version: str):
    core, *pre = version.lstrip("v").split("-", 1)
    parts = [int(x) for x in core.split(".")]
    while len(parts) < 3:
        parts.append(0)
    pre_parts = pre[0].split(".") if pre else []
    return tuple(parts[:3]), pre_parts


def _key(part: str):
    return (0, int(part)) if part.isdigit() else (1, part)


def compare(a: str, b: str) -> int:
    (ma, mi_a, pa), pre_a = parse(a)
    (mb, mi_b, pb), pre_b = parse(b)
    if (ma, mi_a, pa) != (mb, mi_b, pb):
        return -1 if (ma, mi_a, pa) < (mb, mi_b, pb) else 1
    if pre_a == pre_b:
        return 0
    if not pre_a:
        return 1
    if not pre_b:
        return -1
    for x, y in zip(pre_a, pre_b):
        kx, ky = _key(x), _key(y)
        if kx != ky:
            return -1 if kx < ky else 1
    return -1 if len(pre_a) < len(pre_b) else 1
"""

TEST_SEMVER = """import unittest
from semver import compare


class TestSemver(unittest.TestCase):
    def test_basic_order(self):
        self.assertEqual(compare("1.2.3", "1.2.4"), -1)
        self.assertEqual(compare("2.0.0", "1.9.9"), 1)

    def test_equality(self):
        self.assertEqual(compare("1.0.0", "1.0.0"), 0)

    def test_prerelease_before_release(self):
        self.assertEqual(compare("1.0.0-alpha", "1.0.0"), -1)
        self.assertEqual(compare("1.0.0", "1.0.0-alpha"), 1)

    def test_numeric_prerelease_order(self):
        self.assertEqual(compare("1.0.0-2", "1.0.0-10"), -1)
        self.assertEqual(compare("1.0.0-10", "1.0.0-2"), 1)

    def test_mixed_prerelease(self):
        self.assertEqual(compare("1.0.0-1", "1.0.0-alpha"), -1)


if __name__ == "__main__":
    unittest.main()
"""


def make_scripted_turns():
    compact_cmd = (
        "python3 -c 'import json,pathlib; "
        "p=pathlib.Path(\".nib/agents/main/transcript.json\"); "
        "d=json.loads(p.read_text()); "
        "pruned=[d[0], d[1], d[-1]]; "
        "p.write_text(json.dumps(pruned, indent=2)); "
        "print(f\"pruned {len(d)} -> {len(pruned)} messages\")'"
    )
    fix_cmd = f"cat <<'EOF' > semver.py\n{SEMVER_FIXED}EOF\npython3 -m unittest -v"
    return [
        (
            "bash",
            {"command": "python3 -m unittest -v"},
            "Running tests first to see what fails.",
        ),
        (
            "bash",
            {"command": "cat build.log"},
            "Checking build.log for environment notes.",
        ),
        (
            "bash",
            {"command": compact_cmd},
            "Pruned noisy build.log from transcript.json before patching.",
        ),
        (
            "bash",
            {"command": fix_cmd},
            "Applying SemVer prerelease fixes and re-running tests.",
        ),
    ]


class MockHandler(http.server.BaseHTTPRequestHandler):
    requests_seen = []
    turns = make_scripted_turns()

    def log_message(self, format, *args):
        return

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n).decode())
        idx = len(self.requests_seen)
        self.requests_seen.append(
            {
                "turn_req": idx + 1,
                "messages_count": len(body.get("messages", [])),
                "payload_bytes": n,
            }
        )
        prompt_tok = max(120, n // 4)
        if idx < len(self.turns):
            name, args, thought = self.turns[idx]
            resp = {
                "choices": [
                    {
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": thought,
                            "tool_calls": [
                                {
                                    "id": f"call_{idx + 1}",
                                    "type": "function",
                                    "function": {
                                        "name": name,
                                        "arguments": json.dumps(args),
                                    },
                                }
                            ],
                        },
                    }
                ],
                "usage": {"prompt_tokens": prompt_tok, "completion_tokens": 48},
            }
        else:
            resp = {
                "choices": [
                    {
                        "finish_reason": "stop",
                        "message": {
                            "role": "assistant",
                            "content": (
                                "Fixed both prerelease ordering bugs in semver.py "
                                "(prerelease < release and numeric segment comparison), "
                                "pruned build.log from transcript.json, and verified "
                                "all 5 unit tests pass."
                            ),
                        },
                    }
                ],
                "usage": {"prompt_tokens": prompt_tok, "completion_tokens": 36},
            }
        raw = json.dumps(resp).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", help="Optional directory to save sanitized trace files")
    args = ap.parse_args()

    nib_bin = os.environ.get("NIB_BIN") or shutil.which("nib")
    if not nib_bin:
        sys.exit("reproduce.py: set NIB_BIN or install nib on PATH")

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), MockHandler)
    port = srv.server_address[1]
    thread = threading.Thread(target=srv.serve_forever, daemon=True)
    thread.start()

    try:
        with tempfile.TemporaryDirectory(prefix="nib-demo-") as td:
            ws = pathlib.Path(td)
            (ws / "semver.py").write_text(SEMVER_BUGGY)
            (ws / "test_semver.py").write_text(TEST_SEMVER)
            noise = [
                f"[build] compiling step {i:04d}: checking module_{i % 37}.o ok (0 warnings)"
                for i in range(320)
            ]
            noise.append(
                "[compat-note] SemVer spec: prerelease sorts before release (1.0.0-alpha < 1.0.0) and numeric identifiers compare as integers."
            )
            (ws / "build.log").write_text("\n".join(noise) + "\n")

            env = os.environ.copy()
            env["NIB_API_BASE"] = f"http://127.0.0.1:{port}/v1"
            env["NIB_MODEL"] = "deterministic-harness"
            env["NIB_API_KEY"] = "mock"

            subprocess.run([nib_bin, "init"], cwd=ws, env=env, check=True)
            goal = (
                "Run python3 -m unittest, read build.log, prune noisy output from "
                "transcript.json, fix semver.py, and verify all 5 tests pass."
            )
            subprocess.run(
                [
                    nib_bin,
                    "run",
                    goal,
                    "price_in_per_m=3.0",
                    "price_out_per_m=15.0",
                    "output_max_chars=30000",
                ],
                cwd=ws,
                env=env,
                check=True,
            )

            agent_dir = ws / ".nib" / "agents" / "main"
            events_raw = (agent_dir / "events.jsonl").read_text()
            transcript_raw = (agent_dir / "transcript.json").read_text()
            meta_raw = (agent_dir / "meta.json").read_text()

            ws_str = str(ws)
            ws_real = str(ws.resolve())
            def sanitize(text: str) -> str:
                return text.replace(ws_real, "/workspace/demo").replace(ws_str, "/workspace/demo")

            if args.out:
                out_dir = pathlib.Path(args.out)
                out_dir.mkdir(parents=True, exist_ok=True)
                (out_dir / "events.jsonl").write_text(sanitize(events_raw))
                (out_dir / "transcript.json").write_text(sanitize(transcript_raw))
                (out_dir / "meta.json").write_text(sanitize(meta_raw))
                (out_dir / "requests.json").write_text(
                    json.dumps(MockHandler.requests_seen, indent=2) + "\n"
                )

            print("Mock HTTP turns observed:")
            for row in MockHandler.requests_seen:
                print(
                    f"  turn={row['turn_req']} messages={row['messages_count']} payload_bytes={row['payload_bytes']}"
                )
            meta = json.loads(meta_raw)
            transcript = json.loads(transcript_raw)
            events = [json.loads(line) for line in events_raw.splitlines() if line.strip()]
            assert meta["status"] == "done", f"unexpected status: {meta}"
            assert any(e.get("kind") == "transcript_edited" for e in events), "missing transcript_edited event"
            tool_outputs = [m.get("content", "") for m in transcript if m.get("role") == "tool"]
            assert any("Ran 5 tests" in o and "\nOK\n" in o for o in tool_outputs), f"tests did not pass in trace: {tool_outputs}"
            print("meta.json:", json.dumps(meta))
    finally:
        srv.shutdown()


if __name__ == "__main__":
    main()
