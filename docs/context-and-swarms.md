# Context Editing & Swarms

`nib` exposes your conversation as `.nib/agents/<name>/transcript.jsonl` (one OpenAI message per line) so you can drop stale outputs instead of hitting runaway `$` costs.

## Automatic Context-Limit Warning and Auto-Handoff (`context_warn_pct`, `context_window`)

`nib` watches `ctx_pct` (`ctx / context_window`; `context_window` defaults to a value inferred from the model name — 200k for unknown or local models, 1M for Claude 5 / DeepSeek V4 (not `-free`) / GLM-5, 1.05M for GPT-5/6 and Codex, 1,048,576 for Gemini; an explicit config or `key=value` value wins) after every model response. At `>= context_warn_pct` (default `67%`; set `0` to disable), `nib`:
- Appends `[nib WARNING]` (escalating to `[nib CRITICAL]` at `>= 92%`) with the exact `transcript.lock` and `transcript.jsonl` paths to the turn's tool output and to incoming user prompts when waking above threshold.
- Records `"context_warning": true` and `"context_warn_pct"` in `meta.json` and `.nib/agents.jsonl`, and logs a `"context_warning"` event in `events.jsonl`.
- Suppresses stale warnings immediately once a locked transcript edit shrinks `transcript.jsonl` on disk until the next model response reports fresh token usage.

When the estimated context reaches `context_window` (`ctx >= window`), `nib` does not send a huge prompt and does not wait for `context_overflow`: before the next model call it runs an **automatic handoff**:
- Keeps the system messages, the task (first message) and the newest turns that fit in half the window (~`context_window / 2` tokens), dropping older turns.
- Keeps messages from people and other agents: those not answered yet whole, as far as there is room (a quarter of the window), older ones shortened in one block, as the cut after a long rest does.
- Saves the full transcript as `transcript.pre_cold_<ms>.jsonl` first; the note tells the agent where. On a full disk it cuts without that copy and says so. Beyond 200 MB per agent (`memory_copies_mb`, `0` = never) the oldest copies are deleted; the newest three always stay.
- Writes `.nib/agents/<name>/handoff.md` with the goal (`goal.md`), the scheduled next-wake reason, and the tail of the last assistant message.
- Inserts a `[nib] context auto-handoff` user note at the top of the kept turns pointing at `handoff.md`, and rewrites `transcript.jsonl` atomically.
- Logs an `auto_handoff` event in `events.jsonl` (`from_pct`, `kept_tokens`, `window`, `backup`).

When the model refuses a request as too long although nib counted less than `context_window`, the real window is smaller (nib assumes 200k for a model it does not know). `nib` then does the same handoff to half of that request and tries again, at most three times in a row; after that the agent stops with `context_overflow`. Set `context_window` to the real size to avoid the refused requests.

Set `context_window: 0` to disable auto-handoff (for example if your backend does its own truncation).

## When to Edit vs Append

- **Append normally during active debugging:** Every unedited turn hits ~90-98% prompt cache (`$0.15-$0.40/M` read vs `$3-$8/M` input).
- **Compact at subtask boundaries:** Once a build log, file dump, or solved subtask is finished, rewrite or summarize those earlier turns cleanly in `transcript.jsonl`. One partial cache rebuild pays for itself across all remaining turns.
- **Avoid churn in early messages:** Never mutate turn 1-2 or `AGENTS.md` on every step; batch cleanup edits when pruning at least `10K+` tokens.

## If an Edit Corrupts the Transcript

`nib` snapshots the transcript to `transcript.last_good.jsonl` after every successful model call. If `transcript.jsonl` stops parsing (bad hand-edit or torn write), `nib` keeps it as `transcript.corrupt-<ms>.jsonl`, goes on with the lines it can still read (or the last-known-good snapshot when that has more messages), logs `transcript_autorecovered`, and keeps the agent live. Only when neither has a readable message does it stop with `errored` / `invalid_transcript` — fix the file under `transcript.lock` and ping the agent.

## Safe Atomic Edit Pattern

Always take `transcript.lock` and write via temp-file rename (`flock` + `mv`) so an in-flight model call never collides:

```sh
flock .nib/agents/main/transcript.lock python3 -c '
import json, os
p = ".nib/agents/main/transcript.jsonl"
msgs = [json.loads(l) for l in open(p)]
# Keep message 0 (goal) and the last 6 messages untouched:
kept = msgs[:1] + [{"role": "user", "content": "[summary of resolved steps ...]"}] + msgs[-6:]
tmp = p + ".tmp"
with open(tmp, "w") as f:
    f.writelines(json.dumps(m) + "\n" for m in kept)
os.replace(tmp, p)
'
```

Inspect tool logs via bash (`sed -n '1,120p' .nib/agents/main/out/...`) instead of re-reading entire multi-megabyte outputs into context.

## Running Lean Multi-Agent Swarms

- Spawn workers detached: `nib -n worker-1 -m opencode-go/deepseek-v4.1-flash "task" &`
- Monitor cost, context, and cache efficiency: `jq -c '{name,status,turn,ctx_pct,cache_hit_pct,api_cost_usd}' .nib/agents/*/meta.json`
- Wake or steer an agent: `nib -n worker-1 "focus on test_foo failure"`
- Stop any runaway worker cleanly: read `pid` from `.nib/agents.jsonl` and run `kill -INT <pid>`. A plain `kill` looks like a crash, and nib resumes the worker about a minute later.
