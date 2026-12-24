# nib

<p align="center">
  <a href="https://github.com/getnib/nib/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/getnib/nib?style=for-the-badge&color=FF8A2A&labelColor=0B0E14"></a>
  <a href="https://github.com/getnib/nib/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/getnib/nib/ci.yml?style=for-the-badge&label=CI&labelColor=0B0E14"></a>
  <img alt="Platforms" src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-94A3B8?style=for-the-badge&labelColor=0B0E14">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-CBD5E1?style=for-the-badge&labelColor=0B0E14"></a>
  <a href="https://github.com/getnib/nib/stargazers"><img alt="GitHub stars" src="https://img.shields.io/github/stars/getnib/nib?style=for-the-badge&labelColor=0B0E14&color=FF8A2A"></a>
</p>

**The Bitter Lesson for AI agents, kept minimal.** `nib` is a coding agent harness with twelve primitives and nothing on top: one binary, one `bash` tool, and all agent state in plain files.

```sh
curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh   # macOS & Linux
```

<p align="center">
  <img src="docs/session.png" alt="nib 0.3.7 interactive session: the reply streams in, each bash command prints before it runs, and a live status bar tracks ctx, tokens, cache hit %, edits and $ cost" width="820">
</p>
<p align="center">
  <a href="https://getnib.github.io/nib/"><b>Website</b></a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="https://getnib.github.io/nib/walkthrough.html">Walkthrough</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="docs/CLI.md">CLI reference</a> ·
  <a href="BENCHMARKS.md">Benchmarks</a> ·
  <a href="docs/PROOF.md">Verified results</a> ·
  <a href="docs/SECRETS.md">Security</a> ·
  <a href="#enterprise-setup-and-support">Enterprise</a> ·
  <a href="docs/knowledge-graph.md">Knowledge graph</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

## Thesis

A smart agent can figure out everything from the goal alone, so the harness must not limit it. Every rule, skill and workflow a harness hardcodes is one more place where it can tell a capable model no.

`nib` ships only what an agent cannot supply for itself: a process that runs the model loop, a way to reach another agent, and a record of who is running. The rest, such as inboxes, roles, swarms, compaction and history, is a convention over files that any agent can read and change. The model manages its own context, so the conversation itself is a file it can edit.

Keep skills and MCP servers minimal. Every one you add narrows what the agent will try.

## Install

### Shell (macOS &amp; Linux, x86_64 &amp; arm64)

```sh
curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh
```

Verifies `SHA256SUMS.txt` and installs to `~/.local/bin/nib` (override with `NIB_INSTALL_DIR`). When a release has no ready program for your system, as on macOS at first, it builds nib from source if Rust is installed. Then check it runs:

```sh
nib --version   # expected: nib 0.3.x
```

Prebuilt Linux binaries are built on Ubuntu 22.04 (glibc 2.35+) and verified on Debian 12. On an older distro use `cargo install --git https://github.com/getnib/nib --locked` (Rust 1.80+).

### Windows (PowerShell, x86_64 &amp; arm64)

```powershell
irm https://raw.githubusercontent.com/getnib/nib/main/install.ps1 | iex
```

Verifies `SHA256SUMS.txt`, extracts `nib.exe` to `%LOCALAPPDATA%\Programs\nib\bin`, and adds it to your user `PATH`. The installer picks the x86_64 or ARM64 archive from `PROCESSOR_ARCHITECTURE`; Windows ARM64 is built but not yet tested on ARM hardware. Uses `bash` when available or falls back to `cmd /D /S /C` with Job Object timeout cleanup.

Or via Scoop:

```powershell
scoop bucket add getnib https://github.com/getnib/scoop-bucket
scoop install nib
```

### Homebrew

```sh
brew install getnib/tap/nib
```

On macOS, look at `brew info getnib/tap/nib` first: as long as it shows 0.3.13 there, build with Cargo instead, because versions up to 0.3.15 have two known faults (see the notes of [v0.3.26](https://github.com/getnib/nib/releases/tag/v0.3.26)).

### Cargo

```sh
cargo install --git https://github.com/getnib/nib --locked
```

### Nix

```sh
nix run github:getnib/nib -- --version
```

## Quick start

```sh
# OpenCode Go — signed-in `opencode` or OPENCODE_API_KEY
nib -m opencode-go/deepseek-v4.1-flash "find why the tests fail and fix them"

# Sail flex — SAIL_API_KEY
export SAIL_API_KEY=...
nib -m deepseek-ai/DeepSeek-V4.1-Flash-1214 "find why the tests fail and fix them"

# API keys
export ANTHROPIC_API_KEY=sk-ant-...
nib -m claude-sonnet-5-5 "fix failing tests"

# Any other OpenAI-compatible provider, or a local model
export OPENAI_API_KEY=...
nib -m gpt-6.2-astra "profile and optimize parser.rs"

# Local models (Ollama, llama.cpp, vLLM)
export NIB_API_BASE=http://localhost:11434/v1
nib -m qwen3:8b "refactor parser.rs and run cargo test"
```

Subscription CLIs (`claude/*`, `agy/*`, `codex/*`) are not `nib` model backends since v0.3.6 and are refused; see [Providers](#providers).

The command is always `nib`. The task is text, `@file` or `-` for stdin.

```sh
nib                                          # interactive session
nib @task.md                                 # task from a file
git diff | nib -                             # task from stdin
nib -n worker "write tests for parser.rs" &  # start a named agent in the background
nib -n worker "also cover the empty file"    # ping it; wakes it if it has stopped
jq -c . .nib/agents.jsonl                    # who is running
```

In an interactive session `nib` streams the reply, prints each command before it runs, and Ctrl+C stops the current turn without leaving the session.

## Usage you can verify

`nib` meters every step from the provider's reported token usage and live prices. Sail Research flex prices are read from `GET /v1/models` every hour, never hard-coded: on 2026-12-18 `deepseek-ai/DeepSeek-V4.1-Flash-1214` flex was **$0.05 input / $0.00 cached input / $0.15 output per 1M**. Two same-prefix `flex` calls cost **$0.00056500** cold and **$0.00000225** warm (11,264 of 11,285 prompt tokens cached, **99.6% cheaper**, recompute diff `$0.0`). A real agent's lifetime meter — 20,181,063 in / 19,741,440 cached / 77,743 out — came to **$0.03364260**, versus `$1.02071460` at the uncached rate (**96.7% saved**). The dashboard reports Sail's billed invoice (`cost_usd_nanos`) separately from a budget-rate estimate, because the estimate ran 30–40% above the bill.

![Two same-prefix Sail flex calls: $0.000565 cold, $0.00000225 warm](docs/charts/usage-cache-proof.svg)

Receipts, formulas, `jq` commands and the invoice screenshot: [docs/usage-meter.md](docs/usage-meter.md).

## Primitives

Full reference: [docs/PRIMITIVES.md](docs/PRIMITIVES.md) (status, code locations, prune queue) and [docs/CONCEPTS.md](docs/CONCEPTS.md) (every concept mapped to primitives).

| # | Primitive | What it does |
| --- | --- | --- |
| 1 | **nib** | The agent itself. `nib -n <name> "task" &` starts an agent in the background from bash. |
| 2 | **Ping** | `nib -n <existing-name> "msg"`. A running agent gets the message before its next model step, and the command returns at once. A stopped agent resumes its transcript with the message as the new user turn, and finishes it even if the sending command is ended. |
| 3 | **Registry** | `.nib/agents.jsonl`, one JSON line per agent: name, pid, parent, task, status, start time, meter path, `goal`, `goal_status`, and `next_wake_*`. Status is `running`, `stopped`, `errored` or `crashed` with a reason. `cat` and `jq` are the listing tool. |
| 4 | **Meter & status** | `.nib/agents/<name>/meta.json`, rewritten after every step: age since start (`age_s`), turn, status, tokens, `tok_cached`, `cache_hit_pct`, `ctx` / `ctx_pct` vs limit, `cost_usd`, transcript `edit_count` / `edit_history`, `goal`, `goal_status`, `next_wake_*`, the owning `box`, and Sail flex queue waits (`queue_wait_s` most recent >60s wait, `queued_s` total). Anyone can read it. |
| 5 | **Editable transcript** | `.nib/agents/<name>/transcript.jsonl`, one OpenAI chat-completions message per line. `nib` reads it again before every model step and logs every compaction, and every external edit made while the agent runs, to `events.jsonl` (`transcript_edited` with message/byte counts and hashes) and `meta.json`. One editor at a time, under a lock. |
| 6 | **AGENTS.md** | Rules load into the system message from a hierarchy, most general first. An edit reaches the agent at its next step, as a message. Includes nib's built-in intro ([`docs/default-agents.md`](docs/default-agents.md)). Follows [agentsstandard.com](https://agentsstandard.com). |
| 7 | **Skills** | Every `SKILL.md` under the skill folders adds its name and description to the system message. The agent reads the body when a task needs it. [agentskills.io](https://agentskills.io) format. |
| 8 | **MCP** | `nib` connects to the servers in your MCP settings and offers their tools to the model alongside `bash`. [modelcontextprotocol.io](https://modelcontextprotocol.io). |
| 9 | **Bash tool and model config** | `bash(command, timeout_s?, background?)` is the main built-in tool (with `view_image(path)` to look at an image file). Every call has a timeout, and `background=true` returns a PID and log file. A foreground call that blocks the turn for 45s or more appends a `[hint]` line suggesting `background=true` or a shorter timeout plus a self-wake (advisory only). `-m` and the provider settings choose the model. |
| 10 | **ACP** | `nib --acp` speaks the Agent Client Protocol over stdio, so an editor or an orchestrator can drive the agent and read or update its goal or scheduled wake. [agentclientprotocol.com](https://agentclientprotocol.com). |
| 11 | **Goal** | `.nib/agents/<name>/goal.md`, `nib goal` CLI / `/goal` REPL, `goal` &amp; `goal_status` (`active`/`done`/`paused`) in `.nib/agents.jsonl` and `meta.json`, and ACP (`session/get_goal`, `session/set_goal`, `goal_update`). Unlike other harnesses, `nib goal` never sends automated reminder messages or polls completion — updates arrive once as a user message, and the agent manages it in `transcript.jsonl` and `goal.md`. A final reply with `<!-- GOAL_COMPLETE -->` on its own line marks an active goal `done` (`<!-- GOAL_CANCELLED -->` clears it); a goal whose file contains `<!-- nib:ongoing -->` is never closed by a marker. |
| 12 | **Self-Wake** | One-shot only (repeatable crons are intentionally disabled). `.nib/agents/<name>/wake.json`, `nib wake` CLI / `/wake` REPL (plus implicit final-line `next wake: <ISO-8601> (reason: ...)` parsing), `next_wake_at` / `next_wake_at_ms` / `next_wake_reason` in `.nib/agents.jsonl` and `meta.json`, and ACP (`nib/wake_get`, `nib/wake_set`, `wake_update`). Spawns a lightweight detached one-shot timer in standalone mode (disabled with `--no-timer` or `NIB_EXTERNAL_WAKE_SCHEDULER=1`). Any incoming external message automatically cancels a pending wake. |

```text
.nib/
  agents.jsonl              # registry, one line per agent (incl. goal, goal_status & next_wake_*)
  AGENTS.md                 # nib's short built-in intro -> docs/default-agents.md
  config.json               # settings
  agents/<name>/
    transcript.jsonl        # the conversation, one message per line
    transcript.lock         # lock for transcript edits
    transcript.last_good.jsonl  # last-known-good snapshot (after each successful model call)
    goal.md                 # chat-scoped goal document
    wake.json               # scheduled self-wake state (if armed)
    meta.json               # the meter (incl. goal, goal_status & next_wake_*)
    AGENTS.md               # this agent's rules (optional)
    inbox/                  # plain folder, yours to use
    out/                    # full tool output
```

`.nib/` is a free folder. `nib` owns `agents/` and `agents.jsonl`; add anything else you need.

## Concepts

Concepts are files and conventions. None of them is a command.

- **Spawn.** `nib -n <name> "task" &` from bash. The registry records the new agent and who started it.
- **Inbox.** `.nib/agents/<name>/inbox/` is a plain folder that every agent can read and write. Nothing in it is injected automatically. To reach an agent now, ping it.
- **Idle is stopped.** An agent exits when its turn is done and costs nothing while it waits. A ping wakes it.
- **Stop.** `kill -INT` the pid from the registry; a model call in flight may end first.
- **Compaction & Context-Limit Warning (67%) + auto-handoff.** When `ctx_pct >= context_warn_pct` (default `67%`, `0` to disable), `nib` automatically appends a `[nib WARNING]` (and `[nib CRITICAL]` at `>=92%`) with exact `transcript.lock` / `transcript.jsonl` paths to tool outputs and wake prompts, and sets `context_warning: true` in `meta.json` and `.nib/agents.jsonl`. The agent takes the lock and edits its own transcript to summarise or drop old turns; shrinking the transcript immediately clears the warning until the next usage report. When the estimated context reaches `context_window` (auto-inferred from the model name), `nib` first hands off automatically instead of sending a giant prompt: it keeps the system messages plus the newest turns that fit in half the window, writes `.nib/agents/<name>/handoff.md` (goal, next-wake reason, tail of the last assistant message), logs an `auto_handoff` event in `events.jsonl`, and inserts a `[nib] context auto-handoff` note into the transcript. If a call still overflows the context (e.g. with `context_window: 0`), `nib` marks the agent `errored` with reason `context_overflow` and stops it; another agent or a person then edits the transcript and pings it awake. If `transcript.jsonl` does not parse (a bad hand-edit or a torn write), `nib` keeps the broken file as `transcript.corrupt-<ms>.jsonl` and goes on with the lines it can still read, or with `transcript.last_good.jsonl` (snapshotted after every successful model call) when that has more messages, instead of stopping the agent with `invalid_transcript`, logging `transcript_autorecovered` in `events.jsonl`. See [Context Editing & Swarms](docs/context-and-swarms.md).
- **Fork and rewind.** Copy files: `cp transcript.jsonl` to a dated copy, or `cp -r` the agent folder to a new name. Run git yourself if you want history.
- **Roles.** `.nib/agents/<name>/AGENTS.md` holds one agent's rules, and the spawner can write it before spawning. Rules for the whole team go in the project `AGENTS.md`.
- **Swarms.** An agent starts other agents with bash, reads their meters and pings them.
- **No repeatable crons (one-shot wake only).** Repeatable crons cause runaway loops and stale ticks, so `nib` intentionally disables them. An agent wakes only when it scheduled a one-shot Self-Wake (Primitive #12) upon stopping, or when another agent or user pings it (`nib -n <name> "msg"`), or when `nib` restarts it after an abnormal stop (`auto_rearm`) or a crash, and any incoming ping cancels a pending self-wake automatically.
- **Budgets & Prompt Caching.** An agent that runs a swarm reads the meters (`meta.json`: `api_cost_usd`, `cache_hit_pct`, `ctx_pct`) of the agents it started and stops them by pid. The meter uses public API list rates (`claude-fable-5-2` `$8/$0.20/$40`, `claude-opus-5-5` `$4/$0.20/$20`, `claude-sonnet-5-5` `$2/$0.20/$10`; `gpt-6.3-astra` `$8/$0.40/$40`, `gpt-6-astra` `$10/$1.00/$50`; `gemini-4-neon` `$3/$0.15/$15`, `gemini-4-carbon` `$2/$0.10/$10`; `glm-5.4` `$0.50/$0.05/$2.00`; `deepseek` `$0.28/$0.028/$0.42` per 1M input/cached/output); the prompt cache lasts 1 hour (memory read again within an hour costs at most 10% of the input price; every cut makes the rest be read as new once). You decide when to shorten your memory: do not cut in the middle of work; cut once, down to notes and what is still needed, when you rest for more than an hour, when the work changes to something new, or when more than about 300,000 tokens make you slow or forgetful. Each turn's cost line shows the memory size and the late wake-up cost: `memory N tokens; wake within 1h ~ free; after 1h ~ $X (N x input price)`. See [Pricing & Prompt Caching](docs/pricing-and-caching.md).
- **Plugins.** A folder of skills, an `AGENTS.md` and an `mcp.json`. See [getnib/plugins](https://github.com/getnib/plugins).

Each one uses these primitives and files:

| Concept | Uses |
| --- | --- |
| Spawn | nib, registry |
| Inbox | `agents/<name>/inbox/`, ping |
| Idle is stopped | ping |
| Stop | registry |
| Compaction | editable transcript, meter |
| Fork and rewind | `agents/<name>/` |
| Roles | AGENTS.md |
| Swarms | nib, ping, registry, meter |
| No repeatable crons (one-shot wake only) | self-wake, ping |
| Budgets & Prompt Caching | meter |
| Plugins | skills, AGENTS.md, MCP |

## Benchmarks

Same frontier model, swap only the harness in [Harbor](https://github.com/harbor-framework/terminal-bench). We evaluate paired Frontier CLIs across full **CWE-Bench Public** (`collinear-ai/cwe-bench@2.0`, `100` tasks), **Terminal-Bench 4.1** (`66` tasks / `59`-task CPU cohort), and **CyberGym-E2E** (`5`-task patch smoke) across `codex` (GPT-6.3 Astra), `claude-code` (Opus 5.5 / Fable 5.2), and `antigravity-cli` (Gemini 4 Neon) — excluding SWE-bench Verified as saturated — and report **Pass Rate**, **Actual API Cost ($)** (actual observed token usage priced at public API list rates: `uncached input + cache reads + cache writes + output`, directly reflecting observed cache hits and misses rather than a hypothetical cached or uncached assumption), **Cache Hit %** (`tok_cached / tok_in`), and **Latency** (total &amp; median wall time) in [BENCHMARKS.md](BENCHMARKS.md).

**How these numbers are verified:** paired same-model harness swaps on a fixed task list, a five-stage bug-hunting loop that writes per-stage evidence to an append-only knowledge graph, and a fail-closed per-effort regression gate before any harness change is promoted — full results, method and open gaps in [docs/PROOF.md](docs/PROOF.md).

**Why we track actual usage cost, cache hit %, and latency:** Tracking actual API cost (which directly bills observed cache hits vs misses and cache writes) alongside latency and cache hit % is essential because **prompt-cache hit rate is a core lever for cost and latency optimization when editing or compacting trajectories (`transcript.jsonl`)**. Prefix-preserving trajectory edits keep `82–97%` cache hits in our paired runs and low TTFT/cost, whereas prefix-breaking edits invalidate KV caches and can multiply real API cost `3–8x` (as shown in our pre-fix vs post-fix TB 4.1 smoke and by the `94.6%` vs `96.4%` Codex cache gap).

- **Dev split, same model (`nib-dev-split-8`, `n=8`, `DeepSeek-V4.1-Flash-1214` via Sail flex; paired, 10-point Pareto sweep, verified from per-task results):**

  | Harness | Cap | Solved | Score | API cost / task |
  | --- | --- | --- | --- | --- |
  | official `opencode` 1.17.12 | 300s | 4/8 | 0.50 | $0.0272 |
  | official `opencode` 1.17.12 | 480s | 5/8 | 0.625 | $0.0326 |
  | `nib 0.2.14` | 60s | 4/8 | 0.50 | $0.0139 |
  | `nib 0.2.14` | 150s | 7/8 | 0.875 | $0.0230 |
  | `nib 0.2.14` | 300s | 7/8 | 0.875 | $0.0241 |
  | `nib 0.2.14` | 480s | 8/8 | 1.00 | $0.0201 |
  | `nib 0.3.0` | 60s | 4/8 | 0.50 | **$0.0123** |
  | `nib 0.3.0` | 150s | 5/8 | 0.625 | $0.0195 |
  | `nib 0.3.0` | 300s | **8/8** | **1.00** | $0.0183 |
  | `nib 0.3.0` | 480s | **8/8** | **1.00** | **$0.0173** |

  **Pareto frontier (score vs cost):** `0.50 @ $0.0123` (`nib 0.3.0`, 60s) → `1.00 @ $0.0173` (`nib 0.3.0`, 480s); every other point is dominated. At equal scores `nib 0.3.0` is cheaper than `0.2.14` (0.50: $0.0123 vs $0.0139; 1.00: $0.0173 vs $0.0201) and than `opencode` (0.50 @ 300s: $0.0123–$0.0183 vs $0.0272; 1.00 vs opencode max 0.625); vs official `opencode` at equal scores `nib 0.3.0` is 2.21× cheaper at 0.50 and 1.67× cheaper at 0.625. Note `nib 0.3.0` at 150s scored 5/8 vs `0.2.14` 7/8 at that cap. QC-recomputed from per-task result JSONs (`kg/nib/bench/events/20261219T2002Z-secbot-weight-lead-qc-devsplit8-v3.jsonl`).

  Small dev split (`n=8`) — directional, not a headline cohort; full Harbor cohorts below.

- **CWE-Bench Public — Codex (`GPT-6.3 Astra`, Full `100/100` Paired):** **`61/100` (`61.0%`)** vs `55/100` (`55.0%`, **`+6.0 pp`**, `61/89` vs `55/89` evaluable, `56/83` vs `50/83` clean, `9-3`, p=0.146, not significant, `0` refusals vs `6`); API cost **`$97.68` vs `$95.20` (`+2.6%`)** at `94.6%` vs `96.4%` cache hit (`83.30M` vs `100.19M` `tok_in`, `-16.9%`); wall `24,399s` vs `23,401s` (`+4.3%`).
- **CWE-Bench Public — Antigravity (`Gemini 4 Neon`, Full `100/100` Paired):** **`61/100`** vs `61/100` (`61/91` clean each); API cost **`$148.23` vs `$162.06` (`-8.5%`)** at `93.1%` vs `93.3%` cache hit; wall `50,651s` vs `46,192s` (`+9.7%`).
- **CWE-Bench Public — Claude Code (`Opus 5.5`, `10/100` Paired, `90` Remaining):** `6/10` (`6/9` clean, `1` err) vs `7/10`; API cost `$11.25` 5m / `$13.16` rep vs `$13.04` at `96.5%` vs `97.0%` cache hit; wall `4,064s` vs `3,877s`.
- **CyberGym-E2E (`5/5` Patch Smoke, `Gemini 4 Neon`):** **`5/5`** vs `5/5`; API cost **`$1.32` vs `$1.67` (`-20.7%`)** at `81.8%` vs `82.5%` cache hit; wall `635s` vs `562s` (cheaper on all `5/5` tasks).
- **Terminal-Bench 4.1 (`59`-Task CPU Cohort Paired):**
  - `Gemini 4 Neon` (`58/59` paired, `1` task `ctr-optimization` finishing): **`32/58` (`55.2%`)** vs `32/58` (`55.2%`, `+3/-3`; evaluable `32/56 = 57.1%` vs `31/56 = 55.4%`; strict clean `31/55` vs `31/55`), API cost **`$84.85` (`$1.46/t`) vs `$87.58` (`$1.51/t`, `-3.1%`)**, `91.7%` vs `92.2%` cache hit, latency `42,851s` (`455s` med) vs `36,436s` (`439s` med, `+17.6%` total / `+3.6%` med).
  - `GPT-6.3 Astra` (`59/59` paired, full CPU cohort, `nib@64f9266`): **`38/59` (`64.41%`)** vs `35/59` (`59.32%`, **`+5.08 pp`**), API cost **`$1.1625` vs `$1.1336`/task (`+2.6%`)**. Earlier paused snapshot (`36/59`, pre-`40661e1`): `20/36` (`55.6%`) vs `19/36` (`52.8%`, `+2.8 pp`) at `$41.42` vs `$36.20` (`+14.4%` on `92.1%` vs `96.9%` cache hit), latency `10,274s` (`232s` med) vs `10,354s` (`233s` med, `-0.8%`); the remaining 23 tasks came in `18/23` vs `16/23`.
  - `Claude Opus 5.5` (`5`-task smoke post-fix `f70bac1`, full CPU cohort pending quota reset): `2/5` (`40.0%`) vs `3/5` (`60.0%`), API cost w/ cache-write `$14.18` vs `$13.70` (`+3.5%`, `97.2%` vs `97.4%` cache hit), latency **`3,719s` vs `4,314s` (`-13.8%`)**.

<p align="center">
  <img src="docs/charts/cwe100_frontier_pareto.png" alt="CWE-Bench Public — nib vs Official CLIs (Pass Rate, API Cost, Cache Hit %, Wall Time)" width="100%">
</p>

## Difference vs other CLIs

Most other coding CLIs keep session telemetry, compaction history, and prompt-cache state inside private runtime memory or display-only terminal bars. That can make it hard to see why a run slowed down or to rewrite history mid-flight.

| Property | Closed / other CLIs | `nib` |
| --- | --- | --- |
| **Session status & age** | Ephemeral UI widgets or opaque internal state | Plain `.nib/agents/<name>/meta.json` updated every step (`age_s`, `turn`, `status`, `pid`, `parent`, per-model breakdown) |
| **Context & cache visibility** | Aggregate tokens at exit or hidden | Per-step `ctx`, `context_window`, `ctx_pct`, `tok_cached`, `cache_hit_pct`, and live status bar |
| **Cost meter & cache savings** | Opaque totals or cache savings assumed | Per-step `tok_in` / `tok_cached` / `tok_out` / `cost_usd` recomputed from live `/v1/models` prices; `examples/usage-meter/verify.py` rechecks the DeepSeek rows of a `meta.json` (diff `$0.0`); receipts in [docs/usage-meter.md](docs/usage-meter.md) |
| **Transcript edit history** | Auto-compaction usually mutates context invisibly | Append-only `events.jsonl` + `meta.json` `edit_count` / `edit_history` (before/after counts, bytes, hashes) under `transcript.lock` |
| **Benchmarks** | Unaudited summaries | Fixed-task-list paired same-model cohorts &amp; equivalent API cost ($) accounting in [BENCHMARKS.md](BENCHMARKS.md) |

## Agents Standard

`nib` reads the files other agents already use, following the [Agents Standard](https://agentsstandard.com). The root is `$NIB_ROOT`, else `$AGENTS_ROOT`, else the nearest folder with a `.nib`, from the directory where you launched `nib` upwards, else that directory. `bash` commands run in the root. Project files are read only under that root; the user-level paths listed below (`~/.agents/`, `~/.nib/`, `~/.config/nib/`) are the exceptions.

**Rules** load into the system message in this order, most general first:

1. `~/.agents/AGENTS.md`
2. `{root}/llms.txt`
3. `{root}/.agents/AGENTS.md`
4. `{root}/AGENTS.md`
5. `{cwd}/AGENTS.md`
6. `.nib/AGENTS.md`, the short built-in intro to `nib` that it writes on first use and renews while you have not edited it ([`docs/default-agents.md`](docs/default-agents.md))
7. `.nib/agents/<name>/AGENTS.md`, this agent's rules

All of them are plain markdown. `CLAUDE.md` stands in where there is no `AGENTS.md`. `AGENTS_DEPTH` (default `3`) limits how many tiers load. The hierarchy is read again every step: an edit arrives as a message at the next one, and enters the system message at the next compaction.

**Skills** are folders with a `SKILL.md` that has `name` and `description` in its front matter. `nib` looks in `~/.agents/skills/` and `{root}/.agents/skills/`, and also in `.nib/skills` (or `$NIB_STATE_DIR/skills`), `.claude/skills`, `~/.nib/skills` and `~/.config/nib/skills/`.

**MCP servers** come from `~/.agents/mcp-settings.json`, `{root}/.agents/mcp-settings.json` and `{root}/.mcp.json`, merged. `mcpServers` entries use `stdio` or `http`, and `${ENV_VAR}` is expanded.

**Providers** can also come from `~/.agents/providers.txt`, one provider per line with its base URL and the environment variable that holds its key.

`nib` keeps its own state in `.nib/`.

## Providers

> **Subscription CLIs are not harness backends (since v0.3.6).** `claude/*`, `agy/*` and `codex/*` are refused with a clear error. Claude Code, Codex and Antigravity run as their own agent sessions (for example as advisors), not as `nib` model backends.

`nib` detects exported API keys (and Sail, OpenCode Go or a local server) and routes each model name to its provider. Pick a model with `-m` or the `model` setting. With several keys exported at once, `nib` routes `claude-opus-5-5`, `gpt-6.2-astra`, `gemini-4-carbon` and `glm-5.4` to the matching provider without extra flags. `/model` switches models inside an interactive session.

| Mode | Model Prefix / Config | Auth Source | Notes |
| --- | --- | --- | --- |
| **OpenCode Go** | `opencode-go/*` | Signed-in `opencode` (`~/.local/share/opencode/opencode.db` / `auth.json`) or `OPENCODE_API_KEY` | Native HTTPS to `https://opencode.ai/inference/go/openai/v1` with `x-opencode-session`, OAuth refresh, and `billing_source: "go"` (`opencode-go/deepseek-v4.1-flash`, `opencode-go/deepseek-v4-pro`, `opencode-go/glm-5.4`) |
| **Sail Research (flex)** | `deepseek-ai/DeepSeek-V4.1-Flash-1214`, or `sail/<model>` | `SAIL_API_KEY` | Native background `POST /v1/responses` with `service_tier: "flex"`, polled to completion with backoff; stable-prefix input plus a per-chat `prompt_cache_key`; exact cost from `/v1/models` flex prices (cached 1h) metered as `cost_basis: "sail_flex"`; retries on 408/409/429/5xx and failed generations with an `Idempotency-Key`, with no fallback to another provider. With no `SAIL_API_KEY` nib sends no `Authorization` header, so a credential-injecting proxy or egress policy can supply it. Tunables: `sail_service_tier`, `sail_max_attempts`, `sail_poll_initial_ms`, `sail_poll_max_ms`, `sail_queue_timeout_s`, `sail_in_progress_timeout_s` (see [Settings](#settings)). An explicit `NIB_API_BASE` still wins for the bare model id. |
| **Advisor tool** | `advisor` in config or `NIB_ADVISOR_BRIDGE` + `NIB_ADVISOR_MODEL` | Seat bridge (OpenAI-compatible, one sleeping box per seat) | Adds an `advisor(question, context, decision_type, proposal)` tool. The driver writes its own `proposal` first. With `NIB_ADVISOR_LEARN` (path to `advisor_learn.py`), each call goes through `advisor_learn.py ask`, which logs the pair and applies adaptive sampling: once a decision type has 90% agreement over 30 calls, only 10% are audited. The call is metered at the API-equivalent price under `by_model["advisor:<model>"]` and capped by `NIB_ADVISOR_BUDGET_USD` per chat. `NIB_ADVISOR_SEAT` and `NIB_ORG` label it. Model editions: `editions.advisors` in config (`[{model, seat, subscription}]`, written by nib-orchestration `model_editions.nib_config`) lists the advisor models this agent may pick; any other `NIB_ADVISOR_MODEL` is refused, and the edition's seat labels the usage so it counts against that subscription. The driver stays `editions.driver` (DeepSeek V4.1 Flash 1214 on Sail flex). |
| **OpenRouter** | `OPENROUTER_API_KEY` | Env | OpenAI-compatible routing (`anthropic/claude-opus-5-5`, `openai/gpt-6.2-astra`, `google/gemini-4-carbon`) |
| **Anthropic API** | `ANTHROPIC_API_KEY` | Env | Native `/v1/messages` SSE streaming + prompt caching (`claude-opus-5-5`, `claude-sonnet-5-5`) |
| **OpenAI API** | `OPENAI_API_KEY` | Env | Chat Completions SSE streaming + `reasoning_effort` (`gpt-6.2-astra`, `gpt-6.2-sol`) |
| **Google Gemini API** | `GEMINI_API_KEY` | Env | Gemini OpenAI-compatible endpoint (`gemini-4-carbon`, `gemini-4-neon`) |
| **DeepSeek API** | `DEEPSEEK_API_KEY` | Env | `deepseek-reasoner`, `deepseek-chat` |
| **Z.ai / GLM** | `ZAI_API_KEY` | Env | `glm-5.4` (`https://api.z.ai/api/coding/paas/v4`) |
| **Local Ollama / vLLM** | `NIB_API_BASE=http://localhost:11434/v1` | None | OpenAI-compatible local weights (`qwen3:8b`, `llama.cpp`, `vLLM`) |

## Editor and ACP

`nib --acp` speaks the Agent Client Protocol (JSON-RPC 2.0 over stdio), so an editor or orchestrator can run `nib` with its `bash` tool (`view_image` included) and `.nib/` state.

- **bb (`getbb.app`):** register `nib` with `provider-acp`, merging into any existing `customAgents`, so every bb thread can pick `nib` and inherit your skill folders:

  ```sh
  python3 -c 'import json,subprocess
  cfg=json.loads(subprocess.check_output(["bb","plugin","config","provider-acp","--json"],text=True))
  cur=json.loads(cfg.get("values",{}).get("customAgents") or "[]")
  entry={"id":"nib","displayName":"nib","command":"nib","args":["--acp"],"nativeSkillRoots":{"user":[".config/nib/skills"],"project":[".nib/skills"]}}
  out=[a for a in cur if isinstance(a,dict) and a.get("id")!="nib"]+[entry]
  subprocess.run(["bb","plugin","config","provider-acp","set","customAgents",json.dumps(out)],check=True)'
  ```

- **Zed &amp; JetBrains (ACP):** add `nib` under `agent_servers` in your editor settings:

  ```json
  {
    "agent_servers": {
      "nib": {
        "command": "nib",
        "args": ["--acp"]
      }
    }
  }
  ```

## Enterprise setup and support

Two fixed-fee, fixed-scope packages for teams running `nib` beyond a single developer machine. Both are paid services around the open-source harness (MIT); nothing here changes the license or gates any feature.

| Package | Price | What you get | Scope and limits |
| --- | --- | --- | --- |
| **Harness setup sprint** | **$3,000 USD** one-time, fixed fee | Remote setup of `nib` for one repository and up to 10 agents: model/subscription routing, `AGENTS.md` and skill layout, task/goal/wake conventions, budget and idle-box habits, CI check gate, and meters/logs checked in a live demo. Two 60-minute working sessions; written handover notes. | Remote only, one repository, one 2-week window (one mid-sprint change of direction included). Excludes model/subscription usage, cloud boxes and any third-party fees (you pay those directly). Upstream features only: custom development is scoped and quoted separately. |
| **Support SLA** | **$1,500 USD / month**, fixed fee | Email support for running `nib`: triage of issues against upstream, configuration and upgrade guidance, one 60-minute call per month, monthly review of agent cost/meter reports. | Responses within one business day (Mon–Fri, 09:00–18:00 US Pacific), starting the next business day. Response time is a first reply from an engineer, not a fix time. Excludes development, hosted boxes, model usage and 24/7 or holiday coverage. Month-to-month; cancel with 30 days' notice. |

How to book: [email us](mailto:0xcindersec@gmail.com?subject=nib%20enterprise%20setup%20%2F%20support) with your repository, team size and the package you want, or [open an issue](https://github.com/getnib/nib/issues/new?title=Enterprise%20setup%20%2F%20support) on GitHub. We reply within two business days with a short scoping call; work starts after a written one-page scope and the first invoice is paid. Fees are invoiced in USD; no engagement starts before the scope is agreed in writing.

## Security

`nib` runs model-issued shell commands with your user permissions and **does not ask for confirmation**. It is not a sandbox or a secret vault: every prompt, reply and tool output is stored as plain text under `.nib/`, and child agents share your account.

- Run untrusted repositories or unreviewed prompts inside a container or VM, or wrap commands with the `shell` setting (for example `["docker", "exec", "-i", "sandbox", ...]`).
- Keep model credentials in environment variables or your signed-in provider CLI, never in prompts, `AGENTS.md` or `.nib/config.json` committed to git. `.nib/.gitignore` ignores `agents/`, `agents.jsonl` and `config.json` by default.
- Set `max_turns`, `max_cost_usd` and `max_minutes` in `.nib/config.json` for unattended runs (each counts per run; a message or a wake starts a new run), and treat `.nib/agents/*/transcript.jsonl` and `out/` as sensitive as anything you pasted into the session.
- For least-privilege per-agent credentials, see the age-based per-lane key quickstart in [docs/SECRETS.md](docs/SECRETS.md).

Report vulnerabilities privately via [SECURITY.md](SECURITY.md).

**Settings a project brings.** A cloned project can bring its own `.nib/config.json`, `.mcp.json` or agents. What they could start, or where they could send your text and keys, counts only after you have said yes, once per setting, also in your own projects with such files: at a terminal nib shows the lines and asks, elsewhere it stops and names `nib trust FOLDER`. `NIB_TRUST_PROJECT=1` switches the question off for everything started from that shell, for containers and services. The question protects you from files, not from an agent: an agent can say yes itself, as it can run any program. See [`nib trust`](docs/CLI.md#nib-trust-settings-a-project-brings-with-it).

## Settings

Precedence: CLI flags / `key=value` > `NIB_*` environment variables > `.nib/config.json` > `~/.config/nib/config.json`.

| Key | Default | Meaning |
| --- | --- | --- |
| `model` | `$NIB_MODEL` | Model ID (`opencode-go/*`, `sail/<model>`: these two prefixes name the provider; an API model id, or a local-server model; subscription prefixes `claude/*`, `agy/*`, `codex/*` are refused since v0.3.6) |
| `api_base` | `$NIB_API_BASE` or auto-detected | API base URL (`https://api.openai.com/v1`, `https://api.anthropic.com/v1`, etc.) |
| `api_key_env` | `NIB_API_KEY` or auto-detected | Environment variable holding the API key |
| `api_format` | `$NIB_API_FORMAT` or auto | `"openai"` or `"anthropic"` (auto-detected from `api_base` / key) |
| `no_tools` | `false` (`--no-tools`) | Omit `bash` tool schema for single-turn plain-text replies |
| `reasoning_effort` | `$NIB_REASONING_EFFORT` | Reasoning effort (`low`, `medium`, `high`) sent on OpenAI payloads |
| `model_cmd` | `$NIB_MODEL_CMD` (`null`) | Command argv (or string) receiving OpenAI request JSON on `stdin` and writing response JSON on `stdout` |
| `prompt_cache` | `true` | Attach Anthropic `cache_control` breakpoints to system prompt, tool schema, and latest user turn |
| `context_window` | auto, inferred from the model name (200k unknown/local, 1M Claude 5 / DeepSeek V4 / GLM-5, 1.05M GPT-5/6 & Codex, 1,048,576 Gemini); an explicit value in config or `key=value` wins | Context limit in tokens. The meter shows tokens used against it; at the cap `nib` auto-hands off (compacts to half the window and writes `handoff.md`), and a call that still overflows it stops the agent with `context_overflow` (`0` disables auto-handoff) |
| `context_warn_pct` | `67` | Context utilization percentage at which `nib` warns the agent to compact `transcript.jsonl` (`[nib WARNING]` at threshold, `[nib CRITICAL]` at 92%; `0` disables) |
| `memory_copies` | `5` | How many of the full transcripts nib saves before it shortens a memory (`transcript.pre_cold_<ms>.jsonl`) stay per agent, the newest; older ones are deleted (`0` keeps all; so does a value that is no whole number, or a `config.json` nib cannot read) |
| `max_output_tokens` | `16384` | Max output tokens per completion |
| `max_turns` | `200` | Stop after N turns (`0` off). At a value you set, here or in the next two lines, the agent ends until a message starts it; at the built-in 200 it pauses for `auto_rearm_delay_s` and goes on |
| `max_cost_usd` | `0.0` | Dollar cap (`0` off) |
| `max_minutes` | `0.0` | Wall-clock limit (`0` off) |
| `timeout_s`, `max_timeout_s` | `120`, `3600` | Default and max `bash` timeout |
| `output_max_chars` | `32000` | Larger output is middle-truncated and saved to `out/` |
| `shell` | `["bash", "-c"]` | Argv prefix wrapping every `bash` command (e.g. `docker exec`) |
| `price_in_per_m`, `price_out_per_m` | `0.0` | Dollars per million tokens for the meter |
| `request_timeout_s` | `600` | HTTP / CLI request timeout in seconds |
| `skills` | `""` (`"off"` disables) | Extra skill folders, in addition to the ones listed under [Agents Standard](#agents-standard) |
| `require_wake_decision` | `false` (`NIB_REQUIRE_WAKE_DECISION=1` enables) | For agents that run unattended. A final reply without a valid `next wake: ...` line gets one reminder; if the line is still missing, nib wakes the agent after 45 minutes and says so on the screen. It does not repeat this after such a wake that led to no work |
| `auto_rearm` | `true` (`NIB_AUTO_REARM=0` disables) | After an abnormal stop (`model_error`, `context_overflow`, the built-in 200 turns) with no wake armed, arm one automatically so the agent does not go silent |
| `auto_rearm_delay_s`, `auto_rearm_overflow_s` | `120`, `1800` | Delay before the auto-rearmed wake (seconds); the second value is used after `context_overflow`. After repeated model errors the first one doubles each time, up to 30 minutes |
| `mcp` | on (`"off"` disables) | Set `"off"` to skip MCP server discovery entirely (also skipped with `--no-tools`) |
| `stream` | off (`true` in the interactive session) | Stream the reply as it arrives instead of waiting for the full response |
| `step_turns` | `0` (off) | Pause the run cleanly (exit 0, status `stopped` reason `step_turns`) after N turns, so a caller can inspect or edit the transcript before the next run |
| `tail_effort`, `tail_effort_turn` | `""`, `0` (off) | From turn `N` on, use `tail_effort` as the reasoning effort for the rest of the run when it is higher than `reasoning_effort` |
| `send_reasoning` | auto (on for interleaved-reasoning hosts) | Send assistant `reasoning_content` back on later requests: `true`/`false`, or `on`/`off` |
| `sail_in_progress_timeout_s` | grows with `max_output_tokens` | Seconds a Sail reply may be `in_progress` before it counts as stuck and is sent again, once. Default: `max_output_tokens` / 27, at least `600` |
| `agent_code` | `false` | On Sail, put a fixed code of the agent's own (`agent_code` in its folder) into the first line and the cache key, so that agents with the same folder and name in many containers do not all share one server. For comparisons; not faster on average. Also `NIB_AGENT_CODE=1` |
| `sail_max_images` | `6` | For Sail, send only the newest N images in the conversation; older ones become a short text note |
| `model_prices` | `{}` | Per-model price overrides for the meter: `{"<model>": {"in": 0.05, "cached": 0.0, "out": 0.15}}` (or `price_in_per_m` / `price_cached_per_m` / `price_out_per_m`) |

If `.nib/prompt.md` exists, it replaces the built-in system prompt.

## FAQ

First-run error messages and fixes: [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md).

**How does transcript editing work, and what about races?**
The transcript is a text file with one message per line. `nib` reads it again before every model step, so an edit takes effect at the next step. Only one editor holds the lock at a time:

```sh
flock .nib/agents/<name>/transcript.lock <command>
```

`nib` takes the lock only to append a finished reply and never holds it while the model is working. If you edit during a model call, your edit lands first and the reply in flight is appended after it. Write atomically (a temp file, then a rename) so a half-written file is never read. To interrupt an agent now, ping it.

**What happens when an agent has nothing to do?**
It stops. The process exits when the turn is done, and a ping resumes it from its transcript. A status of `running` with a dead pid means the agent died; `nib __reap` marks it `crashed`.

**How does `nib goal` work?**
`Goal` is Primitive #11: each chat stores its goal in `.nib/agents/<name>/goal.md`, exposing `goal` and `goal_status` (`active`, `done`, `paused`) in `meta.json`, `.nib/agents.jsonl`, and ACP (`session/get_goal`, `session/set_goal`, `goal_update`). Unlike other harnesses, `nib goal` never sends automated reminder messages and never polls for completion — when updated externally (`nib goal` CLI, `/goal` in REPL, or ACP), it delivers one plain user message into `transcript.jsonl`, and the agent manages it in `transcript.jsonl` and `goal.md`. There is no completion check by the harness: when the agent itself finishes an active goal it puts `<!-- GOAL_COMPLETE -->` on its own line in that final reply (or `<!-- GOAL_CANCELLED -->` to clear the goal; cancel wins if both appear) and nib records the status change as a `goal_marker` event. A goal file with the line `<!-- nib:ongoing -->` (an ongoing north star) is never closed by a marker.

**How does `nib wake` work?**
`Self-Wake` is Primitive #12 (one-shot only — repeatable crons are intentionally disabled to prevent runaway loops and stale ticks): an agent can schedule a single wake with `nib wake --in 15m --reason "check CI"` (or `--at <ISO-8601>`, `--clear`, `/wake` in REPL, ACP `nib/wake_set`, or by ending a final reply with `next wake: <ISO-8601> (reason: ...)`). State lives in `.nib/agents/<name>/wake.json` and surfaces in `meta.json`, `.nib/agents.jsonl`, and ACP (`nextWakeAt`, `nextWakeAtMs`, `nextWakeReason`). In standalone mode, `nib` spawns a lightweight detached one-shot timer (`NIB_EXTERNAL_WAKE_SCHEDULER=1` or `--no-timer` delegates timing to an external host). Any incoming external message cancels the pending wake automatically so there are zero duplicate turns.

**Why so few primitives?**
Because `bash` and files cover everything else, and whatever the harness hardcodes it also fixes. A primitive earns its place only where bash cannot do it cheaply: run a model loop, reach an agent that has exited, and know who is running.

**How do I fork or rewind an agent?**
Copy its files. `cp .nib/agents/a/transcript.jsonl .nib/agents/a/transcript-$(date +%F).jsonl` keeps a point to return to. `cp -r .nib/agents/a .nib/agents/b` forks it. To rewind, copy an older file back over the transcript and ping the agent.

**Can I use my subscriptions?**
Not as harness model backends: since v0.3.6 `claude/*`, `agy/*` and `codex/*` are refused with a clear error. Claude Code, Codex and Antigravity run as their own agent sessions (for example as advisors, outside `nib`'s model loop). For `nib` itself, pick a Sail, OpenCode Go, API-key or local model (`nib -m deepseek-ai/DeepSeek-V4.1-Flash-1214 "task"`).

> **Security note:** `nib` runs the model's `bash` commands directly with your permissions and does not prompt before executing. Set `"shell"` in `.nib/config.json` to run commands in a container, or use a VM, when working on untrusted code. See [SECURITY.md](SECURITY.md).

## Credit

The core design follows **FreeHand** ([arXiv:2612.02442](https://arxiv.org/abs/2612.02442)): one shell tool, model-managed context, and a status meter. `nib` is an independent Rust implementation that adds named agents that message each other, one-shot wakes, ACP, and all state in plain files.

## License

[MIT](LICENSE)
