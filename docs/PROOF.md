# Proof: what we measured and how we verify it

Every headline number in [BENCHMARKS.md](../BENCHMARKS.md) comes from a paired run: same model, same
container, same task set and verifier, only the harness swapped (official CLI vs `nib`). This page
lists the current full-cohort results and the process that produces them, including where the
honest gaps still are.

## Verified results (paired, same model, Harbor containers)

| Benchmark | Model / pair | n | `nib` | incumbent | Delta | API cost / task | Cache hit |
| --- | --- | ---: | --- | --- | --- | --- | --- |
| Dev split `nib-dev-split-8` (`nib@0.3.0` vs `nib@0.2.14` vs `opencode 1.17.12`, 10-point sweep; QC-recomputed) | DeepSeek V4.1 Flash (Sail flex) | 8 | **8/8 (1.0)** | opencode: 4/8 (0.5) @300s, 5/8 (0.625) @480s | **+0.375 to +0.5** | Pareto frontier **0.500 @ $0.0123 → 1.000 @ $0.0173** (both `nib 0.3.0`); 480s $0.0173 vs opencode $0.0272 (**−36%**) | n/a |
| Terminal-Bench 4.1 CPU (full cohort, `nib@64f9266`) | Codex `GPT-6.3 Astra` | 59 | **38/59 (64.41%)** | 35/59 (59.32%) | **+5.08 pp** | $1.1625 vs $1.1336 (+2.6%) | see BENCHMARKS.md |
| CWE-Bench Public `collinear-ai/cwe-bench@2.0` (full, `nib@40661e1`) | Codex `GPT-6.3 Astra` | 100 | **61/100 (61.0%)** | 55/100 (55.0%) | **+6.0 pp** | $0.98 vs $0.95 (+2.6%) | 94.6% vs 96.4% |
| CWE-Bench Public (full, `nib@f70bac1`) | Antigravity `Gemini 4 Neon` | 100 | 61/100 (61.0%) | 61/100 (61.0%) | 0 | $1.48 vs $1.62 (**−8.5%**) | 93.1% vs 93.3% |
| CyberGym-E2E patch smoke (`nib@40661e1`) | Antigravity `Gemini 4 Neon` | 5 | 5/5 (100%) | 5/5 (100%) | 0 | $1.32 vs $1.67 (**−20.7%**) | 81.8% vs 82.5% |
| Terminal-Bench 4.1 CPU (58/59 paired) | Antigravity `Gemini 4 Neon` | 58 | 32/58 (55.2%) | 32/58 (55.2%) | 0 | $84.85 vs $87.58 (**−3.1%**) | 91.7% vs 92.2% |
| SWE-bench Verified (saturated; cost note, `nib@d2fc6ce`) | Codex `GPT-6.3 Astra` | 500 | 408/500 (81.60%) | 410/500 (82.00%) | −0.40 pp | $0.1306 vs $0.1898 (**−31.2%**) | see BENCHMARKS.md |

Notes:
- The Terminal-Bench 4.1 CPU cohort is now complete for the Codex pair (59/59). Earlier in
  [BENCHMARKS.md](../BENCHMARKS.md) it was paused at 36/59 (`20/36` vs `19/36`); the remaining 23
  tasks came in at `18/23` vs `16/23`. The cost figures above are the completed run; the paused
  run's cache gap (`92.1%` vs `96.9%`) is what the later prefix-preserving edits fixed.
- SWE-bench Verified is excluded from our headline claims as saturated. We report the paired
  500-task run only because it shows the cost side of the harness at scale: same raw Harbor score
  (`370/500` each), official rescore `−0.40 pp`, API cost `−31.2%`.

## How a result is verified

1. **Pre-registration and an integrity pass first.** Task cohorts, exclusions and success criteria
   are written down before a challenger runs. A Cheat Bench pass on synthetic tampered trajectories
   checks the auditor before any honest score is read (policy in [BENCHMARKS.md](../BENCHMARKS.md)).
2. **Actual token accounting.** Cost is observed usage priced at public API list rates
   (`uncached input + cache reads + cache writes + output`), so cache behaviour is visible in the
   dollar figure instead of being assumed. Cache hit %, wall time and median latency sit beside
   every pass rate.
   The meter's own arithmetic is shown in [usage-meter.md](usage-meter.md): two same-prefix Sail
   flex calls went from `$0.00056500` cold to `$0.00000225` warm (11,264 of 11,285 prompt tokens
   cached, 99.6% cheaper, recompute diff `$0.0`), and a real agent's lifetime meter (20,181,063 in /
   19,741,440 cached / 77,743 out) matched live `/v1/models` prices to `$0.03364260`, diff `$0.0`.
3. **Five-stage bug hunting, evidence at every stage.** When the harness itself is the target, a
   hunt runs `target → detect → validate → reproduce → patch`. Each stage writes structured
   evidence: the component and the invariant it must hold, the finding (file:line at a pinned
   commit), a runnable counterexample and a verdict, a reproduction (the failing test output), and
   the patch with the same check passing afterwards. Nothing counts as a finding because a model
   said so; it counts when the failing check is on disk.
4. **Append-only knowledge graph.** Those records are one JSON object per line, one new object per
   write, never edited or deleted. A later event with the same id supersedes an earlier one in
   snapshots, so the graph has a history instead of a mutable state. A commit watcher maps changed
   files back to the components they belong to and queues only the invariants that need re-checking.
5. **A fail-closed regression gate before promotion.** A harness change is promoted only if every
   effort's own frozen measure is not significantly worse: Wilson 95% CI of the pass rate, paired
   delta CI for scalar measures, cost per task at most 1.10× the incumbent, and fail-closed on
   missing rows, wrong measure ids, `n` below the minimum, missing cost, or `passes` outside
   `[0, n]`. On its first real run across five efforts it blocked two (one had `n=10` against a
   minimum of 20; one had no driver-sensitive measure yet), passed three and named one win. The
   same run found two fail-open paths in the gate's own code (a missing `cost_usd` skipped the cost
   check; `passes > n` crashed the interval instead of blocking). Both were reproduced with failing
   tests first and fixed.

## What we do not claim yet

- The gate's blocking efforts are open gaps, not passes: one has a partial task set, one has no
  frozen driver-sensitive measure yet. A waiver is recorded in the decision output, never silent.
- Multi-worker benchmark swarms (ten or more workers on the same benchmark) are not reported here.
  Published scores come from bounded paired runs.
- Claude Code pairs on Terminal-Bench 4.1 and CWE-Bench Public are partial while the subscription
  window resets; only the rows above are complete cohorts.

## Reproduce

- Paired harness runs and per-arm inputs: [BENCHMARKS.md](../BENCHMARKS.md), `bench/compare.sh`,
  `bench/footprint.sh`, `bench/compaction.py`.
- `nib`'s own transcript, meter and edit history are plain files under `.nib/agents/<name>/`, so a
  run's cost, cache hits and compaction steps can be audited after the fact
  ([docs/pricing-and-caching.md](pricing-and-caching.md), [docs/usage-meter.md](usage-meter.md),
  [docs/context-and-swarms.md](context-and-swarms.md)).
