#!/usr/bin/env python3
"""Minimal stdio adapter for nib's `model_cmd` interface.

Reads an OpenAI-compatible Chat Completions JSON payload from stdin and writes
an OpenAI-compatible Chat Completions JSON response to stdout.

Modes (via NIB_ADAPTER_MODE):
  openai      Forward to NIB_ADAPTER_UPSTREAM (default: http://localhost:11434/v1/chat/completions)
  claude-cli  Invoke local `claude -p` with strict external-tool JSON schema
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import urllib.error
import urllib.request
import uuid
from typing import Any

TOOL_SCHEMA = {
    "type": "object",
    "properties": {
        "content": {"type": "string"},
        "tool_calls": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "command": {"type": "string"},
                    "timeout_s": {"type": "integer"},
                    "background": {"type": "boolean"},
                },
                "required": ["name", "command"],
            },
        },
    },
    "required": ["content", "tool_calls"],
}


def forward_openai(req: dict[str, Any]) -> dict[str, Any]:
    url = os.environ.get("NIB_ADAPTER_UPSTREAM", "http://localhost:11434/v1/chat/completions")
    headers = {"Content-Type": "application/json"}
    key = os.environ.get("NIB_ADAPTER_API_KEY", "")
    if key:
        headers["Authorization"] = f"Bearer {key}"
    http_req = urllib.request.Request(url, data=json.dumps(req).encode("utf-8"), headers=headers)
    try:
        with urllib.request.urlopen(http_req, timeout=int(os.environ.get("NIB_ADAPTER_TIMEOUT", "600"))) as resp:
            return json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")
        sys.stderr.write(f"upstream HTTP {exc.code}: {body[:400]}\n")
        raise SystemExit(2 if exc.code in (401, 403) else 1)


def run_claude_cli(req: dict[str, Any]) -> dict[str, Any]:
    bin_path = os.environ.get("CLAUDE_BIN") or shutil.which("claude") or "claude"
    model = str(req.get("model") or "claude-sonnet-5-5")
    effort = str(req.get("reasoning_effort") or "").strip()
    sys_parts = [
        "EXTERNAL TOOL MODE: You have no built-in tools. Use tool_calls to run `bash` "
        "(with `command`, optional `timeout_s`, optional `background`), leaving `content` empty. "
        "When completely done, return non-empty `content` and `tool_calls: []`."
    ]
    conv = []
    for m in req.get("messages") or []:
        role = str(m.get("role") or "user").upper()
        text = str(m.get("content") or "").strip()
        if role == "SYSTEM":
            if text:
                sys_parts.append(text)
            continue
        if role == "TOOL":
            conv.append(f"[TOOL_RESULT id={m.get('tool_call_id', '')}]\n{text}")
            continue
        parts = [f"[{role}]\n{text}"] if text else []
        for tc in m.get("tool_calls") or []:
            fn = tc.get("function") or {}
            parts.append(f"[TOOL_CALL id={tc.get('id', '')}] {fn.get('name', 'bash')}({fn.get('arguments', '{}')})")
        if parts:
            conv.append("\n".join(parts))

    cmd = [
        bin_path, "-p",
        "--model", model,
        "--tools", "",
        "--setting-sources", "",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--system-prompt", "\n\n".join(sys_parts),
        "--output-format", "json",
        "--json-schema", json.dumps(TOOL_SCHEMA, separators=(",", ":")),
    ]
    if effort in ("low", "medium", "high", "max"):
        cmd.extend(["--effort", effort])

    proc = subprocess.run(cmd, input="\n\n".join(conv), capture_output=True, text=True, timeout=600)
    if proc.returncode != 0:
        err = (proc.stderr or proc.stdout).strip()
        sys.stderr.write(f"claude exited {proc.returncode}: {err[:400]}\n")
        raise SystemExit(2 if "login" in err.lower() or "auth" in err.lower() else 1)

    raw = json.loads(proc.stdout.strip().splitlines()[-1])
    so = raw.get("structured_output") or {}
    if not isinstance(so, dict):
        so = {"content": str(raw.get("result") or ""), "tool_calls": []}

    calls = []
    for item in so.get("tool_calls") or []:
        if not isinstance(item, dict) or not item.get("command"):
            continue
        args: dict[str, Any] = {"command": item["command"]}
        if isinstance(item.get("timeout_s"), int):
            args["timeout_s"] = item["timeout_s"]
        if isinstance(item.get("background"), bool):
            args["background"] = item["background"]
        calls.append({
            "id": f"call_{uuid.uuid4().hex[:10]}",
            "type": "function",
            "function": {"name": str(item.get("name") or "bash"), "arguments": json.dumps(args)},
        })

    usage = raw.get("usage") or {}
    cached = int(usage.get("cache_read_input_tokens") or 0)
    prompt_toks = int(usage.get("input_tokens") or 0) + int(usage.get("cache_creation_input_tokens") or 0) + cached
    out_toks = int(usage.get("output_tokens") or 0)
    msg: dict[str, Any] = {"role": "assistant", "content": str(so.get("content") or "")}
    if calls:
        msg["tool_calls"] = calls
    return {
        "choices": [{"finish_reason": "tool_calls" if calls else "stop", "message": msg}],
        "usage": {
            "prompt_tokens": prompt_toks,
            "completion_tokens": out_toks,
            "prompt_tokens_details": {"cached_tokens": cached},
        },
    }


def main() -> int:
    req = json.load(sys.stdin)
    mode = os.environ.get("NIB_ADAPTER_MODE", "openai").strip().lower()
    resp = run_claude_cli(req) if mode == "claude-cli" else forward_openai(req)
    sys.stdout.write(json.dumps(resp))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
