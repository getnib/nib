# try-nib — one real reason for a stranger to install nib, shown in 1–2 minutes

**One line:** Same cheap model, same tiny public task: nib keeps the model's step-by-step reasoning in the transcript, never re-sends a reply that is still running, and prints the exact cost of the task with one JSONL transcript to inspect.

## Run it (one line, about 1–2 minutes, about $0.002–0.005)
```sh
SAIL_API_KEY=... sh -c "$(curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/bench/try-nib/try-nib.sh)"
```
The script fetches `task/{instruction.md,sample.html,check.py}` from the same raw folder when they are not beside it, installs nib with the one-liner if `nib` is not on PATH, runs the task and prints the numbers. (Local copy: `export SAIL_API_KEY=...; sh try-nib.sh`.)
`try-nib.sh` does:
1. **One install command** (only if `nib` is not on PATH): `curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh`
2. **One public small task** adapted from Terminal-Bench 4.1 `html-js-filter` (tiny, 244 KB): `task/instruction.md` + `task/sample.html` + `task/check.py` (4 security checks + 9 preservation checks on a sample page; this is a small local check, not the official container verifier).
3. **One cheap model:** `deepseek-ai/DeepSeek-V4.1-Flash-1214` via Sail flex, thinking max, cap `max_cost_usd=0.25`, `max_turns=20`, 180 s wall.
4. Prints pass/fail, wall seconds, **exact cost** from Sail flex token counts, tokens in/cached/out, turns, how many assistant messages carry `reasoning_content`, and whether each model turn had exactly one reply (no re-send after `in_progress`). Writes `output/run.log`, `output/check.log`, `output/result.json`, `output/transcript.jsonl`, `output/events.jsonl`.

Change the model with `NIB_TRY_MODEL=...` (any cheap backend nib supports, e.g. `opencode-go/deepseek-v4.1-flash`).

## Our run (numbers)
Recorded 2026-12-24 22:38Z on nib **0.3.25** (`/home/nib/bin/nib-0.3.25-14f9ad1a`, the program of 0.3.26), Linux box, model `deepseek-ai/DeepSeek-V4.1-Flash-1214` (Sail flex, max thinking):
- **PASS** in **42 s**, **$0.001428** exact model cost (cap $0.25), **5 turns**, tokens in **45,268** (cached **31,744**) out **5,014**.
- **Reasoning kept:** 4 of 5 assistant messages in `transcript.jsonl` have `reasoning_content` (the 5th had empty reasoning from the model).
- **One reply per turn:** 5 of 5 turns had exactly one `sail_status queued → in_progress → completed` + one `sail_response`; 0 re-queued after `in_progress` (never re-sends a still-running reply).
- Output: `output/transcript.jsonl` (JSONL transcript), `output/events.jsonl`, `output/result.json`, `output/run.log`, `output/check.log`.
- Second run through the published one-line command (same script self-fetching task/ from raw): PASS in 128 s, $0.0045, 12 turns, reasoning kept 11/12, one reply per turn 12/12 — same task, model took more steps; still under 3 minutes and under $0.01.

The install command currently installs the latest public release (v0.3.15 at 2026-12-24 22:38Z); the recorded numbers above are from the 0.3.25/0.3.26 program. Re-run after 0.3.26 is published so the page shows the current release's numbers; cost is about $0.0015 per run.

## Files
- `try-nib.sh` — one script (install if needed, task, run, check, numbers).
- `task/instruction.md`, `task/sample.html`, `task/check.py` — the small public task.
- `output/` — our recorded run (transcript.jsonl + events.jsonl + result.json + logs).

## Page line for nib-frontend (suggested)
> **Try nib in a minute.** One install command, one small public task, one cheap model: nib keeps the model's reasoning, never re-sends a running reply, and prints the exact cost and one JSONL transcript. → `[try-nib.sh]` (~42 s, $0.0014 on DeepSeek V4.1 Flash)

Keep the line factual: one task, small local check, not a benchmark score; cost is the Sail flex price of that run ($0.05/$0/$0.15 per 1M).
