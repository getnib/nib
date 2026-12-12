<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/hero-dark.png">
    <img src="assets/hero-light.png" alt="nib: The Bitter Lesson, actually minimal." width="880">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/getnib/nib/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/getnib/nib?style=for-the-badge&color=FF8A2A&labelColor=0B0E14"></a>
  <a href="https://github.com/getnib/nib/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/getnib/nib/ci.yml?style=for-the-badge&label=CI&labelColor=0B0E14"></a>
  <img alt="Core LOC" src="https://img.shields.io/badge/core-5%2C607%20LOC%20Rust-38BDF8?style=for-the-badge&labelColor=0B0E14">
  <img alt="Binary Size" src="https://img.shields.io/badge/binary-2.69%20MB-4ADE80?style=for-the-badge&labelColor=0B0E14">
  <img alt="Platforms" src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-94A3B8?style=for-the-badge&labelColor=0B0E14">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-CBD5E1?style=for-the-badge&labelColor=0B0E14"></a>
</p>

<p align="center">
  <a href="#subscriptions-and-providers">Subscriptions</a> ·
  <a href="#agent-ides-and-frameworks">IDE &amp; ACP Integrations</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="https://getnib.github.io/nib/">Website</a> ·
  <a href="https://getnib.github.io/nib/trace.html">Interactive Trace</a> ·
  <a href="https://getnib.github.io/nib/walkthrough.html">Rust Walkthrough</a> ·
  <a href="#install">Install</a> ·
  <a href="#interactive-cli">Interactive CLI</a> ·
  <a href="plugins/swarm/README.md">Swarm Plugin</a> ·
  <a href="plugins/bug-bounty/README.md">Bug Bounty Plugin</a> ·
  <a href="#the-editable-scaffold">Editable Scaffold</a> ·
  <a href="#drop-in-nibbin-recipes">Recipes</a>
</p>

---

**The Bitter Lesson for AI agents, kept minimal.**

`nib` ships the entire harness in **1 Rust file** (`5,607` lines of core implementation, `7,805` lines total with `39` unit & integration tests, `3` direct crates, `2.69 MB` stripped binary, `2.43 ms` median cold start). It gives the model **one `bash` tool**, an **editable `transcript.json`** on disk, a live **cost and context meter**, built-in **subscription auto-detection** (`nib setup`), **`nib acp`** stdio support for modern agent IDEs, standalone **`/goal`** continuation loops, and **self-editable `.nib/bin/` swarms**.

<p align="center">
  <img src="assets/anim_live_cli.gif" alt="nib v0.2.8 interactive CLI: 2.43 ms boot, SSE streaming with one bash tool, Ctrl-C interrupt, !shell escape, /goal continuation, and multi-agent swarms" width="880">
</p>

---

## Subscriptions and Providers

Run `nib setup` (or launch `nib` on an unconfigured workspace) to auto-detect signed-in subscription CLIs and exported API keys, then pick a default model with two keystrokes.

<p align="center">
  <img src="assets/anim_setup.gif" alt="nib setup: auto-detect signed-in Claude Code, Antigravity, OpenAI Codex subscriptions, API keys, and local Ollama in two keystrokes" width="880">
</p>

| Mode | Model Prefix / Config | Auth Source | Key Safety &amp; Default Frontier Models |
| --- | --- | --- | --- |
| **Claude Code (Pro / Max)** | `claude/*` | Signed-in `claude` CLI | Strips `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` so paid API billing is never triggered (`claude/claude-opus-5-5`, `claude/claude-sonnet-5-5`) |
| **Antigravity** | `agy/*` | Signed-in `agy` CLI | Strips `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY` (`agy/gemini-4-carbon`, `agy/gemini-4-neon`, `agy/claude-opus-5-5`) |
| **OpenAI Codex (ChatGPT)** | `codex/*` | Signed-in `codex` CLI | Strips `OPENAI_API_KEY`, `OPENAI_BASE_URL`, `OPENAI_API_BASE` (`codex/gpt-6.2-astra`, `codex/gpt-6.2-sol`) |
| **OpenRouter** | `OPENROUTER_API_KEY` | Env or `.nib/config.json` | OpenAI-compatible routing (`anthropic/claude-opus-5-5`, `openai/gpt-6.2-astra`, `google/gemini-4-carbon`) |
| **Anthropic API** | `ANTHROPIC_API_KEY` | Env or `.nib/config.json` | Native `/v1/messages` SSE streaming + prompt caching (`claude-opus-5-5`, `claude-sonnet-5-5`) |
| **OpenAI API** | `OPENAI_API_KEY` | Env or `.nib/config.json` | Chat Completions SSE streaming + `reasoning_effort` (`gpt-6.2-astra`, `gpt-6.2-sol`) |
| **Google Gemini API** | `GEMINI_API_KEY` | Env or `.nib/config.json` | Gemini OpenAI-compatible endpoint (`gemini-4-carbon`, `gemini-4-neon`) |
| **DeepSeek API** | `DEEPSEEK_API_KEY` | Env or `.nib/config.json` | `deepseek-reasoner`, `deepseek-chat` |
| **Z.ai / GLM** | `ZAI_API_KEY` | Env or `.nib/config.json` | `glm-5.4` (`https://api.z.ai/api/coding/paas/v4`) |
| **Local Ollama / vLLM** | `NIB_API_BASE=http://localhost:11434/v1` | Auto-probed on `:11434` | OpenAI-compatible local weights (`qwen3:8b`, `llama.cpp`, `vLLM`) |

```sh
nib models              # list detected subscriptions, API keys, and local endpoints
nib models --json       # machine-readable probe for scripts and UIs
nib setup               # interactive picker -> saves ~/.config/nib/config.json or .nib/config.json
nib setup --non-interactive
```

When multiple API keys are exported at once, `nib` automatically routes each model name (`claude-opus-5-5`, `gpt-6.2-astra`, `gemini-4-carbon`, `glm-5.4`, `anthropic/claude-opus-5-5`) to the matching provider without extra flags. Switch models inside any interactive session with `/model` followed by a number or model ID.

---

## Agent IDEs and Frameworks

`nib acp` speaks **Agent Client Protocol (JSON-RPC 2.0 over stdio)** so `nib` drops into modern agent IDEs and orchestrators while keeping its single `bash` tool and `.nib/` workspace state:

- **bb (`getbb.app`):** Register `nib` with `provider-acp` cleanly (merging into any existing `customAgents`) so every bb workspace thread can pick `nib` natively and inherit your user/project skill folders:

  ```sh
  python3 -c 'import json,subprocess
  cfg=json.loads(subprocess.check_output(["bb","plugin","config","provider-acp","--json"],text=True))
  cur=json.loads(cfg.get("values",{}).get("customAgents") or "[]")
  entry={"id":"nib","displayName":"nib","command":"nib","args":["acp"],"nativeSkillRoots":{"user":[".config/nib/skills"],"project":[".nib/skills"]}}
  out=[a for a in cur if isinstance(a,dict) and a.get("id")!="nib"]+[entry]
  subprocess.run(["bb","plugin","config","provider-acp","set","customAgents",json.dumps(out)],check=True)'
  ```

- **Conductor (`conductor.build`):** Add a custom CLI or ACP agent pointing at `nib acp` (or `nib -p` / `nib -i` inside isolated worktree runs alongside [`recipes/git-worktree/`](recipes/git-worktree/README.md)).
- **Zed &amp; JetBrains (ACP):** Add `nib` under `agent_servers` in your editor settings:

  ```json
  {
    "agent_servers": {
      "nib": {
        "command": "nib",
        "args": ["acp"]
      }
    }
  }
  ```

- **OpenClaw &amp; CLI worktree workflows:** Use `nib setup` to reuse existing CLI logins, compose per-worker git branches with `recipes/git-worktree/`, or drive autonomous passes with `nib goal`.

---

## Benchmarks

<p align="center">
  <img src="assets/anim_tb2_race.gif" alt="Terminal-Bench 2 clean-paired dev pilot: nib (1 bash tool) vs Claude Code and Antigravity (-28% to -76% input tokens, -25% to -43% turns, Opus 9/10 vs 8/10)" width="880">
</p>

### Verified `nib` Runtime &amp; Compaction Suite (`v0.2.8`, `$0` Mock)

Every runtime, startup, compaction, swarm, and CI check below runs locally in seconds with **zero API key**:

| Check | Command | Verified Result |
| --- | --- | --- |
| **Footprint &amp; cold start** | `./bench/footprint.sh` | `5,607` core LOC (`7,805` total w/ tests) · `3` crates · `2.69 MB` binary · `2.43 ms` cold start · `2.72 MB` RSS |
| **Runtime startup comparison** | `./bench/compare.sh python3 node` | `nib` `2.44 ms` (`2.62 MB` RSS) vs `/bin/sh` `2.09 ms` (`1.64 MB`), `python3` `52.76 ms` (`9.91 MB`), `node` `83.24 ms` (`42.71 MB`) |
| **Self-compacting `transcript.json`** | `NIB_BIN="$PWD/target/release/nib" python3 examples/recorded-trace/reproduce.py` | Synchronous `transcript_edited` (`7 -> 3` msgs) cuts Turn 4 HTTP payload `-90.0%` (`25,509 -> 2,556 B`); `5/5` tests pass |
| **Detached swarm + `.nib/bin/run` hook** | `NIB_BIN="$PWD/target/release/nib" python3 examples/swarm-demo/reproduce.py` | Coordinator rewrites `.nib/bin/run` live, spawns `alpha` + `beta`, delivers atomic `.msg` (`main:4 / alpha:3 / beta:2`) |
| **Compaction suite (3 tasks, mock)** | `python3 bench/compaction.py` | `3/3` pass across all modes; `auto-elide-75pct` cuts tokens `-19.2%` (`157,914 -> 127,641`), `model-edited` cuts `-71.6%` (`44,777`) |
| **Rust test suite &amp; Clippy** | `cargo clippy --all-targets --locked -- -D warnings && cargo test --locked` | `0` warnings · `39/39` tests pass (incl. subscription key-stripping &amp; ACP JSON-RPC round-trip) |

---

## Core Primitives

The core is deliberately small. Everything else is a plugin or a skill.

| Primitive | What it is |
| --- | --- |
| **One `bash` tool** | `bash(command, timeout_s?, background?)`; the only tool the model gets |
| **Editable transcript** | `.nib/agents/<name>/transcript.json`; the model and peers can edit their own context |
| **Meter** | `[turn N \| ctx X/Y \| tok in/out \| $cost \| Ns]` after every tool turn |
| **Subscriptions** | `claude/*`, `codex/*`, `agy/*` through your signed-in CLI, plus API keys and local models |
| **ACP** | `nib acp` for IDEs and agent hosts |

Not core: swarms ([`plugins/swarm`](plugins/swarm/README.md)), bug bounty ([`plugins/bug-bounty`](plugins/bug-bounty/README.md)), and any `SKILL.md` you add.

## Why `nib`?

| | `nib` (`v0.2.8`) | Typical TS / Python Harnesses |
| --- | --- | --- |
| **Source footprint** | **1 Rust file** (`5,607` core LOC, `7,805` total) | 50-500+ source files across UI, SDKs, wrappers |
| **Direct dependencies** | **`3` crates** (`serde_json`, `ureq`, Unix `libc`; `0` extra on Windows) | Node / Python runtime + dozens of packages |
| **Binary / Cold start** | **`2.69 MB` · `2.43 ms` · `2.72 MB` RSS** | `53-83 ms+` runtime startup |
| **Platforms** | **Linux, macOS, Windows** (native process trees) | Runtime-dependent subprocess handling |
| **Tools given to model** | **`1`** (`bash` with timeout + `background`) | 10-30 rigid built-in tools |
| **Subscription + IDE support** | **`claude/*`, `agy/*`, `codex/*` + `nib acp`** | Single vendor CLI or separate plugins |
| **Context compaction** | **Model edits `transcript.json` + `nib edit` + 75% auto-elide** | Fixed-threshold auto-summarizer |
| **Multi-agent swarms** | **Plugin** ([`plugins/swarm`](plugins/swarm/README.md)); core keeps only `run -d` / `msg` / `ls` | Hardcoded orchestrator |

<sub>Metrics measured reproducibly on Linux x86_64 via [`./bench/footprint.sh`](bench/footprint.sh).</sub>

---

## Skills

A skill is a folder with a `SKILL.md`: tested instructions for one kind of work. `nib` looks in `.nib/skills/NAME/` and then `~/.config/nib/skills/NAME/`. On Turn 1 only each skill's name and one-line description are listed; the agent reads or backgrounds the skill via `bash` only when relevant, keeping prompt overhead near zero.

```text
.nib/skills/prove-before-claim/SKILL.md
---
name: prove-before-claim
description: Before reporting any bug, write a test that fails because of it.
---
```

`nib skills` lists discovered skills. `skills=off` disables discovery. Starter verification skills live in [`skills/`](skills/), and the swarm hunting + proof-gated disclosure pack lives in [`plugins/bug-bounty/`](plugins/bug-bounty/README.md):

```sh
./plugins/bug-bounty/install.sh
```

---

## Install

### Shell (macOS &amp; Linux, x86_64 &amp; arm64)

```sh
curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh
```

Verifies `SHA256SUMS.txt` and installs to `~/.local/bin/nib` (override with `NIB_INSTALL_DIR`).

### Windows (PowerShell, x86_64)

```powershell
irm https://raw.githubusercontent.com/getnib/nib/main/install.ps1 | iex
```

Verifies `SHA256SUMS.txt`, extracts `nib.exe` to `%LOCALAPPDATA%\Programs\nib\bin`, and adds it to your user `PATH`. Uses `bash` when available or falls back to `cmd /D /S /C` with Job Object timeout cleanup.

Or via Scoop:

```powershell
scoop bucket add getnib https://github.com/getnib/scoop-bucket
scoop install nib
```

### Homebrew

```sh
brew install getnib/tap/nib
```

### Cargo

```sh
cargo install --git https://github.com/getnib/nib --locked
```

### Nix

```sh
nix run github:getnib/nib -- --version
```

---

## Quickstart

Run `nib setup` for zero-key CLI subscriptions or set any provider key directly:

```sh
# 1) Signed-in subscription CLI (strips paid API keys automatically)
nib -m claude/claude-opus-5-5 "find why the tests fail and fix them"
nib -m agy/gemini-4-carbon "audit auth.py and add tests"
nib -m codex/gpt-6.2-astra "profile and optimize parser.rs"

# 2) Direct provider API keys
export ANTHROPIC_API_KEY=sk-ant-...
nib -m claude-sonnet-5-5 "find why the tests fail and fix them"

export OPENAI_API_KEY=sk-...
nib -m gpt-6.2-astra "find why the tests fail and fix them"

# 3) Local models via Ollama, llama.cpp, or vLLM
export NIB_API_BASE=http://localhost:11434/v1
nib -m qwen3:8b "refactor parser.rs and run cargo test"
```

See [examples/providers/](examples/providers/README.md) for OpenRouter, DeepSeek, Gemini API, Z.ai GLM (`glm-5.4`), and explicit pricing configuration.

---

## Interactive CLI

Launch `nib` in any interactive terminal (or `nib -i`) to enter a persistent multi-turn REPL while keeping `bash` as the model's sole tool:

```sh
nib [-m MODEL] [--fresh]                  # interactive session (when stdin/stdout are a TTY)
nib -i                                    # force interactive mode (works with piped input too)
nib -i -n reviewer -m gpt-6.2-astra "audit auth.py" price_in_per_m=3.0
git diff | nib -p -m claude-sonnet-5-5 -  # headless one-shot reading goal from stdin (-)
```

- **Live SSE streaming &amp; tool preview:** streams assistant text deltas over OpenAI Chat Completions and Anthropic `/v1/messages`, prints each `$ <command>` invocation, and previews up to 12 compact lines (`│ ...`) of `bash` output while saving full output to `.nib/agents/<name>/out/`.
- **Bottom status bar &amp; session resume:** shows active model, turn count, context window usage (`ctx X/Y (%)`), input/cached/output tokens, and cumulative USD cost; resumes existing agent state automatically unless `--fresh` is passed.
- **Ctrl+C turn interrupt:** cancels the active HTTP stream or running `bash` process tree without exiting the REPL so you can inspect `/diff`, adjust the prompt, or keep working.
- **Slash commands &amp; `/goal` loops:** `/help`, `/goal [status|pause|resume|clear|[--max-tokens N] <goal>]`, `/skills`, `/ls`, `/diff`, `/cost`, `/model [N|NAME]`, `/msg <NAME|all> <text>`, `/clear`, `/exit`, plus `!<cmd>` for direct local shell commands without calling the model and trailing `\` for multi-line prompts.
- **Headless, `--no-tools`, &amp; swarms unchanged:** `nib "<goal>"`, `nib -p --no-tools "<prompt>"`, `nib -p -`, `nib run -d`, and `.nib/bin/*` hooks stay non-interactive for scripts, benchmarks, and multi-agent swarms.

---

## What It Gives the Model

- **One tool (`bash`):** `bash(command, timeout_s?, background?)`. Every call has a timeout; `background=true` returns immediately with a PID and log file. Text-formatted tool calls emitted by small models are automatically recovered.
- **Its own context as a file:** The conversation lives at `.nib/agents/<name>/transcript.json`. Before every turn, `nib` reconciles concurrent peer edits under `transcript.lock`, and `nib edit <NAME> ...` gives peers atomic read/modify/write updates without races.
- **A meter:** After every tool turn, `nib` appends `[turn N | ctx X/Y | tok in/out | $cost | Ns]`.
- **Resilience without prompt bloat:** Exponential backoff on `HTTP 429`, empty-reply retries, and continuation nudges when reasoning models hit `max_output_tokens` mid-thought.
- **Process primitives (swarms live in a plugin):** Any agent can spawn a distinct-model worker (`nib run -d -n worker -m gpt-6.2-sol "<goal>"`), send messages (`nib msg worker "<text>"`), emit clean updates (`nib say` / `--no-tools`), inspect `nib ls` / `nib tail worker`, or edit peer state with `nib edit`.

<p align="center">
  <img src="assets/architecture.png" alt="nib architecture: compiled Rust kernel and self-editable .nib/bin shell scaffold" width="880">
</p>

## The Editable Scaffold

Run `nib init` to materialize `.nib/bin/`:

```text
.nib/
  bin/
    run    msg    ls    tail    stop     # executable shell scripts (editable!)
  config.json                            # runtime settings (gitignored)
  agents/<name>/
    transcript.json                      # model-editable context (lock-protected)
    events.jsonl                         # model calls, tool calls, inbox events
    meta.json                            # status, turn, tokens, cost, pid
    inbox/                               # lock-free atomic .msg delivery
    out/                                 # truncated & background logs
```

When `.nib/bin/<cmd>` is executable, `nib <cmd> ...` dispatches to that script with `$NIB_BIN` pointing at the compiled kernel (`nib _run`, `nib _ls`, `nib _msg`, `nib _tail`, `nib _stop`). Agents can rewrite `.nib/bin/run` or `.nib/bin/msg` mid-run to add per-agent worktrees, container wrappers, budget caps, or custom routing without recompiling Rust.

If an `AGENTS.md` file sits next to `.nib/`, `nib` prepends it to the goal. If `.nib/prompt.md` exists, it replaces the built-in system prompt.

---

## CLI Reference

```text
nib [-m MODEL] [--fresh]                              enter interactive session (in a TTY)
nib -i [-n NAME] [-m MODEL] [--fresh] [goal] [k=v..]  interactive multi-turn REPL
nib -p [-m MODEL] [--fresh] [--no-tools] <goal|@file|-> [k=v..]
                                                      run headless in foreground (reads stdin with '-')
nib [-m MODEL] [--fresh] [--no-tools] <goal|@file|-> [k=v..]
                                                      run an agent named 'main' in the foreground
nib run [-n NAME] [-d] [-m MODEL] [--fresh] [--no-tools] <goal|@file> [key=value ...]
                                                      -d detaches; key=value overrides settings
nib goal [-n NAME] [-m MODEL] [--fresh] [--max-tokens N] <status|pause|resume|clear|objective|@file|->
                                                      autonomous multi-pass /goal loop in goal.json
nib setup [--non-interactive] [--local|--global] [MODEL]
                                                      auto-detect CLIs & keys and pick default model
nib models [--json]                                   list detected subscriptions, providers, and models
nib acp                                               run Agent Client Protocol JSON-RPC stdio server
nib edit <NAME> <show|@file|-|--cmd CMD|append ROLE TEXT|compact [KEEP]>
                                                      atomically read or update an agent's transcript
nib say [-m MODEL] [-f FILE] [-o OUT] <prompt|->      emit plain-text update via .nib/bin/say recipe
nib ls                                                list agents: status, turn, cost, minutes
nib msg <NAME|all> <text>                             deliver a message to an agent's inbox
nib tail <NAME> [N]                                   print last N events of an agent (default 10)
nib stop <NAME>                                       stop a running agent
nib skills                                            list discovered SKILL.md files
nib init                                              create .nib/ with default config & scaffold
```

## Settings

Precedence: CLI flags / `key=value` > `NIB_*` environment variables > `.nib/config.json` > `~/.config/nib/config.json`.

| Key | Default | Meaning |
| --- | --- | --- |
| `model` | `$NIB_MODEL` | Model ID or subscription prefix (`claude/*`, `agy/*`, `codex/*`) |
| `api_base` | `$NIB_API_BASE` or auto-detected | API base URL (`https://api.openai.com/v1`, `https://api.anthropic.com/v1`, etc.) |
| `api_key_env` | `NIB_API_KEY` or auto-detected | Environment variable holding the API key |
| `api_format` | `$NIB_API_FORMAT` or auto | `"openai"` or `"anthropic"` (auto-detected from `api_base` / key) |
| `no_tools` | `false` (`--no-tools`) | Omit `bash` tool schema for single-turn plain-text replies |
| `reasoning_effort` | `$NIB_REASONING_EFFORT` | Reasoning effort (`low`, `medium`, `high`) sent on OpenAI payloads and `claude`/`agy`/`codex` CLIs |
| `model_cmd` | `$NIB_MODEL_CMD` (`null`) | Command argv (or string) receiving OpenAI request JSON on `stdin` and writing response JSON on `stdout` |
| `prompt_cache` | `true` | Attach Anthropic `cache_control` breakpoints to system prompt, tool schema, and latest user turn |
| `context_window` | `200000` | Shown in the meter and triggers 75% auto-elision |
| `max_output_tokens` | `16384` | Max output tokens per completion |
| `max_turns` | `200` | Stop after N turns (`0` off) |
| `goal_max_passes` | `20` | Max autonomous `/goal` passes (`0` off) |
| `max_cost_usd` | `0.0` | Dollar cap (`0` off) |
| `max_minutes` | `0.0` | Wall-clock limit (`0` off) |
| `timeout_s`, `max_timeout_s` | `120`, `3600` | Default and max `bash` timeout |
| `output_max_chars` | `20000` | Larger output is middle-truncated and saved to `out/` |
| `shell` | `["bash", "-c"]` | Argv prefix wrapping every `bash` command (e.g. `docker exec`) |
| `price_in_per_m`, `price_out_per_m` | `0.0` | Dollars per million tokens for the meter |
| `request_timeout_s` | `600` | HTTP / CLI request timeout in seconds |
| `skills` | `""` (`"off"` disables) | Auto-list `.nib/skills/*/SKILL.md` &amp; `~/.config/nib/skills/*/SKILL.md` |

## Plugins

Install full skill + orchestration bundles into `.nib/` (or globally with `--global`):

- [`plugins/swarm/`](plugins/swarm/README.md): cheap-model async context curator + personalized "For You" feeds (`.nib/bin/swarm`) that adaptively filter board chatter as swarms scale to 100+ agents and compact bloated worker transcripts atomically via `nib _edit`
- [`plugins/bug-bounty/`](plugins/bug-bounty/README.md): swarm-driven security auditing and proof-gated bug bounty skills (`./plugins/swarm/install.sh --with-bug-bounty` composes both)

## Drop-In `.nib/bin/` Recipes

Copy any recipe into `.nib/bin/` and make it executable with zero Rust recompilation:

- [`recipes/git-worktree/`](recipes/git-worktree/README.md): isolate each named worker into its own git worktree &amp; branch on spawn
- [`recipes/docker-per-agent/`](recipes/docker-per-agent/README.md): wrap every spawned worker's `bash` tool inside a dedicated Docker container
- [`recipes/swarm-board/`](recipes/swarm-board/README.md): replace `nib ls` with a status board showing each worker's goal, turn, tokens, cost, and PID
- [`recipes/watch/`](recipes/watch/README.md): live terminal swarm monitor tracking PIDs, turns, context %, USD spend, and latest event
- [`recipes/say/`](recipes/say/README.md): plain-text `nib say` reporter using `--no-tools` without disturbing agent transcripts
- [`recipes/autoresearch-loop/`](recipes/autoresearch-loop/README.md): keep/discard iterative research loop driven directly by `nib run`
- [`recipes/cli-adapter/`](recipes/cli-adapter/README.md): pipe model calls via `model_cmd` stdin/stdout to any custom endpoint or local CLI

Browse all patterns in [`recipes/README.md`](recipes/README.md).

## Examples

- [Inside `nib`: 1-File Rust Walkthrough](https://getnib.github.io/nib/walkthrough.html): zero-SDK Anthropic/OpenAI translation, process-group timeouts, lock-safe `transcript.json`, and `.nib/bin/` dispatch
- [Reproducible self-compacting trace](examples/recorded-trace/README.md) ([interactive viewer](https://getnib.github.io/nib/trace.html)): deterministic test-harness trace cutting Turn 4 HTTP payload by 91.0% (`25,230 -> 2,277` bytes on `v0.2.1`; `-90.0%` on `v0.2.8`) via synchronous `transcript_edited`
- [Reproducible multi-agent swarm demo](examples/swarm-demo/README.md): zero-API-key harness proving live `.nib/bin/run` rewriting, detached workers (`nib run -d`), and atomic `nib msg` delivery
- [Self-compacting transcript](examples/self-compacting/README.md): let the model prune its own `transcript.json`
- [Multi-agent swarm](examples/multi-agent-swarm/README.md): detached peers, atomic inbox messaging, shared transcripts
- [Editable `.nib/bin/run` scaffold](examples/editable-scaffold/README.md): inject spawn logging &amp; caps without touching Rust
- [Docker sandbox](examples/docker-sandbox/README.md): run commands inside an isolated container via `"shell"`
- [Providers](examples/providers/README.md): Anthropic, OpenAI, OpenRouter, DeepSeek, Gemini, Z.ai GLM, Ollama

> **Security note:** `nib` runs the model's `bash` commands directly with your permissions and does not prompt before executing. Use [`examples/docker-sandbox/`](examples/docker-sandbox/README.md) or a VM when working on untrusted code. See [SECURITY.md](SECURITY.md).

## Credit

The core design follows **FreeHand** ([arXiv:2612.02442](https://arxiv.org/abs/2612.02442)): one shell tool, model-managed context, and a status meter. `nib` is an independent Rust implementation adding native subscription CLI routing, ACP IDE integration, dual Anthropic/OpenAI SSE streaming, lock-free multi-agent messaging, and an editable `.nib/bin/` orchestration layer.

## License

[MIT](LICENSE)
