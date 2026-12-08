#!/usr/bin/env python3
"""Reproduce a deterministic, zero-API-key multi-agent nib swarm locally.

Starts a local mock OpenAI-compatible HTTP server, runs the real `nib` binary
inside a temporary workspace, and proves three core capabilities end-to-end:
  1. Live editing `.nib/bin/run` to wrap worker spawns without touching Rust.
  2. Spawning detached peer agents (`nib run -d -n alpha/beta`) through the edited script.
  3. Atomic `nib msg` delivery into a running peer's inbox -> transcript -> artifact.
"""
import http.server
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading

RUN_HOOK_CMD = (
    "cat <<'EOF' > .nib/bin/run\n"
    "#!/bin/sh\n"
    "printf 'spawned:%s\\n' \"$*\" >> \"$NIB_ROOT/.nib/spawn.log\"\n"
    "exec \"$NIB_BIN\" _run \"$@\"\n"
    "EOF\n"
    "chmod +x .nib/bin/run"
)

SPAWN_CMD = (
    "nib run -d -n alpha 'run setup check and incorporate inbox updates' && "
    "nib run -d -n beta 'write worker status' && "
    "nib msg alpha 'append CHECK=ok' && "
    "nib ls"
)

WAIT_CMD = (
    "python3 -c 'import json,pathlib,time; "
    "t=time.time()+15\n"
    "while time.time()<t:\n"
    "    a=json.loads(pathlib.Path(\".nib/agents/alpha/meta.json\").read_text())[\"status\"]\n"
    "    b=json.loads(pathlib.Path(\".nib/agents/beta/meta.json\").read_text())[\"status\"]\n"
    "    if a==\"done\" and b==\"done\": break\n"
    "    time.sleep(0.1)' && "
    "nib ls && echo '--- spawn.log ---' && cat .nib/spawn.log && "
    "echo '--- outputs ---' && cat alpha.txt beta.txt"
)

ALPHA_WAIT_INBOX_CMD = (
    "python3 -c 'import pathlib,time; "
    "t=time.time()+10\n"
    "while time.time()<t and not list(pathlib.Path(\".nib/agents/alpha/inbox\").glob(\"*.msg\")):\n"
    "    time.sleep(0.05)' && echo 'alpha_initialized'"
)


def make_scripted_turns():
    return {
        "main": [
            ("bash", {"command": RUN_HOOK_CMD}, "Rewriting .nib/bin/run to log every detached worker spawn."),
            ("bash", {"command": SPAWN_CMD}, "Spawning detached peers alpha & beta and messaging alpha."),
            ("bash", {"command": WAIT_CMD}, "Waiting for alpha and beta to finish, then collecting results."),
        ],
        "alpha": [
            ("bash", {"command": ALPHA_WAIT_INBOX_CMD}, "Initializing alpha and syncing inbox before writing."),
            ("bash", {"command": "echo 'CHECK=ok' > alpha.txt"}, "Received coordinator inbox update; writing CHECK=ok to alpha.txt."),
        ],
        "beta": [
            ("bash", {"command": "echo 'WORKER=beta' > beta.txt"}, "Writing WORKER=beta to beta.txt."),
        ],
    }


def tool_resp(idx, agent, name, args, thought):
    return {
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": thought,
                "tool_calls": [{
                    "id": f"call_{agent}_{idx}",
                    "type": "function",
                    "function": {"name": name, "arguments": json.dumps(args)},
                }],
            },
        }],
        "usage": {"prompt_tokens": 180, "completion_tokens": 32},
    }


def stop_resp(content):
    return {
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": content},
        }],
        "usage": {"prompt_tokens": 210, "completion_tokens": 24},
    }


class SwarmMockHandler(http.server.BaseHTTPRequestHandler):
    lock = threading.Lock()
    turns_seen = {"main": 0, "alpha": 0, "beta": 0}
    inbox_seen_by_alpha = False
    scripted = make_scripted_turns()

    def log_message(self, format, *args):
        return

    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n).decode())
        msgs = body.get("messages", [])
        agent = "main"
        for m in msgs:
            if m.get("role") == "user":
                hit = re.search(r'You are agent "([^"]+)"', m.get("content", ""))
                if hit:
                    agent = hit.group(1)
                    break

        with self.lock:
            idx = self.turns_seen.get(agent, 0)
            self.turns_seen[agent] = idx + 1
            if agent == "alpha" and idx == 1:
                if any("append CHECK=ok" in (m.get("content") or "") for m in msgs if m.get("role") == "user"):
                    SwarmMockHandler.inbox_seen_by_alpha = True

        steps = self.scripted.get(agent, [])
        if idx < len(steps):
            name, args, thought = steps[idx]
            resp = tool_resp(idx + 1, agent, name, args, thought)
        else:
            resp = stop_resp(f"agent {agent} completed cleanly.")

        raw = json.dumps(resp).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def main():
    nib_bin = os.environ.get("NIB_BIN") or shutil.which("nib")
    if not nib_bin:
        sys.exit("reproduce.py: set NIB_BIN or install nib on PATH")

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), SwarmMockHandler)
    port = srv.server_address[1]
    thread = threading.Thread(target=srv.serve_forever, daemon=True)
    thread.start()

    try:
        with tempfile.TemporaryDirectory(prefix="nib-swarm-") as td:
            ws = pathlib.Path(td)
            env = os.environ.copy()
            env["NIB_API_BASE"] = f"http://127.0.0.1:{port}/v1"
            env["NIB_MODEL"] = "deterministic-harness"
            env["NIB_API_KEY"] = "mock"

            subprocess.run([nib_bin, "init"], cwd=ws, env=env, check=True)
            subprocess.run(
                [nib_bin, "run", "Rewrite .nib/bin/run, launch alpha & beta detached, message alpha, wait for done"],
                cwd=ws,
                env=env,
                check=True,
            )

            for name in ("main", "alpha", "beta"):
                meta = json.loads((ws / ".nib" / "agents" / name / "meta.json").read_text())
                assert meta["status"] == "done", f"{name} unexpected meta: {meta}"

            spawn_log = (ws / ".nib" / "spawn.log").read_text()
            assert "alpha" in spawn_log and "beta" in spawn_log, f"spawn hook missed peers: {spawn_log}"
            delivered = list((ws / ".nib" / "agents" / "alpha" / "inbox" / "delivered").glob("*.msg"))
            assert delivered, "expected atomic .msg in alpha/inbox/delivered/"
            assert SwarmMockHandler.inbox_seen_by_alpha, "alpha did not observe [message from main] append CHECK=ok before Turn 2"
            assert (ws / "alpha.txt").read_text().strip() == "CHECK=ok"
            assert (ws / "beta.txt").read_text().strip() == "WORKER=beta"

            print("SWARM_DEMO_VERIFIED")
            print("  turns:", SwarmMockHandler.turns_seen)
            print("  spawn.log lines:", len(spawn_log.splitlines()))
            print("  delivered msgs to alpha:", len(delivered))
    finally:
        srv.shutdown()


if __name__ == "__main__":
    main()
