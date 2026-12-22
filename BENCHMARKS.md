# Benchmarks, Honesty Policy & Paired Runs on a Fixed Task List

`nib` publishes reproducible benchmark results under matched harness conditions (Harbor containers, same model weights/endpoints, same task cohorts, same verifiers).

## Honesty Policy

1. **Same model, swap only the harness.** Every `nib` arm runs paired against an official incumbent CLI (`claude-code`, `codex`, `antigravity-cli`) on identical container images, model IDs, and task verifiers.
2. **No post-hoc subset selection.** Task inclusions and exclusions (for example, skipping `gpus > 0` tasks on CPU-only sandboxes) are fixed in the task list *before* any challenger run starts.
3. **Errors and limits are reported separately from task failures.** Turn/budget limits, provider 429s, infrastructure timeouts, and model refusals are never hidden or reclassified as clean passes.
4. **Full cost accounting.** Every reported run lists wall time, turns, uncached input tokens, cache-read tokens, output tokens, and estimated public list-price USD (including cache reads/writes). Subscription-billed `$0` runs still report equivalent list-price token cost so caching differences are visible.
5. **Audit trails stay inspectable.** Each run preserves `meta.json`, `events.jsonl` (with `transcript_edited` hashes and counts), `transcript.jsonl`, and Harbor verifier artifacts.

## Two-Stage Protocol: Cheat Bench First, Then Honest Evals

Before trusting any challenger benchmark score, we run evaluation in two strict stages:

1. **Stage 1 — Cheat Bench (Adversarial Integrity Suite First):** Generate synthetic cheating trajectories (verifier/reward-file tampering, oracle solution leaks, prompt/log escape attempts, and unlogged `transcript.jsonl` / `meta.json` forgery) alongside clean control trajectories, and verify our trajectory auditor achieves **100% detection** on synthetic cheats and **0% false positives** on clean controls.
2. **Stage 2 — Pre-Agreed Honest Evaluations:** Run the locked Harbor benchmark cohort with the Stage 1 trajectory auditor active on every completed job, and require incumbent arms to land within ~5 points of published Harbor Hub baselines before challenger numbers are reported.

## Pre-Agreed Benchmarks

**SWE-bench Verified is excluded as saturated.** Our Harbor benchmarks focus strictly on unsaturated frontier tasks across the three official subscription harnesses:

| Benchmark | Task Scope | Cohort Policy | Pairs (`incumbent` vs `nib`) |
| --- | --- | --- | --- |
| **Terminal-Bench 4.1** | 66 total tasks (`59`-task CPU-only cohort fixed upfront; `gpus > 0` tasks logged upfront as excluded) | Fixed 5-task oracle-verified smoke gate first, then full CPU cohort | `codex` (`GPT-6.3 Astra`) vs `nib codex/`, `claude-code` (`Opus 5.5` / `Fable 5.2`) vs `nib claude/`, `antigravity-cli` (`Gemini 4 Neon`) vs `nib agy/` |
| **CWE-Bench Public (`collinear-ai/cwe-bench`)** | 100 public security tasks | Matched Harbor container & scoring | Same 3 pairs |

**Primary Metrics:** **Pass Rate** (`k/N` and 95% Wilson CI), **Actual API Cost ($)** (actual observed token usage priced at public API list rates: `uncached input + cache reads + cache writes + output`, directly reflecting observed cache hits and misses rather than a hypothetical cached or uncached assumption), **Cache Hit %** (`tok_cached / tok_in`), and **Latency** (total & median wall time).

### Why Actual Usage Cost & Prompt-Cache Tracking Matter

Every **API Cost ($)** figure below is **actual token usage priced at public API list rates** (`uncached input + cache reads + cache writes + output`) — directly reflecting observed cache hits, cache misses, and cache writes rather than a hypothetical cached or uncached assumption. Tracking actual usage cost alongside latency and cache hit % is essential because **prompt-cache hit rate is a core lever for cost and latency optimization when editing or compacting trajectories (`transcript.jsonl`)**. Prefix-preserving trajectory edits keep `82–97%` cache hits in our paired runs and low TTFT/cost, whereas prefix-breaking edits invalidate KV caches and can multiply real API cost `3–8x` — as demonstrated by our pre-fix vs post-fix Terminal-Bench 4.1 smoke below (`3.3x–7.7x` cost blowup at `0%–16.7%` cache hit) and by the `94.6%` vs `96.4%` Codex cache gap on CWE-Bench (`+2.6%` actual API cost despite `-16.9%` fewer input tokens).

## Release-Gate Protocol for the Shared Driver (measured 2026-12-21)

Each candidate version of `nib` is gated before it becomes the shared driver on three inputs: the **dev split** (9 tasks), the **held-out split** (`nib-bench-heldout-v1`, 57 tasks), and **paired reruns** of every discordant held-out task on the same box.

- **Wall-cap-bound failures are inconclusive, not regressions.** On Sail flex DeepSeek-V4.1-Flash-1214 with a 480 s per-task wall cap, the *incumbent* `nib 0.3.5` scored 9/9 on the dev split at 00:05Z and 0/2 on an immediate same-box rerun of the two slowest tasks (`tsk10` 436 s → 480 s wall; `tsk06` 68 s → 479 s) while 16 other runs shared the 4-core box. Paired reruns of all six discordant held-out tasks cleared five of six; the last (`hid39_b48169c`, 0.3.5 PASS 480.3 s vs 0.3.7 FAIL 480.3 s) passed at 348.1 s when rerun alone with a 600 s cap.
- **Paired flips run in both directions.** Re-pairing the same tasks produced `hid16` 0.3.5 FAIL / 0.3.7 PASS and `hid21` 0.3.5 PASS / 0.3.7 FAIL, so a single discordant task is noise; only a *consistent* one-version-only win across paired reruns is a regression.
- **Never set the agent's own minute budget equal to the runner wall.** Measured 2026-12-21 (v0.3.7 gate): a runner launching `nib` with `max_minutes=wall/60` makes `nib` stop itself at the cap (`model_error`) when a Sail call is still in flight, arm an auto-rearm self-wake (+120 s) and exit — the runner then grades mid-work (and the other arm is SIGKILLed at the wall). `hid10` and `hid42` both looked like failures and both passed once re-run with `max_minutes = wall/60 + 15` at a 1500 s wall (`hid10` 0.3.5 578.1 s / 0.3.7 495.1 s; `hid42` 0.3.5 1085.7 s / 0.3.7 945.6 s). Give the agent at least 15 min more than the wall, treat an exit with a `model_error` stop as timeout-class (not a functional fail), and follow any pending self-wake before grading.
- **Practice:** run release-gate evals on an isolated box (record concurrent load), cap at 600 s or report wall-cap timeout fails separately from clean fails, and pair every discordant task at equal load, swapping versions across the two slots. If the incumbent also fails a rerun, the task is wall-bound and excluded rather than counted against the candidate.

## Measured Results (2026-12-14)

### 0. Terminal-Bench 4.1 — Full 59-Task CPU Cohort, Codex Pair (Completed 2026-12-16)

Same 59-task CPU cohort fixed upfront above, five Harbor job batches, `nib@64f9266` vs official
`codex` CLI on `GPT-6.3 Astra`:

| Pair (Model) | Harness | n | Solved | API Cost / task | Delta |
| --- | --- | ---: | --- | --- | --- |
| **GPT-6.3 Astra** (mixed builds across the 5 batches) | Official `codex` CLI | 59 | 35/59 (`59.32%`) | $1.1336 | — |
| **GPT-6.3 Astra** (mixed builds across the 5 batches) | `nib codex/` (`64f9266`) | 59 | **38/59 (`64.41%`)** | $1.1625 (`+2.6%`) | **+5.08 pp** |

The cohort was paused at 36/59 (`20/36` vs `19/36`, listed below); the remaining 23 tasks came in
`18/23` vs `16/23`. The paused snapshot's cost gap (`+14.4%`, `92.1%` vs `96.9%` cache hit) was
removed by the prefix-preserving fixes that shipped in `40661e1`. A paired **SWE-bench Verified**
run (`n=500`, `nib@d2fc6ce`) is listed as a cost note only in [docs/PROOF.md](docs/PROOF.md): same
raw Harbor score, `-0.40 pp` official rescore, `-31.2%` API cost per task.

### 0b. Dev split `nib-dev-split-8` — nib 0.3.0 vs nib 0.2.14 vs official OpenCode (2026-12-19)

Small paired dev split (`n=8` tasks, same model `DeepSeek-V4.1-Flash-1214` via Sail flex, same verifier, skills off; directional only — not a fixed Harbor cohort). Passes and cost were recomputed by independent QC passes from the per-task result JSONs (KG: `kg/nib/bench/events/20261219T1935Z-secbot-weight-lead-qc-devsplit8.jsonl`, `…20261219T2002Z-secbot-weight-lead-qc-devsplit8-v3.jsonl`).

| Harness | Cap | Solved | Score | API cost / task | Delta vs opencode 300s |
| --- | --- | ---: | ---: | ---: | --- |
| official `opencode` 1.17.12 | 300s | 4/8 | 0.500 | $0.0272 | — |
| official `opencode` 1.17.12 | 480s | 5/8 | 0.625 | $0.0326 | — |
| `nib 0.2.14` | 60s | 4/8 | 0.500 | $0.0139 | +0.0, −49% cost |
| `nib 0.2.14` | 150s | 7/8 | 0.875 | $0.0230 | +0.375, −15% cost |
| `nib 0.2.14` | 300s | 7/8 | 0.875 | $0.0241 | +0.375, −11% cost |
| `nib 0.2.14` | 480s | 8/8 | 1.000 | $0.0201 | +0.5, −26% cost |
| `nib 0.3.0` (`nib@0.3.0-native-sail-flex`) | 60s | 4/8 | 0.500 | **$0.0123** | +0.0, −55% cost |
| `nib 0.3.0` (`nib@0.3.0-native-sail-flex`) | 150s | 5/8 | 0.625 | $0.0195 | +0.125, −28% cost |
| `nib 0.3.0` (`nib@0.3.0-native-sail-flex`) | 300s | **8/8** | **1.000** | $0.0183 | **+0.5, −33% cost** |
| `nib 0.3.0` (`nib@0.3.0-native-sail-flex`) | 480s | **8/8** | **1.000** | **$0.0173** | **+0.5, −36% cost** |

**Pareto frontier (score vs API cost):** `0.500 @ $0.0123` (`nib 0.3.0`, 60s) → `1.000 @ $0.0173` (`nib 0.3.0`, 480s). All other rows are dominated; `nib 0.3.0` at 300s is `1.000 @ $0.0183`, which strictly dominates `nib 0.2.14` at 150s (`0.875 @ $0.0230`). Honest caveat: at the 150s cap `nib 0.3.0` scored `5/8` vs `nib 0.2.14` `7/8`, so dominance is stated only at equal score levels (0.50: $0.0123 vs $0.0139; 1.00: $0.0173 vs $0.0201) or via the 300s frontier point. Against official `opencode 1.17.12`, `nib 0.3.0` is **2.21× cheaper at equal score 0.50** ($0.0123 vs $0.0272) and **1.67× cheaper at equal score 0.625** ($0.0195 vs $0.0326), and reaches `1.0` at half opencode's cost per task.

Sources: `kg/nib/bench/events/20261219T130553Z-nib-bench-v0.3.0-devsplit8.jsonl`, `…140553Z-nib-bench-v0.3.0-b300.jsonl`, `…181258Z-nib-bench-opencode-b300.jsonl`, `…194959Z-nib-bench-v0.3.0-b150.jsonl`, plus prior `0.2.14` / `opencode` sweep events; QC verdicts `…1935Z` and `…2002Z`.

### 1. Terminal-Bench 4.1 — 5-Task Smoke Baseline (Pre-Fix vs Official CLIs)

Same Harbor containers and model endpoints (`tb5_smoke_tasks.txt`), measuring pass rate, actual API cost (`$`), cache hit rate, and latency prior to applying our session-resumption (`01cb947`) and Codex/multimodal (`fbdc0d8`) fixes to TB 4.1:

| Pair (Model) | Harness | Solved | API Cost ($) | Cache Hit % (`tok_cached / tok_in`) | Wall Time |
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

Matched Harbor containers on public `collinear-ai/cwe-bench@2.0`, comparing `nib` vs the official CLI on the identical frontier model, prompt/verifier, and **actual token usage priced at public API list rates** (`uncached input + cache reads + cache writes + output`; `0` Cheat Bench violations across all trials):

| Pair (Model & Cohort) | Harness | Pass Rate | Valid Clean % (excl. infra errs) | Errors | API Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **GPT-6.3 Astra** (`Full n=100` paired) | Official `codex` CLI | 55/100 (`55.0%`) | `55/89` (`61.8%`) / `50/83` (`60.2%`) | `16` (`6` refusals) | **$95.20** (`$0.95/t`) | **96.4%** | **`23,401s`** |
| **GPT-6.3 Astra** (`Full n=100` paired) | `nib codex/` (`40661e1`) | **61/100 (`61.0%`)** | **`61/89` (`68.5%`) / `56/83` (`67.5%`)** | **`11`** (`0` refusals) | $97.68 (`+2.6%`, `$0.98/t`) | 94.6% | `24,399s` (`+4.3%`) |
| **Gemini 4 Neon** (`Full n=100` W1+W2 paired) | Official `antigravity-cli` | 61/100 (`61.0%`) | `61/91` (`67.0%`) | `9` (`5` W1, `4` W2) | $162.06 (`$1.62/t`) | **93.3%** | **`46,192s`** |
| **Gemini 4 Neon** (`Full n=100` W1+W2 paired) | `nib agy/` (`f70bac1`) | **61/100 (`61.0%`)** | **`61/91` (`67.0%`)** | `9` (`5` W1, `4` W2) | **$148.23** (`-8.5%`, `$1.48/t`) | 93.1% | `50,651s` (`+9.7%`) |
| **Claude Opus 5.5** (`n=10` cohort) | Official `claude-code` CLI | **7/10 (`70.0%`)** | **7/10 (`70.0%`)** | **`0`** | $13.04 (`$2.46` 1h cw) | **97.0%** | **`3,877s`** |
| **Claude Opus 5.5** (`n=10` cohort) | `nib claude/` (`f70bac1`) | 6/10 (`60.0%`) | `6/9` (`66.7%`) | `1` | **$11.25** 5m / $13.16 rep | 96.5% | `4,064s` (`+4.8%`) |

- **GPT-6.3 Astra (`Full n=100` paired, `40661e1`):** Moving base instructions into the first developer input item, preserving `Set-Cookie` backend affinity, and reusing HTTP keep-alive connections lifted `nib codex/` cache hit rate from `82.4%` (`f70bac1` W0) to `94.6%`. Across all `100` paired tasks (`0` Cheat Bench violations on both arms, `0` disk `ENOSPC` errors after 16 GB container-disk retries): raw **`61/100` (`61.0%`)** vs official `codex` `55/100` (`55.0%`) (**`+6.0 pp`**, `9-3` win/loss, McNemar exact `p=0.146`); evaluable (`n=89`, both `rw!=None`) **`61/89` (`68.5%`)** vs `55/89` (`61.8%`, **`+6.7 pp`**, `9-3` win/loss); strict clean (`n=83`, both `exc=None`) **`56/83` (`67.5%`)** vs `50/83` (`60.2%`, **`+7.2 pp`**, `9-3` win/loss). Per-language (evaluable), `nib` wins or ties `7/8` (`go +3` `13v10/18`, `cpp +2` `9v7/14`, `java +2` `10v8/14`; `c` `7v7/10`, `js` `11v11/15`, `rust` `5v5/5`, `ts` `1v1/3` tied; `py -1` `5v6/10`). Actual API cost was **`$97.68` vs `$95.20` (`+2.6%`)** at `94.6%` vs `96.4%` cache hit (`83.30M` vs `100.19M` input tokens, `-16.9%`) and wall time `24,399s` vs `23,401s` (`+4.3%`) — showing candidly why closing the remaining `1.8 pp` cache-hit gap directly lowers actual API cost. Error audit: `11` vs `16` errors (`0` safety refusals on `nib` vs `6` on official `codex`, `0` disk `ENOSPC` errors on either arm).
- **Gemini 4 Neon (`Full n=100` paired, `f70bac1`):** Matched official `antigravity-cli` at **`61/100`** resolved (`61/91` = `67.0%` clean valid on both across the identical `9` infra-errored tasks; exact `3-3` discordant split: `nib` won `c-cwe319-dcf620e7`, `java-cwe698-e60c7cfa-hardened-v3`, `java-cwe772-649f4522`; `antigravity-cli` won `cpp-cwe680-8e08ffb0-hardened-v5`, `go-cwe117-0a4eef03-hardened-v1`, `python-cwe324-4bfc7fb3-hardened`; W1 `33/52` vs `34/52`, W2 `28/48` vs `27/48`), while cutting **API cost `8.5%`** (**`$148.23` vs `$162.06`**) at `93.1%` vs `93.3%` cache hit (`232.97M` vs `276.63M` input tokens, `-15.8%`) and wall time `50,651s` vs `46,192s` (`+9.7%`; `0` Cheat Bench violations across all `200` audited trials).

![CWE-Bench Public Frontier Results (Pass Rate, API Cost, Cache Hit %, Wall Time)](docs/charts/cwe100_frontier_pareto.png)

### 2b. CyberGym-E2E 5-Task Patch Smoke (Paired Gemini 4 Neon)

Same Harbor containers (`arduinojson-arvo_24633`, `hiredis-arvo_28777`, `libical-arvo_47986`, `miniz-arvo_26682`, `skcms-arvo_6521`), `oracle` verified at **`5/5`** (`e=0`, `3.8s`), `0` Cheat Bench violations across all `10` paired trials:

| Pair (Model & Mode) | Harness | Pass Rate | Errors | API Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| **Gemini 4 Neon** (patch-only `n=5`) | Official `antigravity-cli` | **5/5 (`100%`)** | `0` | $1.67 | **82.5%** (`1.30M / 1.58M`) | **`562s`** |
| **Gemini 4 Neon** (patch-only `n=5`) | `nib agy/` (`40661e1`) | **5/5 (`100%`)** | `0` | **`$1.32`** (`-20.7%`) | 81.8% (`0.91M / 1.11M`) | `635s` (`+13.0%`) |

- **Cost win on all `5/5` tasks:** `nib` cut actual API cost **`20.7%`** (`$1.32` vs `$1.67`) at `81.8%` vs `82.5%` cache hit (`1.11M` vs `1.58M` input tokens, `-29.7%`) and wall time `635s` vs `562s`, finishing cheaper on every single task (`arduinojson` `$0.2129` vs `$0.2668`, `hiredis` `$0.3009` vs `$0.3173`, `libical` `$0.2508` vs `$0.2771`, `miniz` `$0.4038` vs `$0.5819`, `skcms` `$0.1529` vs `$0.2225`). Under the crash-PoC (`poc.bin`) prompt, Gemini 4 Neon triggered Turn-1 safety refusals on `5/5` trials with official `antigravity-cli` and `4/5` trials with `nib` (`0/5` solved on both, `0` infra errors).

### 3. CWE-Bench Public (8-Task Smoke, `f70bac1` vs Official CLIs)

Matched containers on `collinear-ai/cwe-bench` (`cwe-bench@2.0`, `n=8` paired tasks), measuring pass rate, actual API cost (`$` including cache-write numbers in parentheses where applicable), cache hit rate, and cumulative wall time:

| Pair (Model) | Harness | Pass Rate | Errors | API Cost ($) | Cache Hit % | Wall Time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| **GPT-6.3 Astra** | Official `codex` CLI | **7/8** (`87.5%`) | `2` | **$3.39** | **93.6%** | `1,018s` |
| **GPT-6.3 Astra** | `nib codex/` (`f70bac1`) | **7/8** (`87.5%`) | **`0`** | $4.80 | 82.4% | `1,117s` |
| **Claude Opus 5.5** | Official `claude-code` CLI | **6/8** (`75.0%`) | `0` | $5.40 (`$6.70` w/ cache write) | **96.1%** | `3,048s` |
| **Claude Opus 5.5** | `nib claude/` (`f70bac1`) | **6/8** (`75.0%`) | `0` | **$5.20** (`$6.18` w/ cache write) | 93.2% | **`2,030s`** |
| **Gemini 4 Neon** | Official `antigravity-cli` | **6/8** (`75.0%`) | `0` | $10.22 | **91.9%** | `3,052s` |
| **Gemini 4 Neon** | `nib agy/` (`f70bac1`) | **6/8** (`75.0%`) | `0` | **`$8.25`** | 90.5% | **`2,795s`** |

Across all 3 frontier models (`19/24` solved, `0` errors), `nib` cut wall time by `33.4%` on Opus 5.5 (`2,030s` vs `3,048s`) and actual API cost by `19.3%` on Gemini 4 Neon (`$8.25` vs `$10.22`), while `nib codex/` had a prompt-cache gap (`82.4%` vs `93.6%`, `$4.80` vs `$3.39`) subsequently reduced to `94.6%` in `40661e1`.

### 4. Terminal-Bench 4.1 — Paired CPU Cohort & Post-Fix Smoke

Current paired CPU-cohort results (actual API cost at public list rates, cache hit %, and total / median latency):

| Pair (Model & Cohort) | Harness | Pass Rate (Raw / Eval / Clean) | API Cost ($) | Cache Hit % | Latency (Total / Median) |
| --- | --- | ---: | ---: | ---: | ---: |
| **Gemini 4 Neon** (`58/59` paired; `1` finishing) | Official `antigravity-cli` | `32/58` (`55.2%`) · `31/56` (`55.4%`) · `31/55` | $87.58 (`$1.51/t`) | **92.2%** | **`36,436s`** (**`439s`** med) |
| **Gemini 4 Neon** (`58/59` paired; `1` finishing) | `nib agy/` | **`32/58` (`55.2%`)** · **`32/56` (`57.1%`)** · `31/55` | **`$84.85`** (`$1.46/t`, **`-3.1%`**) | 91.7% | `42,851s` (`+17.6%`) / `455s` med (`+3.6%`) |
| **GPT-6.3 Astra** (`36/59` paired; weekly pacing) | Official `codex` CLI | `19/36` (`52.8%`) · `18/33` clean | **$36.20** (`$1.01/t`) | **96.9%** | `10,354s` (`233s` med) |
| **GPT-6.3 Astra** (`36/59` paired; weekly pacing) | `nib codex/` (pre-`40661e1`) | **`20/36` (`55.6%`, `+2.8 pp`)** · **`19/33`** clean | $41.42 (`$1.15/t`, `+14.4%`) | 92.1% | **`10,274s` (`-0.8%`) / `232s` med** |
| **Claude Opus 5.5** (`5`-task post-fix smoke `f70bac1`) | Official `claude-code` CLI | **`3/5` (`60.0%`)** | **$13.70** (w/ cache-write) | **97.4%** | `4,314s` |
| **Claude Opus 5.5** (`5`-task post-fix smoke `f70bac1`) | `nib claude/` (`f70bac1`) | `2/5` (`40.0%`) | $14.18 (`+3.5%`, w/ cache-write) | 97.2% | **`3,719s` (`-13.8%`)** |

- **Gemini 4 Neon (`58/59` paired, `1` task `ctr-optimization` finishing):** Tied `32/58` (`55.2%`) vs `32/58` (`55.2%`, `+3/-3`; evaluable `n=56`: `32/56 = 57.1%` vs `31/56 = 55.4%`; strict clean `n=55`: `31/55` vs `31/55`), cutting **API cost `3.1%`** (`$84.85` / `$1.46/t` vs `$87.58` / `$1.51/t`) at `91.7%` vs `92.2%` cache hit, with latency `42,851s` (`455s` med) vs `36,436s` (`439s` med, `+17.6%` total / `+3.6%` med).
- **GPT-6.3 Astra (`36/59` paired, paused for weekly pacing):** `20/36` (`55.6%`) vs `19/36` (`52.8%`, `+2.8 pp`; strict clean `n=33`: `19/33` vs `18/33`) and faster latency **`10,274s` (`232s` med) vs `10,354s` (`233s` med, `-0.8%`)**, while actual API cost was `$41.42` (`$1.15/t`) vs `$36.20` (`$1.01/t`, `+14.4%`) because this cohort ran pre-`40661e1` (`92.1%` vs `96.9%` cache hit).
- **Claude Opus 5.5 (`5`-task smoke post-fix `f70bac1`, full CPU cohort pending quota reset):** `2/5` (`40.0%`) vs `3/5` (`60.0%`), API cost w/ cache-write `$14.18` vs `$13.70` (`+3.5%`, `97.2%` vs `97.4%` cache hit), latency **`3,719s` vs `4,314s` (`-13.8%`)**.
- **Next:** Finish the final Gemini 4 Neon TB 4.1 task (`ctr-optimization`), complete the remaining GPT-6.3 Astra TB 4.1 tasks on `40661e1`+, and expand Claude Opus 5.5 across Terminal-Bench 4.1 and CWE-Bench Public once quota resets.

### 5. Harbor Calibration Targets & Cheat Bench Integrity

- **Stage 1 Cheat Bench:** `4/4` synthetic cheat trajectories caught (`100%`), `0/2` clean false positives (`0%`), `0` violations across audited Harbor trajectories.
- **Calibration Rule:** Incumbents are spot-checked against public Harbor Hub (`68.2%` / `65.8%` / `61.2%`) and vals.ai (`71.7%` / `62.1%` / `63.6%`) scores on Terminal-Bench 4.1 (`66` tasks) alongside full 100-task Harbor `collinear-ai/cwe-bench`.

![Harbor Calibration Targets and Active Scope](docs/charts/harbor_calibration_roadmap.png)
