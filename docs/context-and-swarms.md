# Context Editing & Swarms

`nib` exposes your conversation as `.nib/agents/<name>/transcript.jsonl` (one OpenAI message per line) so you can drop stale outputs instead of hitting runaway `$` costs.

## Automatic 80% Context-Limit Warning (`context_warn_pct`)

`nib` watches `ctx_pct` (`ctx / context_window`) after every model response. At `>= 80%` (default `context_warn_pct: 80`; set `0` to disable), `nib`:
- Appends `[nib WARNING]` (escalating to `[nib CRITICAL]` at `>= 92%`) with the exact `transcript.lock` and `transcript.jsonl` paths to the turn's tool output and to incoming user prompts when waking above threshold.
- Records `"context_warning": true` and `"context_warn_pct"` in `meta.json` and `.nib/agents.jsonl`, and logs a `"context_warning"` event in `events.jsonl`.
- Suppresses stale warnings immediately once a locked transcript edit shrinks `transcript.jsonl` on disk until the next model response reports fresh token usage.

## When to Edit vs Append

- **Append normally during active debugging:** Every unedited turn hits ~90-98% prompt cache (`$0.15-$0.40/M` read vs `$3-$8/M` input).
- **Compact at subtask boundaries:** Once a build log, file dump, or solved subtask is finished, rewrite or summarize those earlier turns cleanly in `transcript.jsonl`. One partial cache rebuild pays for itself across all remaining turns.
- **Avoid churn in early messages:** Never mutate turn 1-2 or `AGENTS.md` on every step; batch cleanup edits when pruning at least `10K+` tokens.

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

- Spawn workers detached: `nib -n worker-1 -m codex/gpt-6.3-astra "task" &`
- Monitor cost, context, and cache efficiency: `jq -c '{name,status,turn,ctx_pct,cache_hit_pct,api_cost_usd}' .nib/agents/*/meta.json`
- Wake or steer an agent: `nib -n worker-1 "focus on test_foo failure"`
- Stop any runaway worker cleanly: read `pid` from `.nib/agents.jsonl` and run `kill <pid>`.
