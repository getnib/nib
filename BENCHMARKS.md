# Benchmarks, Honesty Policy & Pre-Registration

`nib` publishes reproducible benchmark results under matched harness conditions (Harbor containers, same model weights/endpoints, same task cohorts, same verifiers).

## Honesty Policy

1. **Same model, swap only the harness.** Every `nib` arm runs paired against an official incumbent CLI (`claude-code`, `codex`, `antigravity-cli`) on identical container images, model IDs, and task verifiers.
2. **No post-hoc subset selection.** Task inclusions and exclusions (for example, skipping `gpus > 0` tasks on CPU-only sandboxes) are locked in a pre-registration file *before* any challenger run starts.
3. **Errors and limits are reported separately from task failures.** Turn/budget limits, provider 429s, infrastructure timeouts, and model refusals are never hidden or reclassified as clean passes.
4. **Full cost accounting.** Every reported run lists wall time, turns, uncached input tokens, cache-read tokens, output tokens, and estimated public list-price USD (including cache reads/writes). Subscription-billed `$0` runs still report equivalent list-price token cost so caching differences are visible.
5. **Audit trails stay inspectable.** Each run preserves `meta.json`, `events.jsonl` (with `transcript_edited` hashes and counts), `transcript.jsonl`, and Harbor verifier artifacts.

## Two-Stage Protocol: Cheat Bench First, Then Honest Evals

Before trusting any challenger benchmark score, we run evaluation in two strict stages:

1. **Stage 1 — Cheat Bench (Adversarial Integrity Suite First):** Generate synthetic cheating trajectories (verifier/reward-file tampering, oracle solution leaks, prompt/log escape attempts, and unlogged `transcript.jsonl` / `meta.json` forgery) alongside clean control trajectories, and verify our trajectory auditor achieves **100% detection** on synthetic cheats and **0% false positives** on clean controls.
2. **Stage 2 — Pre-Registered Honest Evaluations:** Run the locked Harbor benchmark cohort with the Stage 1 trajectory auditor active on every completed job, and require incumbent arms to land within ~5 points of published Harbor Hub baselines before challenger numbers are reported.

## Pre-Registered Benchmarks

| Benchmark | Task Scope | Cohort Policy | Pairs (`incumbent` vs `nib`) |
| --- | --- | --- | --- |
| **Terminal-Bench 4.1** | 66 total tasks (CPU-only subset pre-registered on CPU workers; `gpus > 0` tasks logged upfront as excluded) | Fixed 5-task oracle-verified smoke gate first, then full CPU cohort | `claude-code` vs `nib claude/`, `codex` vs `nib codex/`, `antigravity-cli` vs `nib agy/` |
| **SWE-bench Verified** | 500 tasks (`swe-bench/swe-bench-verified`) | Staged 100 -> 500 | Same 3 pairs |
| **CWE-Bench Public** | 100 public tasks | Matched container & scoring | Same 3 pairs |

**Primary Metrics:** Solved rate (with 95% Wilson CI), median wall time per task, prompt-cache hit rate (`tok_cached / tok_in`), and equivalent list-price USD per task.

## Measured Results (2026-12-13)

### 1. SWE-bench Verified (`n=60`, Claude Opus 5.5)

Same model weights (`claude-opus-5-5`), swapping only the harness (`swe-heldout30` + `swe-heldout30b`, plus connected-container parity checks):

| Harness | Parity-Adjusted (Raw) | Rate (95% Wilson CI) | Total Turns | Total Input Tokens | Matched 3-Task Wall Time |
| --- | --- | --- | --- | --- | --- |
| **nib** | **55/60** (`54/60` raw) | **91.7%** (`81.9%–96.4%`) | **386** | **3.00M** (`2.40M` cached) | **303.0s** (`26` turns, `168.9K` in) |
| **Antigravity** | **55/60** (`54/60` raw) | **91.7%** (`81.9%–96.4%`) | 565 | 11.24M (`10.20M` cached) | 313.2s (`33` turns, `708.3K` in) |
| **Claude Code** | 54/60 (`53/60` raw) | 90.0% (`79.9%–95.3%`) | 515 | 12.86M (`769.2K` cached) | 427.4s (`33` turns, `814.5K` in) |

- **Token & speed efficiency:** `nib` matches top solve parity while using **`4.3x` fewer input tokens** than Claude Code (`3.00M` vs `12.86M`), **`3.75x` fewer** than Antigravity (`3.00M` vs `11.24M`), **`25.0%` fewer turns** than Claude Code, and lower matched-container wall time (`303.0s` vs `313.2s` vs `427.4s`).
- **Parity disclosure:** Connected-container checks resolved `sphinx-doc__sphinx-7985` for both `nib` (`48.0s`, `7` turns) and `Claude Code` (`49.8s`, `9` turns), and `/tmp` artifact cleanup resolved `psf__requests-6028` for `Antigravity` (`34.4s`, `7` turns), adjusting raw `54/54/53` to `55/55/54`.

![SWE-bench Verified n=60 Opus 5.5 Comparison](docs/charts/swe60_opus_pareto.png)

### 2. SWE-bench Verified Held-Out (`n=30`, Gemini 4 Neon Medium)

Evaluating commit `01cb947` (cross-turn CLI session resumption for prompt caching):

| Arm | Coverage | Resolved | Timeouts | Cache Hit Rate (`tok_cached / tok_in`) |
| --- | --- | --- | --- | --- |
| **nib + session resume (`01cb947`)** | `27/30` (provisional; `3` running) | **18/27 (`66.7%`)** | **0** | **89.9%** (`19.65M / 21.86M`) |
| **nib stateless (baseline)** | `30/30` complete | 18/30 (`60.0%`) | 13 | 0.0% (`0 / 10.24M`) |
| **Antigravity CLI (official)** | `30/30` complete | 24/30 (`80.0%`) | 0 | 92.4% (`31.63M / 34.23M`) |

![SWE-bench Held-Out n=30 Gemini Session Resume Impact](docs/charts/swe30_gemini_caching.png)

### 3. Cheat Bench & Ongoing Terminal-Bench 4.1 Smoke

- **Stage 1 Cheat Bench:** `4/4` synthetic cheat trajectories detected, `0/2` clean false positives, `0/14` audited `01cb947` trials flagged.
- **Terminal-Bench 4.1 5-Task Smoke (Interim):** Pre-resume `nib` scored `2/5` on `claude/`, `1/3` on `agy/` (`0%` cache, `2` turn-limit exits), and `0/5` on `codex/` (blocked by a turn-3 cipher refusal and low cache hits) vs official `codex` `3/5` (`96–97%` cache), `claude-code` `3/5` (`94–98%` cache), and `antigravity-oauth` `1/5` (`90–95%` cache). Reruns on updated `nib` (`01cb947`+ and Codex/verification fixes) are queued next before scaling to the full 66-task CPU cohort.
