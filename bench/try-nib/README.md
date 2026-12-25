# try-nib — one real reason for a stranger to install nib, shown in 1–2 minutes

**One line:** One cheap model, one tiny public task: nib keeps the model's step-by-step reasoning in the transcript, never re-sends a reply that is still running, and prints the exact cost of the task with one JSONL transcript to inspect.

## Run it (one line, about 1–2 minutes, about $0.002–0.005)
```sh
SAIL_API_KEY=... sh -c "$(curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/bench/try-nib/try-nib.sh)"
```
The script fetches `task/{instruction.md,sample.html,check.py}` from the same raw folder when they are not beside it, installs nib with the one-liner if `nib` is not on PATH, runs the task and prints the numbers. (Local copy: `export SAIL_API_KEY=...; sh try-nib.sh`.)
`try-nib.sh` does:
1. **One install command** (only if `nib` is not on PATH): `curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh`
2. **One public small task** adapted from Terminal-Bench 4.1 `html-js-filter` (tiny, 244 KB): `task/instruction.md` + `task/sample.html` + `task/check.py` (4 security checks + 9 preservation checks on a sample page; this is a small local check, not the official container verifier).
3. **One cheap model:** `deepseek-ai/DeepSeek-V4.1-Flash-1214` via Sail flex, with the thinking level the service sets by itself, cap `max_cost_usd=0.25`, `max_turns=20`, 180 s wall.
4. Prints pass/fail, wall seconds, **exact cost** from Sail flex token counts, tokens in/cached/out, turns, how many assistant messages carry `reasoning_content`, and whether each model turn had exactly one reply (no re-send after `in_progress`). Writes `output/run.log`, `output/check.log`, `output/result.json`, `output/transcript.jsonl`, `output/events.jsonl`.

Change the model with `NIB_TRY_MODEL=...` (any cheap backend nib supports, e.g. `opencode-go/deepseek-v4.1-flash`).

## Our runs (numbers)
Two runs on 2026-12-25 with the public nib **0.3.26**, started with the one line above on Linux in an empty home folder without nib, model `deepseek-ai/DeepSeek-V4.1-Flash-1214` (Sail flex):

| | Run 1 | Run 2 |
| --- | ---: | ---: |
| Result | PASS | PASS |
| Time | 101 s | 60 s |
| Model cost | $0.005086 | $0.002194 |
| Turns | 10 | 7 |
| Tokens in (of these cached) / out | 215,192 (181,760) / 22,761 | 71,978 (55,296) / 9,068 |
| Answers with the model's thinking kept in `transcript.jsonl` | 8 of 10 | 6 of 7 |
| Turns with exactly one reply | 10 of 10 | 7 of 7 |

A third run, with the same program but on a machine set up for daily work, passed too: 67 s, $0.0027, 9 turns. The model does not work the same way twice, so your numbers will differ. `output/` holds result and check of both runs (`run1-result.json` and so on). Your own run writes `result.json`, `check.log`, `run.log`, `transcript.jsonl` and `events.jsonl`.

The script installs the latest public release, unless `nib` is already on your PATH: then it uses that one. The line "nib: ... version ..." shows which. **Versions up to 0.3.15 have two known faults; please [update](https://github.com/getnib/nib/releases/latest) first.**

## Files
- `try-nib.sh` — one script (install if needed, task, run, check, numbers).
- `task/instruction.md`, `task/sample.html`, `task/check.py` — the small public task.
- `output/` — result and check of our two runs.

This is one task with a small local check, not a benchmark score. The cost is the Sail flex price of each run ($0.05 / $0 / $0.15 per 1M tokens read / read from the cache / written).
