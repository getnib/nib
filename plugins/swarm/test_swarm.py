#!/usr/bin/env python3
"""Zero-cost end-to-end tests for plugins/swarm using the real nib binary."""

from __future__ import annotations

import hashlib
import http.server
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import unittest


REPO_ROOT = Path(__file__).resolve().parents[2]
SWARM_PLUGIN = REPO_ROOT / "plugins" / "swarm"
SWARM_CLI = SWARM_PLUGIN / "bin" / "swarm"
INSTALL_SH = SWARM_PLUGIN / "install.sh"


def find_nib_bin() -> str:
    for cand in (
        os.environ.get("NIB_BIN", ""),
        str(REPO_ROOT / "target" / "release" / "nib"),
        shutil.which("nib") or "",
        str(Path.home() / ".local" / "bin" / "nib"),
    ):
        if cand and Path(cand).is_file() and os.access(cand, os.X_OK):
            return cand
    raise RuntimeError("nib binary not found")


NIB_BIN = find_nib_bin()


class MockCuratorServer(http.server.BaseHTTPRequestHandler):
    requests_seen: list[dict] = []

    def log_message(self, fmt: str, *args) -> None:
        return

    def do_POST(self) -> None:
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n).decode("utf-8"))
        MockCuratorServer.requests_seen.append(body)
        msgs = body.get("messages") or []
        user_txt = "\n".join(str(m.get("content") or "") for m in msgs if m.get("role") == "user")
        if "context-feed classifier" in user_txt:
            reply = json.dumps([
                {"id": "msg_000001", "score": 0.91, "reason": "JWT alg=none hits auth slice"},
                {"id": "msg_000002", "score": 0.12, "reason": "unrelated CSS refactor"},
            ])
        else:
            reply = (
                "- Files Checked: src/auth/jwt.rs:84\n"
                "- Findings: alg=none bypass confirmed in parse_header\n"
                "- Next Step: add regression PoC test"
            )
        payload = json.dumps({
            "id": "chatcmpl-mock",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": reply},
            }],
            "usage": {"prompt_tokens": 120, "completion_tokens": 35},
        }).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class SwarmPluginTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="nib-swarm-test-"))
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.ws = self.tmp / "ws"
        self.ws.mkdir()
        self.env = {
            **os.environ,
            "HOME": str(self.home),
            "NIB_ROOT": str(self.ws),
            "NIB_BIN": NIB_BIN,
            "PATH": f"{Path(NIB_BIN).parent}:{os.environ.get('PATH', '')}",
        }
        res = subprocess.run([NIB_BIN, "init"], cwd=str(self.ws), env=self.env, capture_output=True, text=True, check=True)
        self.assertIn(".nib", res.stdout)
        subprocess.run(["sh", str(INSTALL_SH)], cwd=str(self.ws), env=self.env, capture_output=True, text=True, check=True)
        self.swarm = str(self.ws / ".nib" / "bin" / "swarm")

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_swarm(self, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [self.swarm, *args],
            cwd=str(self.ws),
            env=self.env,
            capture_output=True,
            text=True,
            check=check,
        )

    def test_install_with_bug_bounty_and_skills_discovery(self) -> None:
        res = subprocess.run(
            ["sh", str(INSTALL_SH), "--with-bug-bounty"],
            cwd=str(self.ws),
            env=self.env,
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("swarm-orchestrator", self._list_skills())
        self.assertIn("swarm-worker", self._list_skills())
        self.assertIn("hunt-with-swarm", self._list_skills())
        self.assertIn("Installed swarm CLI", res.stdout)

    def _list_skills(self) -> set[str]:
        out = subprocess.run(
            [NIB_BIN, "skills"],
            cwd=str(self.ws),
            env=self.env,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        return {line.split("\t", 1)[0] for line in out.splitlines() if line.strip()}

    def test_adaptive_for_you_feed_scaling_and_idempotent_notify(self) -> None:
        self.run_swarm("init")
        self.run_swarm("register", "hunter-auth", "--role", "hunter", "--topics", "auth,jwt,session", "--files", "src/auth/")
        self.run_swarm("register", "refuter-1", "--role", "refuter", "--topics", "auth,jwt,reachability", "--files", "src/auth/")
        self.run_swarm("register", "hunter-ui", "--role", "hunter", "--topics", "css,theme,layout", "--files", "web/styles/")
        # Scale up swarm to 105 agents so adaptive threshold rises cleanly.
        for i in range(102):
            prof_path = self.ws / ".nib" / "swarm" / "profiles" / f"worker-{i:03d}.json"
            prof_path.write_text(json.dumps({"name": f"worker-{i:03d}", "role": "worker", "topics": [f"mod{i}"], "files": [f"pkg/mod{i}/"]}))

        # Create real nib inbox folder for refuter-1 to test --notify nudge.
        (self.ws / ".nib" / "agents" / "refuter-1" / "inbox").mkdir(parents=True, exist_ok=True)

        self.run_swarm("post", "--author", "hunter-auth", "--kind", "finding", "--title", "JWT alg=none bypass", "--ref", "src/auth/jwt.rs:84", "@refuter-1 verify signature check")
        self.run_swarm("post", "--author", "hunter-ui", "--kind", "status", "--title", "Padding tweak", "--ref", "web/styles/app.css:12", "adjusted margin")
        self.run_swarm("post", "--author", "worker-001", "--kind", "status", "--title", "Module 1 idle", "--ref", "pkg/mod1/lib.rs:5", "no issues")

        res = self.run_swarm("score", "--agent", "refuter-1", "--notify", "--json")
        data = json.loads(res.stdout)[0]
        self.assertGreater(data["threshold"], 0.70)
        self.assertEqual(data["kept"], 1)
        self.assertEqual(data["dropped"], 2)
        self.assertEqual(data["notified"], 1)

        inbox_msgs = list((self.ws / ".nib" / "agents" / "refuter-1" / "inbox").glob("*.msg"))
        self.assertEqual(len(inbox_msgs), 1)
        self.assertIn("[swarm For You]", inbox_msgs[0].read_text())

        # Re-scoring must not duplicate inbox nudges.
        res2 = self.run_swarm("score", "--agent", "refuter-1", "--notify", "--json")
        self.assertEqual(json.loads(res2.stdout)[0]["notified"], 0)
        self.assertEqual(len(list((self.ws / ".nib" / "agents" / "refuter-1" / "inbox").glob("*.msg"))), 1)

    def test_llm_curator_feed_and_transcript_compaction_preserve_tool_pairs(self) -> None:
        MockCuratorServer.requests_seen.clear()
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), MockCuratorServer)
        port = srv.server_address[1]
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            self.env["NIB_API_BASE"] = f"http://127.0.0.1:{port}/v1"
            self.env["NIB_API_KEY"] = "mock-key"

            self.run_swarm("init", "-m", "mock-cheap-curator", "--keep", "3", "--trigger-ratio", "0.5")
            self.run_swarm("register", "hunter-auth", "--role", "hunter", "--topics", "auth,jwt", "--files", "src/auth/")
            self.run_swarm("register", "refuter-1", "--role", "refuter", "--topics", "auth,jwt", "--files", "src/auth/")
            self.run_swarm("post", "--author", "hunter-auth", "--kind", "finding", "--title", "JWT alg=none", "--ref", "src/auth/jwt.rs:84", "skips signature check")
            self.run_swarm("post", "--author", "main", "--kind", "status", "--title", "CSS tweak", "--ref", "web/app.css:3", "color update")

            agent_dir = self.ws / ".nib" / "agents" / "hunter-auth"
            agent_dir.mkdir(parents=True, exist_ok=True)
            msgs = [
                {"role": "system", "content": "You are a security hunter."},
                {"role": "user", "content": "Audit src/auth/jwt.rs for auth bypass."},
                {"role": "assistant", "content": "Checking jwt.rs", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"nl -ba src/auth/jwt.rs\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "84: if alg == \"none\" { return Ok(claims); }\n" + ("pad " * 400)},
                {"role": "assistant", "content": "Checking caller", "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"grep -rn parse_jwt src/\"}"}}]},
                {"role": "tool", "tool_call_id": "c2", "content": "src/http.rs:21: parse_jwt(&hdr)\n" + ("pad " * 400)},
                {"role": "assistant", "content": "Validating PoC", "tool_calls": [{"id": "c3", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"cargo test jwt_none\"}"}}]},
                {"role": "tool", "tool_call_id": "c3", "content": "test jwt_none ... ok"},
            ]
            raw_before = json.dumps(msgs, indent=2)
            before_sha = hashlib.sha256(raw_before.encode("utf-8")).hexdigest()[:12]
            (agent_dir / "transcript.json").write_text(raw_before)
            (agent_dir / "meta.json").write_text(json.dumps({"status": "running", "ctx": 130000, "model": "claude-opus-5-5"}))

            watch_res = self.run_swarm("watch", "--once", "--notify", "--json")
            watch_data = json.loads(watch_res.stdout)
            scored_map = {s["agent"]: s for s in watch_data["scored"]}
            self.assertEqual(scored_map["refuter-1"]["scorer"], "llm:mock-cheap-curator")
            self.assertEqual(scored_map["refuter-1"]["kept"], 1)

            curated_map = {c["agent"]: c for c in watch_data["curated"]}
            c_auth = curated_map["hunter-auth"]
            self.assertEqual(c_auth["action"], "compacted")
            self.assertEqual(c_auth["curator"], "llm:mock-cheap-curator")
            self.assertGreater(c_auth["saved_bytes"], 1000)

            snap = Path(c_auth["snapshot"])
            self.assertTrue(snap.is_file())
            self.assertIn(before_sha, snap.name)

            compacted = json.loads((agent_dir / "transcript.json").read_text())
            self.assertEqual(compacted[0]["role"], "system")
            self.assertEqual(compacted[1]["content"], "Audit src/auth/jwt.rs for auth bypass.")
            self.assertIn("[swarm-curator (mock-cheap-curator)", compacted[2]["content"])
            # keep=3 lands on tool(c2), so tail_start must align back to assistant(c2) without splitting pairs.
            self.assertEqual(compacted[3]["role"], "assistant")
            self.assertEqual(compacted[3]["tool_calls"][0]["id"], "c2")
            self.assertEqual(compacted[4]["role"], "tool")
            self.assertEqual(compacted[4]["tool_call_id"], "c2")
            self.assertEqual(compacted[5]["role"], "assistant")
            self.assertEqual(compacted[5]["tool_calls"][0]["id"], "c3")
            self.assertEqual(compacted[6]["role"], "tool")
            self.assertEqual(compacted[6]["tool_call_id"], "c3")
            self.assertEqual(len(compacted), 7)

            status_data = json.loads(self.run_swarm("status", "--json").stdout)
            self.assertEqual(status_data["compactions"], 1)
            self.assertGreater(status_data["saved_bytes"], 1000)
            self.assertGreaterEqual(len(MockCuratorServer.requests_seen), 2)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_learnable_swarm_policy_json_overrides_thresholds_and_prompts(self) -> None:
        self.run_swarm("init")
        self.run_swarm("register", "hunter-auth", "--role", "hunter", "--topics", "auth", "--files", "src/auth/")
        self.run_swarm("register", "refuter-1", "--role", "refuter", "--topics", "auth", "--files", "src/auth/")
        self.run_swarm("post", "--author", "hunter-auth", "--kind", "finding", "--title", "Token bug", "--ref", "src/auth/jwt.rs:10", "bypass")
        (self.ws / ".nib" / "swarm" / "policy.json").write_text(json.dumps({
            "base_threshold": 0.99,
            "score_prompt": "LEARNED_POLICY_OVERRIDE",
            "policy_sha256": "deadbeef1234",
        }))
        res = self.run_swarm("score", "--agent", "refuter-1", "--heuristic-only", "--json")
        data = json.loads(res.stdout)[0]
        self.assertEqual(data["threshold"], 0.99)
        self.assertEqual(data["kept"], 0)
        self.assertEqual(data["dropped"], 1)


if __name__ == "__main__":
    unittest.main()
