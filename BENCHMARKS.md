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
