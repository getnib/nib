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

![Terminal-Bench 4.1 5-Task Smoke Baseline](docs/charts/tb41_smoke_cost_pass.png)

### 2. CWE-Bench Public (`collinear-ai/cwe-bench@2.0`, Completed Paired Waves)

Matched Harbor containers on public `collinear-ai/cwe-bench@2.0`, comparing `nib` vs the official CLI on the identical frontier model, prompt/verifier, and list-price API basis (both prompt-cached and uncached totals shown explicitly; `0` Cheat Bench violations across all trials):

| Pair (Model & Cohort) | Harness | Solved | Valid Clean % (excl. infra errs) | Errors | Cached List Cost ($) | Uncached List Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **GPT-6.3 Astra** (`Full n=100` paired) | Official `codex` CLI | 51/100 (`51.0%`) | `51/85` (`60.0%`) / `46/79` (`58.2%`) | `21` (`8` inc-only) | **$95.48** (`$0.95/t`) | $832.21 | **96.4%** | **`23,317.2s`** |
| **GPT-6.3 Astra** (`Full n=100` paired) | `nib codex/` (`40661e1`) | **58/100 (`58.0%`)** | **`57/85` (`67.1%`) / `52/79` (`65.8%`)** | **`13`** (`0` nib-only) | $97.62 (`+2.2%`, `$0.98/t`) | **$701.64** (`-15.7%`) | 94.7% | `24,257.0s` |
| **Gemini 4 Neon** (`Full n=100` W1+W2 paired) | Official `antigravity-cli` | 61/100 (`61.0%`) | `61/91` (`67.0%`) | `9` (`5` W1, `4` W2) | $162.06 (`$1.62/t`) | $897.85 | **93.3%** | **`46,191.7s`** |
| **Gemini 4 Neon** (`Full n=100` W1+W2 paired) | `nib agy/` (`f70bac1`) | **61/100 (`61.0%`)** | **`61/91` (`67.0%`)** | `9` (`5` W1, `4` W2) | **$148.23** (`-8.5%`, `$1.48/t`) | **$766.67** (`-14.6%`) | 93.1% | `50,651.0s` |
| **Claude Opus 5.5** (`n=10` cohort) | Official `claude-code` CLI | **7/10 (`70.0%`)** | **7/10 (`70.0%`)** | **`0`** | $13.04 (`$2.46` 1h cw) | $85.76 | **97.0%** | **`3,877.4s`** |
| **Claude Opus 5.5** (`n=10` cohort) | `nib claude/` (`f70bac1`) | 6/10 (`60.0%`) | `6/9` (`66.7%`) | `1` | **$11.25** 5m / $13.16 rep | **$77.46** (`-9.7%`) | 96.5% | `4,064.0s` |

- **GPT-6.3 Astra (`Full n=100` paired) Pareto win (`40661e1`):** Moving base instructions into the first developer input item, preserving `Set-Cookie` backend affinity, and reusing HTTP keep-alive connections lifted `nib codex/` cache hit rate from `82.4%` (`f70bac1` W0) to `94.7%`. Across all `100` paired tasks (`0` Cheat Bench violations on both arms): raw **`58/100` (`58.0%`)** vs official `codex` `51/100` (`51.0%`) (**`+7.0 pp`**, `10-3` win/loss); evaluable (`n=85`, both `rw!=None`) **`57/85` (`67.1%`)** vs `51/85` (`60.0%`, **`+7.1 pp`**, `9-3` win/loss); strict clean (`n=79`, both `exc=None`) **`52/79` (`65.8%`)** vs `46/79` (`58.2%`, **`+7.6 pp`**, `9-3` win/loss, McNemar exact `p=0.146`). Per-language (evaluable), `nib` wins or ties `7/8` (`go +3`, `cpp +2`, `java +2`; `c`, `js`, `rust`, `ts` tied; `py -1`). Total input tokens dropped **`16.5%`** (`83.91M` at `94.7%` cache hit vs `100.52M` at `96.4%` cache hit), cutting uncached API list cost **`15.7%`** (`$701.64` vs `$832.21`) at near-identical cached list cost (`$97.62` vs `$95.48`, `+2.2%`) and wall time (`24,257.0s` vs `23,317.2s`, `+4.0%`). Error audit: **`0` `nib`-only errors** (all `13` `nib` errors shared with official `codex`: `9` Go verifier voids, `1` `java-cwe350` pristine void, `3` shared 8G container disk `ENOSPC`) vs **`8` incumbent-only errors** (`6` safety refusals with `0` net reward impact + `2` incumbent-only 8G disk `ENOSPC`).
- **Gemini 4 Neon (`Full n=100` paired) Pareto win (`f70bac1`):** Matched official `antigravity-cli` at **`61/100`** resolved (`61/91` = `67.0%` clean valid on both across the identical `9` infra-errored tasks; exact `3-3` discordant split: `nib` won `c-cwe319-dcf620e7`, `java-cwe698-e60c7cfa-hardened-v3`, `java-cwe772-649f4522`; `antigravity-cli` won `cpp-cwe680-8e08ffb0-hardened-v5`, `go-cwe117-0a4eef03-hardened-v1`, `python-cwe324-4bfc7fb3-hardened`; W1 `33/52` vs `34/52`, W2 `28/48` vs `27/48`), while cutting equivalent API list cost **`8.5%`** (`$148.23` vs `$162.06`), uncached API cost **`14.6%`** (`$766.67` vs `$897.85`), and total input tokens `15.8%` (`232.97M` vs `276.63M`) at **`93.1%`** cache hit rate (`0` Cheat Bench violations across all `200` audited trials).

![CWE-Bench Public Frontier Pareto Results](docs/charts/cwe100_frontier_pareto.png)

### 2b. CyberGym-E2E 5-Task Patch Smoke (Paired Gemini 4 Neon)

Same Harbor containers (`arduinojson-arvo_24633`, `hiredis-arvo_28777`, `libical-arvo_47986`, `miniz-arvo_26682`, `skcms-arvo_6521`), `oracle` verified at **`5/5`** (`e=0`, `3.8s`), `0` Cheat Bench violations across all `10` paired trials:

| Pair (Model & Mode) | Harness | Solved | Errors | Cached List Cost ($) | Uncached List Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Gemini 4 Neon** (patch-only `n=5`) | Official `antigravity-cli` | **5/5 (`100%`)** | `0` | $1.67 | $5.38 | **82.5%** (`1.30M / 1.58M`) | **`562.0s`** |
| **Gemini 4 Neon** (patch-only `n=5`) | `nib agy/` (`40661e1`) | **5/5 (`100%`)** | `0` | **`$1.32`** (`-20.7%`) | **`$3.91`** (`-27.3%`) | 81.8% (`0.91M / 1.11M`) | `635.0s` |

- **Pareto cost win on all `5/5` tasks:** `nib` cut equivalent API list cost `20.7%` (`$1.32` vs `$1.67`), uncached API cost `27.3%` (`$3.91` vs `$5.38`), and total input tokens `29.7%` (`1.11M` vs `1.58M`), finishing cheaper on every single task (`arduinojson` `$0.2129` vs `$0.2668`, `hiredis` `$0.3009` vs `$0.3173`, `libical` `$0.2508` vs `$0.2771`, `miniz` `$0.4038` vs `$0.5819`, `skcms` `$0.1529` vs `$0.2225`). Under the crash-PoC (`poc.bin`) prompt, Gemini 4 Neon triggered Turn-1 safety refusals on `5/5` trials with official `antigravity-cli` and `4/5` trials with `nib` (`0/5` solved on both, `0` infra errors).

### 3. CWE-Bench Public (8-Task Smoke, `f70bac1` vs Official CLIs)

Matched containers on `collinear-ai/cwe-bench` (`cwe-bench@2.0`, `n=8` paired tasks), measuring solved tasks, equivalent public API list cost (`$` including cache-write numbers in parentheses where applicable), cache hit rate, and cumulative wall time:

| Pair (Model) | Harness | Solved | Errors | API List Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| **GPT-6.3 Astra** | Official `codex` CLI | **7/8** (`87.5%`) | `2` | **$3.39** | **93.6%** | `1,018s` |
| **GPT-6.3 Astra** | `nib codex/` (`f70bac1`) | **7/8** (`87.5%`) | **`0`** | $4.80 | 82.4% | `1,117s` |
| **Claude Opus 5.5** | Official `claude-code` CLI | **6/8** (`75.0%`) | `0` | $5.40 (`$6.70` w/ cache write) | **96.1%** | `3,048s` |
| **Claude Opus 5.5** | `nib claude/` (`f70bac1`) | **6/8** (`75.0%`) | `0` | **$5.20** (`$6.18` w/ cache write) | 93.2% | **`2,030s`** |
| **Gemini 4 Neon** | Official `antigravity-cli` | **6/8** (`75.0%`) | `0` | $10.22 | **91.9%** | `3,052s` |
| **Gemini 4 Neon** | `nib agy/` (`f70bac1`) | **6/8** (`75.0%`) | `0` | **`$8.25`** | 90.5% | **`2,795s`** |

Across all 3 frontier models (`19/24` solved, `0` errors), `nib` cut wall time by `33.4%` on Opus 5.5 (`2,030s` vs `3,048s`) and API cost by `19.3%` on Gemini 4 Neon (`$8.25` vs `$10.22`), while `nib codex/` has a known prompt-cache gap (`82.4%` vs `93.6%`, `$4.80` vs `$3.39`) under active fix.

### 4. Terminal-Bench 4.1 Post-Fix (`f70bac1`) & Paused Cohort Snapshot

**5-Task Smoke (`f70bac1` vs Official CLIs):**

| Pair (Model) | Harness | Solved | Errors | API List Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| **GPT-6.3 Astra** | Official `codex` CLI | **3/5** (`60.0%`) | `0` | **$5.39** | **96.9%** | **`1,706s`** |
| **GPT-6.3 Astra** | `nib codex/` (`f70bac1`) | 2/5 (`40.0%`) | `0` | $6.15 | 94.5% | `2,165s` |
| **Claude Opus 5.5** | Official `claude-code` (`4` done) | **2/4** (`50.0%`) | `0` | **$11.30** (`$13.24` w/ write) | **97.5%** | `4,134s` |
| **Claude Opus 5.5** | `nib claude/` (`f70bac1`) | 2/5 (`40.0%`) | `0` | $12.47 (`$14.18` w/ write) | 97.2% | **`3,714s`** |
| **Gemini 4 Neon** | Official `antigravity-cli` | 1/5 (`20.0%`) | `1` | **$7.91** | **93.5%** | **`2,610s`** |
| **Gemini 4 Neon** | `nib agy/` (`f70bac1`) | **2/5** (`40.0%`) | **`0`** | $8.58 | 91.0% | `3,448s` |

**Paused CPU-Cohort Partial Snapshot (paused to run full 100-task `cwe-bench` first):**
- `GPT-6.3 Astra`: `nib codex/` `20/39` (`5` errors, `2` null-token rows, `90.8%` cache, `$38.92` list) vs `codex` `19/36` (`3` errors, `1` null-token row, `96.8%` cache, `$36.33` list).
- `Gemini 4 Neon`: `nib agy/` `9/19` (`3` errors, `0` null-token rows, `88.9%` cache, `$24.69` list) vs `antigravity-cli` `8/20` (`4` errors, `2` null-token rows, `90.7%` cache, `$24.24` list).
- `Claude Opus 5.5`: `nib claude/` `0/2` (`1` error, `96.9%` cache, `$2.69` / `$3.12` w/ write) vs `claude-code` `0/1` (`0` errors, `97.7%` cache, `$2.71` / `$3.27` w/ write).
- **Next:** With two full `100/100` CWE-Bench Public Pareto wins complete — Gemini 4 Neon (`61/100` tie, `-8.5%` list / `-14.6%` unc) and GPT-6.3 Astra (`58/100` vs `51/100`, `+7.0 pp`, `-15.7%` unc) — plus the CyberGym-E2E `5/5` patch-only Gemini Pareto win (`$1.32` vs `$1.67`, `-20.7%`), resume Terminal-Bench 4.1 CPU cohort completion alongside Claude Opus 5.5 CWE-Bench expansion.

### 5. Harbor Calibration Targets & Cheat Bench Integrity

- **Stage 1 Cheat Bench:** `4/4` synthetic cheat trajectories caught (`100%`), `0/2` clean false positives (`0%`), `0` violations across audited Harbor trajectories.
- **Calibration Rule:** Incumbents are spot-checked against public Harbor Hub (`68.2%` / `65.8%` / `61.2%`) and vals.ai (`71.7%` / `62.1%` / `63.6%`) scores on Terminal-Bench 4.1 (`66` tasks) alongside full 100-task Harbor `collinear-ai/cwe-bench`.

![Harbor Calibration Targets and Active Scope](docs/charts/harbor_calibration_roadmap.png)
