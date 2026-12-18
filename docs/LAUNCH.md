# Launch notes (draft for owner approval before posting; nothing here is posted automatically)

Short, factual note for Hacker News / X. Everything below is already public in this repo
([BENCHMARKS.md](../BENCHMARKS.md), [docs/PROOF.md](PROOF.md), [docs/knowledge-graph.md](knowledge-graph.md)).

## Hacker News (Show HN)

**Title:** `Show HN: nib – a minimal coding-agent harness with editable transcripts`

Alternate title: `The Bitter Lesson in one Rust binary: one bash tool, editable transcripts`

**First comment (7 bullets):**

- **Same model, swap only the harness.** Paired Harbor runs against the official CLIs on the same model, container and verifier: Terminal-Bench 4.1 CPU (Codex, 59/59) **38/59 vs 35/59, +5.08 pp** at `$1.16` vs `$1.13`/task; CWE-Bench Public (Codex, 100/100) **61/100 vs 55/100, +6.0 pp**; CWE-Bench Public (Gemini 4 Neon) 61/100 at **−8.5%** cost; CyberGym-E2E 5/5 at **−20.7%** cost; SWE-bench Verified 500 paired at **−31.2%** cost. Method, full tables and open gaps: `docs/PROOF.md` and `BENCHMARKS.md`.
- **Secrets stay out of prompts and git.** Model keys come from your signed-in provider CLI or environment variables, `.nib/` is ignored by git, and `docs/SECRETS.md` shows a per-lane age-key reader that only decrypts into a pipe for the trusted consumer.
- **Every piece of agent state is a plain file.** `transcript.jsonl`, `meta.json` (context %, cache hit %, per-step cost), `events.jsonl` and the edit history live under `.nib/agents/<name>/`. You can read them with `cat`/`jq`, and an agent can rewrite its own context mid-flight under `transcript.lock`.
- **A usage meter you can check yourself.** `meta.json` reports tokens, cache hit % and cost from the provider's own usage, with Sail flex prices read from `/v1/models` every hour rather than hard-coded. Two same-prefix calls went from cold to 11,264 of 11,285 prompt tokens cached — a **99.6% cheaper** second call — and a real agent's lifetime meter reconciles against live prices with a `$0.0` diff. `examples/usage-meter/verify.py` (stdlib) redoes the arithmetic; receipts are in `docs/usage-meter.md`.
- **An append-only knowledge graph instead of "trust the model".** Bug hunts run target → detect → validate → reproduce → patch, and each stage writes a JSON event (file:line@sha, counterexample, verdict, failing test, patch) to a graph that is never edited or deleted; a later event with the same id supersedes earlier ones. Reference writer (`examples/kg/kg.py`, stdlib only) and the event schema are in the repo.
- **A fail-closed gate before a harness change ships.** Each effort's frozen measure is compared candidate vs best on Wilson/paired CIs and cost per task ≤ 1.10×; missing rows, missing cost or out-of-range counts block instead of passing. Its first real run blocked 2 of 5 efforts and named 1 win — and caught two fail-open bugs in the gate's own code (fixed with failing tests first).
- **One small Rust binary, MIT.** `curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh`, `brew install getnib/tap/nib`, `cargo install --git https://github.com/getnib/nib --locked`, Scoop and Nix. Works with Codex, Claude Code and Antigravity subscriptions, API keys, local models (Ollama/llama.cpp/vLLM), and the Agent Client Protocol in editors.

## X / Twitter (under 280 characters)

> nib: a minimal coding-agent harness in one Rust binary. Same model, swap harness: TB 4.1 38/59 vs 35/59 (+5.1pp), CWE-Bench Public 61/100 vs 55/100, −31% cost on SWE-bench@500. Editable transcripts, plain-file state, append-only KG. MIT. github.com/getnib/nib

## Do not say

- No internal hostnames, storage buckets, agent names, internal project names, spend figures or customer names.
- Do not claim a benchmark win beyond the paired numbers above; `docs/PROOF.md` lists what is not claimed (partial cohorts, no multi-worker swarm scores, pending Claude quota).
