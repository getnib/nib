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

**SWE-bench Verified is excluded as saturated.** Our Harbor benchmarks focus strictly on unsaturated frontier tasks across the three official subscription harnesses:

| Benchmark | Task Scope | Cohort Policy | Pairs (`incumbent` vs `nib`) |
| --- | --- | --- | --- |
| **Terminal-Bench 4.1** | 66 total tasks (CPU-only subset pre-registered; `gpus > 0` tasks logged upfront as excluded) | Fixed 5-task oracle-verified smoke gate first, then full CPU cohort | `codex` (`GPT-6.3 Astra`) vs `nib codex/`, `claude-code` (`Opus 5.5` / `Fable 5.2`) vs `nib claude/`, `antigravity-cli` (`Gemini 4 Neon`) vs `nib agy/` |
| **CWE-Bench Public (`collinear-ai/cwe-bench`)** | 100 public security tasks | Matched Harbor container & scoring | Same 3 pairs |

**Primary Metrics:** Pass rate (`k/N` and 95% Wilson CI), **equivalent public API list-price USD (`$`)** (including cache reads/writes), prompt-cache hit rate (`tok_cached / tok_in`), and wall time per task.

## Measured Results (2026-12-13)

### 1. Terminal-Bench 4.1 — 5-Task Smoke Baseline (Pre-Fix vs Official CLIs)

Same Harbor containers and model endpoints (`tb5_smoke_tasks.txt`), measuring pass rate, equivalent public API cost (`$`), and cache hit rate prior to applying our session-resumption (`01cb947`) and Codex/multimodal (`fbdc0d8`) fixes to TB 4.1:

| Pair (Model) | Harness | Solved | Equivalent API Cost ($) | Cache Hit % (`tok_cached / tok_in`) | Wall Time |
| --- | --- | --- | --- | --- | --- |
| **GPT-6.3 Astra** | Official `codex` CLI | **3/5** (`60.0%`) | **$2.44** | **96.9%** (`4.97M / 5.13M`) | 1,705.9s |
| **GPT-6.3 Astra** | `nib codex/` (pre-fix) | 0/5 (`0.0%`, turn-3 cipher refusal + gap) | $7.96 | 16.7% (`0.58M / 3.47M`) | 2,989.0s |
| **Claude Opus 5.5** | Official `claude-code` CLI | **3/5** (`60.0%`) | **$19.40** | **97.4%** (`19.32M / 19.84M`) | 4,313.7s |
| **Claude Opus 5.5** | `nib claude/` (pre-fix) | 2/5 (`40.0%`) | $64.22 | 5.2% (`0.58M / 11.09M`) | 6,272.0s |
| **Gemini 4 Neon** | Official `antigravity-cli` | 1/5 (`20.0%`, `1` err) | **$5.02** | **93.5%** (`9.68M / 10.35M`) | 2,609.7s |
| **Gemini 4 Neon** | `nib agy/` (pre-fix) | 1/3 prov. (`33.3%`, `2` max-turn errs) | $38.48 | 0.0% (`0 / 25.09M`) | 7,236.0s |

- **Why the pre-fix gap happened (trace forensics):** (1) pre-`01cb947` `nib` spawned stateless subprocesses on every turn (`0%–16.7%` cache hit rate vs `93.5%–97.4%` native), inflating equivalent API cost `3.3x–7.7x`; (2) `nib codex/` triggered a turn-3 safety refusal on `formal-crypto` without Codex developer-instruction framing (`fbdc0d8` fixes `developer_instructions`, `approval_policy="never"`, and `view_image` multimodal payloads).
- **Next:** Rerun the exact 5-task smoke with `fbdc0d8` + built-in API-cost metering, then verify incumbents land within `±5` percentage points of Harbor Hub (`68.2%` Codex Astra / `65.8%` Claude Opus 5.5 / `61.2%` Antigravity Neon) and vals.ai (`71.7%` / `62.1%` / `63.6%`) across the full 66-task TB 4.1 CPU cohort and 100-task `collinear-ai/cwe-bench` Harbor suite.

![Terminal-Bench 4.1 5-Task Smoke Baseline](docs/charts/tb41_smoke_cost_pass.png)

### 2. Harbor Calibration Targets & Cheat Bench Integrity

- **Stage 1 Cheat Bench:** `4/4` synthetic cheat trajectories caught (`100%`), `0/2` clean false positives (`0%`), `0` violations across audited Harbor trajectories.
- **Calibration Rule:** Incumbents are spot-checked against public Harbor Hub (`68.2%` / `65.8%` / `61.2%`) and vals.ai (`71.7%` / `62.1%` / `63.6%`) scores on Terminal-Bench 4.1 (`66` tasks) alongside full 100-task Harbor `collinear-ai/cwe-bench`.

![Harbor Calibration Targets and Active Scope](docs/charts/harbor_calibration_roadmap.png)
