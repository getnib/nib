<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/hero-dark.svg">
    <img src="assets/hero-light.svg" alt="nib — The Bitter Lesson, actually minimal." width="880">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/getnib/nib/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/getnib/nib?style=for-the-badge&color=FF8A2A&labelColor=0B0E14"></a>
  <a href="https://github.com/getnib/nib/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/getnib/nib/ci.yml?style=for-the-badge&label=CI&labelColor=0B0E14"></a>
  <img alt="Core LOC" src="https://img.shields.io/badge/core-3%2C121%20LOC%20Rust-38BDF8?style=for-the-badge&labelColor=0B0E14">
  <img alt="Binary Size" src="https://img.shields.io/badge/binary-2.43%20MB-4ADE80?style=for-the-badge&labelColor=0B0E14">
  <img alt="Platforms" src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-94A3B8?style=for-the-badge&labelColor=0B0E14">
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-CBD5E1?style=for-the-badge&labelColor=0B0E14"></a>
</p>

<p align="center">
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="https://getnib.github.io/nib/">Website</a> ·
  <a href="https://getnib.github.io/nib/trace.html">Interactive Trace</a> ·
  <a href="https://getnib.github.io/nib/walkthrough.html">Rust Walkthrough</a> ·
  <a href="#install">Install</a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="#interactive-cli">Interactive CLI</a> ·
  <a href="plugins/bug-bounty/README.md">Bug Bounty Plugin</a> ·
  <a href="#the-editable-scaffold">Editable Scaffold</a> ·
  <a href="#drop-in-nibbin-recipes">Recipes</a> ·
  <a href="examples/providers/README.md">Providers</a>
</p>

---

**The Bitter Lesson for AI agents, kept actually minimal.**

[FreeHand](https://arxiv.org/abs/2612.02442) showed that frontier models perform better, faster, and cheaper with ~200 words of prompt, one `bash` tool, editable memory, and a cost meter than inside bloated harnesses. Then the reference implementation shipped 329 files across Python, `uv`, `prompt_toolkit`, `rich`, provider SDKs, web UI, and desktop wrappers.

**`nib` delivers the core thesis in 1 Rust file (`3,121` lines of implementation across Linux, macOS, and Windows, `3` crates, `2.43 MB` binary, `2.08 ms` cold start), and adds interactive terminal streaming, standalone `/goal` continuation loops, and native multi-agent swarms whose coordination scripts (`.nib/bin/`) the agents themselves can rewrite on disk.**

<p align="center">
  <img src="assets/anim_live_cli.gif" alt="nib v0.2.6 interactive CLI: 2.02 ms boot, SSE streaming with one bash tool, clean Ctrl-C interrupt, !shell escape, /goal continuation, and built-in multi-agent swarms" width="880">
</p>

## Benchmarks

<p align="center">
  <img src="assets/anim_tb2_race.gif" alt="Terminal-Bench 2 clean-paired provisional dev pilot (20/20): nib (1 bash tool) vs Claude Code and Antigravity (-28% to -76% input tokens, -25% to -43% turns, Opus 9/10 vs 8/10) plus cold-start comparison vs microsoft/FreeHand" width="880">
</p>

### Minimal-Scaffold Architecture Reference

`nib` implements the `1-bash + editable transcript.json` architecture introduced in [FreeHand](https://arxiv.org/abs/2612.02442), which established that stripping fixed multi-tool scaffolds improves pass rates while nearly halving token cost on the same frontier models:

| Benchmark *(published reference)* | Minimal `1-bash + editable transcript` (`FreeHand`) | Incumbent First-Party Harness | Delta |
| --- | --- | --- | --- |
| **Terminal-Bench 4** *(Claude Opus 5.5)* | **`61.9%`** (`$3.38/task`) | **Claude Code** `54.9%` (`$4.91/task`) | **`+7.0pp` · `-31%` cost** |
| **Terminal-Bench 4** *(GPT-6-astra)* | **`57.1%`** (`$3.12/task`) | **Codex CLI** `54.6%` (`$5.88/task`) | **`+2.5pp` · `-47%` cost** |
| **4-Benchmark Suite Mean** | Baseline architecture implemented by `nib` in 1 Rust file | First-party multi-tool scaffolds | **`+5.1pp` avg · `-49%` cost** |

### Verified `nib` Runtime & Compaction Suite (`v0.2.6`)

Every harness, startup, compaction, swarm, and CI metric below is measured on `nib v0.2.6` and reproducible locally in seconds with **zero API key** (`$0`):

| Check | Command | Verified Result (`nib 0.2.6`) |
| --- | --- | --- |
| **Footprint & cold start** | `./bench/footprint.sh` | `3,121` core LOC · `3` crates · `2.43 MB` binary · `2.08 ms` cold start · `2.62 MB` RSS |
| **Runtime startup comparison** | `./bench/compare.sh` | `nib` `2.02 ms` (`2.59 MB` RSS) vs `/bin/sh` `1.63 ms` (`1.77 MB`), `python3` `36.54 ms` (`9.96 MB`), `node` `57.62 ms` (`42.57 MB`) |
| **Self-compacting `transcript.json`** | `NIB_BIN="$PWD/target/release/nib" python3 examples/recorded-trace/reproduce.py` | Synchronous `transcript_edited` (`7 -> 3` msgs) cuts Turn 4 HTTP payload `-90.0%` (`25,509 -> 2,556 B`); `5/5` tests pass |
| **Detached swarm + `.nib/bin/run` hook** | `NIB_BIN="$PWD/target/release/nib" python3 examples/swarm-demo/reproduce.py` | Coordinator rewrites `.nib/bin/run` live, spawns `alpha` + `beta`, delivers atomic `.msg` (`main:4 / alpha:3 / beta:2`) |
| **Compaction suite (3 tasks, `$0` mock + `--mode live`)** | `python3 bench/compaction.py` | `3/3` pass across all modes; `auto-elide-75pct` cuts tokens `-19.2%` (`157,914 -> 127,641`), `model-edited` cuts `-71.6%` (`44,777`) |
| **Cross-platform CI** | [`ci.yml`](https://github.com/getnib/nib/actions/workflows/ci.yml) | All unit & integration tests green on Ubuntu, macOS, and Windows |

---

## Why `nib`?

| | `nib` (`v0.2.6`) | `microsoft/FreeHand` | Typical TS / Python Harnesses |
| --- | --- | --- | --- |
| **Source footprint** | **1 Rust file** (`3,121` core LOC) | 329 files (`Python` + desktop + web) | 50-500+ files |
| **Direct dependencies** | **`3` crates** (`serde_json`, `ureq`, Unix `libc`; `0` extra on Windows) | Python 3.10+, `uv`, `prompt_toolkit`, `rich`, `anthropic` | Node / Python + dozens of packages |
| **Binary / Cold start** | **`2.43 MB` · `2.08 ms` · `2.62 MB` RSS** | Python interpreter + virtualenv startup | Heavy runtime startup |
| **Platforms** | **Linux, macOS, Windows** (native process trees) | Unix-first Python runtime | Node / Python runtime |
| **Tools given to model** | **`1`** (`bash` with timeout + `background`) | `1` (`bash`) | 10-30 rigid built-in tools |
| **Context compaction** | **Model edits `transcript.json` + 75% auto-elide** | Model edits `transcript.json` | Fixed-threshold auto-summarizer |
| **Multi-agent swarms** | **Native + self-editable `.nib/bin/`** | Single agent loop | Hardcoded orchestrator |
| **Anthropic + OpenAI wire** | **Zero-SDK built-in** | Official `anthropic` SDK + OpenAI | Separate provider SDKs |

<sub>`nib` metrics measured reproducibly on Linux x86_64 via [`./bench/footprint.sh`](bench/footprint.sh).</sub>

## Skills

A skill is a folder with a `SKILL.md`: tested instructions for one kind of work. nib looks in `.nib/skills/NAME/` and then `~/.config/nib/skills/NAME/`. At the start of a run only each skill's name and one-line description go into the first message; the agent reads the file with its shell when the work matches, so unused skills cost one line each.

```
.nib/skills/prove-before-claim/SKILL.md
---
name: prove-before-claim
description: Before reporting any bug, write a test that fails because of it.
---
...
```

`nib skills` lists what the agent will be told. `skills=off` turns it off. Because `nib` exposes only the single `bash` tool, the model reads and backgrounds skill workflows directly with standard shell commands rather than using a separate `skill` tool.

Starter verification skills live in [`skills/`](skills/), and the full swarm hunting + proof-gated reporting pack ships in [`plugins/bug-bounty/`](plugins/bug-bounty/README.md):

```sh
./plugins/bug-bounty/install.sh
```

---

## Install

### Shell (macOS & Linux, x86_64 & arm64)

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

Set `NIB_MODEL` and any provider key — `nib` auto-detects the endpoint and wire format:

```sh
# Anthropic (native /v1/messages)
export ANTHROPIC_API_KEY=sk-ant-...
export NIB_MODEL=claude-sonnet-4-5
nib "find why the tests fail and fix them"

# OpenAI / OpenRouter / DeepSeek / Gemini
export OPENAI_API_KEY=sk-...
export NIB_MODEL=gpt-4o
nib "find why the tests fail and fix them"

# Local models via Ollama, llama.cpp, or vLLM
export NIB_API_BASE=http://localhost:11434/v1
export NIB_MODEL=qwen3:8b
nib "refactor parser.rs and run cargo test"
```

See [examples/providers/](examples/providers/README.md) for OpenRouter, DeepSeek, Gemini, and explicit pricing config.

---

## Interactive CLI

Launch `nib` in any interactive terminal (or `nib -i`) to enter a persistent multi-turn REPL while keeping `bash` as the model's sole tool:

```sh
nib [-m MODEL] [--fresh]     # interactive session (when stdin/stdout are a TTY)
nib -i                       # force interactive mode (works with piped input too)
nib -i -n reviewer -m gpt-4o "audit auth.py" price_in_per_m=3.0
git diff | nib -p -m gpt-4o  # headless one-shot reading goal from stdin (-)
```

- **Live SSE streaming & tool preview:** streams assistant text deltas over both OpenAI Chat Completions and Anthropic Messages (`/v1/messages`), prints each `$ <command>` invocation, and previews up to 12 compact lines (`│ ...`) of `bash` output while saving the full output to `.nib/agents/<name>/out/`.
- **Bottom status bar & session resume:** shows active model, turn count, context window usage (`ctx X/Y (%)`), input/cached/output tokens, and cumulative USD cost; automatically notices resumed sessions on startup unless `--fresh` is passed.
- **Ctrl+C turn interrupt:** cancels the active HTTP stream or running `bash` process tree without exiting the REPL so you can inspect `/diff`, adjust the prompt, or keep working.
- **Slash commands & `/goal` loops:** `/help`, `/goal [status|pause|resume|clear|[--max-tokens N] <goal>]`, `/skills`, `/ls`, `/diff`, `/cost`, `/model [NAME]`, `/msg <NAME|all> <text>`, `/clear`, `/exit`, plus `!<cmd>` for direct local shell commands without calling the model and trailing `\` for multi-line prompts.
- **Headless & swarms unchanged:** `nib "<goal>"`, `nib -p "<goal>"`, `nib -p -` (or piped stdin), `nib run -d`, and `.nib/bin/*` hooks stay non-interactive for scripts, benchmarks, and multi-agent swarms.

---

## What It Gives the Model

- **One tool (`bash`):** `bash(command, timeout_s?, background?)`. Every call has a timeout; `background=true` returns immediately with a PID and log file. Text-formatted tool calls emitted by small models are automatically recovered.
- **Its own context as a file:** The conversation lives at `.nib/agents/<name>/transcript.json`. Before every turn, `nib` checks if the file changed on disk and adopts the model's edited version.
- **A meter:** After every tool turn, `nib` appends `[turn N | ctx X/Y | tok in/out | $cost | Ns]`.
- **Resilience without prompt bloat:** Exponential backoff on `HTTP 429`, empty-reply retries, and automatic continuation nudges when a reasoning model hits `max_output_tokens` mid-thought.
- **Native multi-agent coordination:** Any agent can run `nib run -d -n worker "<goal>"`, send messages with `nib msg worker "<text>"`, inspect `nib ls` / `nib tail worker`, or read a peer's `transcript.json` directly.

<p align="center">
  <img src="assets/architecture.svg" alt="nib architecture: compiled kernel and self-editable .nib/bin shell scaffold" width="880">
</p>

## The Editable Scaffold

Run `nib init` to materialize `.nib/bin/`:

```text
.nib/
  bin/
    run    msg    ls    tail    stop     # executable shell scripts (editable!)
  config.json                            # runtime settings (gitignored)
  agents/<name>/
    transcript.json                      # model-editable context
    events.jsonl                         # model calls, tool calls, inbox events
    meta.json                            # status, turn, tokens, cost, pid
    inbox/                               # lock-free atomic .msg delivery
    out/                                 # truncated & background logs
```

When `.nib/bin/<cmd>` is executable, `nib <cmd> ...` dispatches to that script with `$NIB_BIN` pointing at the compiled kernel (`nib _run`, `nib _ls`, `nib _msg`, `nib _tail`, `nib _stop`). Agents can rewrite `.nib/bin/run` or `.nib/bin/msg` mid-run to add per-agent worktrees, container wrappers, budget caps, or custom routing — **without recompiling Rust**.

If an `AGENTS.md` file sits next to `.nib/`, `nib` prepends it to the goal. If `.nib/prompt.md` exists, it replaces the built-in system prompt.

---

## CLI Reference

```text
nib [-m MODEL] [--fresh]         enter interactive session (in a TTY)
nib -i [-n NAME] [-m MODEL] [--fresh] [goal] [k=v]   interactive multi-turn REPL
nib -p [-m MODEL] [--fresh] <goal|@file|-> [k=v..]   run headless in foreground (reads stdin with '-')
nib [-m MODEL] [--fresh] <goal|@file|-> [k=v..]      run an agent named 'main' in the foreground
nib run [-n NAME] [-d] [-m MODEL] [--fresh] <goal|@file> [key=value ...]
                                 -d detaches; key=value overrides settings
nib goal [-n NAME] [-m MODEL] [--fresh] [--max-tokens N] <status|pause|resume|clear|objective|@file|->
                                 autonomous multi-pass /goal loop persisted in goal.json
nib ls                           list agents: status, turn, cost, minutes
nib msg <NAME|all> <text>        deliver a message to an agent's inbox
nib tail <NAME> [N]              print last N events of an agent (default 10)
nib stop <NAME>                  stop a running agent
nib skills                       list discovered SKILL.md files
nib init                         create .nib/ with default config & editable scaffold
```

## Settings

Precedence: CLI flags / `key=value` > `NIB_*` environment variables > `.nib/config.json` > `~/.config/nib/config.json`.

| Key | Default | Meaning |
| --- | --- | --- |
| `model` | `$NIB_MODEL` | Model name |
| `api_base` | `$NIB_API_BASE` or auto-detected | API base URL (`https://api.openai.com/v1`, `https://api.anthropic.com/v1`, etc.) |
| `api_key_env` | `NIB_API_KEY` or auto-detected | Environment variable holding the API key |
| `api_format` | `$NIB_API_FORMAT` or auto | `"openai"` or `"anthropic"` (auto-detected from `api_base` / key) |
| `reasoning_effort` | `$NIB_REASONING_EFFORT` | Optional reasoning effort (`low`, `medium`, `high`, ...) sent on OpenAI payloads |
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
| `request_timeout_s` | `600` | HTTP request timeout in seconds |
| `skills` | `""` (`"off"` disables) | Auto-list `.nib/skills/*/SKILL.md` & `~/.config/nib/skills/*/SKILL.md` |

## Drop-In `.nib/bin/` Recipes

Copy any recipe into `.nib/bin/` and make it executable — **zero Rust recompilation required**:

- [`recipes/git-worktree/`](recipes/git-worktree/README.md) — automatically isolate each named worker into its own git worktree & branch on spawn
- [`recipes/docker-per-agent/`](recipes/docker-per-agent/README.md) — wrap every spawned worker's `bash` tool inside a dedicated Docker container
- [`recipes/swarm-board/`](recipes/swarm-board/README.md) — replace `nib ls` with a status board showing each worker's goal, turn, tokens, cost, and PID
- [`recipes/watch/`](recipes/watch/README.md) - live terminal swarm monitor tracking PIDs, turns, context %, USD spend, and latest event
- [`recipes/autoresearch-loop/`](recipes/autoresearch-loop/README.md) — keep/discard iterative research loop driven directly by `nib run`
- [`recipes/cli-adapter/`](recipes/cli-adapter/README.md) — pipe model calls via `model_cmd` stdin/stdout to any custom endpoint or local CLI

Browse all patterns in [`recipes/README.md`](recipes/README.md).

## Examples

- [Inside `nib`: 1-File Rust Walkthrough](https://getnib.github.io/nib/walkthrough.html) — line-by-line dive into zero-SDK Anthropic/OpenAI translation, process-group timeouts, atomic `transcript.json` reloading, and `.nib/bin/` dispatch
- [Reproducible self-compacting trace](examples/recorded-trace/README.md) ([interactive viewer](https://getnib.github.io/nib/trace.html)) — deterministic test-harness run on `nib 0.2.1` (zero API key) cutting Turn 4 HTTP payload by 91.0% (`25,230 -> 2,277` bytes) via synchronous `transcript_edited`
- [Reproducible multi-agent swarm demo](examples/swarm-demo/README.md) — zero-API-key test harness proving live `.nib/bin/run` rewriting, detached workers (`nib run -d`), and atomic `nib msg` delivery
- [Self-compacting transcript](examples/self-compacting/README.md) — let the model prune its own `transcript.json`
- [Multi-agent swarm](examples/multi-agent-swarm/README.md) — detached peers, atomic inbox messaging, shared transcripts
- [Editable `.nib/bin/run` scaffold](examples/editable-scaffold/README.md) — inject spawn logging & caps without touching Rust
- [Docker sandbox](examples/docker-sandbox/README.md) — run commands inside an isolated container via `"shell"`
- [Providers](examples/providers/README.md) — Anthropic, OpenAI, OpenRouter, DeepSeek, Gemini, Ollama

> **Security note:** `nib` runs the model's `bash` commands directly with your permissions and does not prompt before executing. Use [`examples/docker-sandbox/`](examples/docker-sandbox/README.md) or a VM when working on untrusted code. See [SECURITY.md](SECURITY.md).

## Credit

The core design follows **FreeHand** ([arXiv:2612.02442](https://arxiv.org/abs/2612.02442)): one shell tool, model-managed context, and a status meter. `nib` is an independent Rust implementation adding native Anthropic + zero-config provider routing, background commands, lock-free multi-agent messaging, and an editable `.nib/bin/` orchestration layer.

## License

[MIT](LICENSE)
