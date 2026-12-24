# Troubleshooting first runs

The messages `nib` prints for the common first-run problems, and what to do about each.

## `nib: no model set`

```
nib: no model set. Pass -m MODEL, set NIB_MODEL, or set an API key: ...
```

`nib` found no `-m`/`NIB_MODEL` and no `model` in `.nib/config.json`. A provider key alone is enough only for the interactive session. Pick one:

```sh
nib -m opencode-go/deepseek-v4.1-flash "fix tests"          # OpenCode Go
SAIL_API_KEY=... nib -m deepseek-ai/DeepSeek-V4.1-Flash-1214 "fix tests"   # Sail flex
ANTHROPIC_API_KEY=... NIB_MODEL=claude-sonnet-5-5 nib "fix tests"
NIB_API_BASE=http://127.0.0.1:11434/v1 NIB_MODEL=qwen3:8b nib "fix tests"
```

Or save it once in `.nib/config.json`:

```json
{ "model": "opencode-go/deepseek-v4.1-flash" }
```

## `claude/*`, `agy/*` and `codex/*` are refused (v0.3.6+)

Subscription CLI backends were removed in v0.3.6. `nib` exits with a message saying so; Claude Code, Codex and Antigravity run as their own agent sessions (for example as advisors), not as `nib` model backends. Use a non-prefixed provider instead:

```sh
nib -m opencode-go/deepseek-v4.1-flash "fix tests"   # OpenCode Go; sign in with: opencode auth login opencode --method device
nib -m claude-sonnet-5-5 "fix tests"                 # Anthropic API key
```

## An API key is set but not used

Keys are read from the environment by the name in `api_key_env` (default `NIB_API_KEY`). For a new agent with no server named, `nib` auto-detects `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY`, `ZAI_API_KEY` and `SAIL_API_KEY`. A model name that belongs to one provider (`claude-...`, `gpt-...`, `gemini-...`, `glm-...`, `deepseek-...`) needs that provider's key or `OPENROUTER_API_KEY`; without it nib names the key and sends nothing. The prefixes `opencode-go/` and `sail/` name the provider. Check the order of precedence: CLI flags / `key=value` > `NIB_*` environment variables > `.nib/config.json` > `~/.config/nib/config.json`.

**"its conversation would go to ..., and nobody has named that server for it":** the agent talked to a server that an older nib did not write down. Name the right one once: `nib -n NAME api_base=URL "go on"` (for the unnamed agent `nib -m MODEL api_base=URL "go on"`). `SAIL_API_KEY` is sent to Sail only; for a proxy of your own add `api_key_env=SAIL_API_KEY`.

If you use a gateway, set the endpoint and key (the default key variable is `NIB_API_KEY`):

```sh
NIB_API_BASE=https://your-gateway/v1 NIB_API_KEY=... nib -m my-model "task"
```

To read the key from a differently named variable, set `api_key_env` as a `key=value` override or in `.nib/config.json`:

```sh
NIB_API_BASE=https://your-gateway/v1 MY_GATEWAY_KEY=... nib -m my-model api_key_env=MY_GATEWAY_KEY "task"
```

## `command not found: nib` after installing

The shell installer puts `nib` in `~/.local/bin` (override with `NIB_INSTALL_DIR`). Add it to `PATH`:

```sh
export PATH="$HOME/.local/bin:$PATH"
nib --version
```

## `[nib] Stop reminder: end with one line: next wake: in 45m ...`

With `require_wake_decision: true` (off by default) `nib` reminds an agent once if it stops without saying whether it is done or should be woken later. If the next reply still has no valid line, nib arms a wake in 45 minutes. A wake later than 45 minutes needs the word `appointment` in its reason. End the final reply with one visible line:

```text
next wake: none (reason: task complete)
next wake: in 15m (reason: re-run tests after the edit)
next wake: 2026-12-18T09:00Z (reason: check CI)
```

The same state is managed with `nib wake --in 15m --reason "..."`, `nib wake --clear`, or `/wake` in the interactive session. A `next wake:` timestamp that is already in the past gets the same single reminder. For one-off scripted runs where you do not want this check, pass `require_wake_decision=false` as a setting or set `NIB_REQUIRE_WAKE_DECISION=0`.

## Context warnings and `context_overflow`

`nib` checks usage against `context_window` (auto-inferred from the model name). At `context_warn_pct` (default `67%`) it appends a `[nib WARNING]` to tool output; at `92%` a `[nib CRITICAL]`. When the estimated context reaches `context_window`, `nib` hands off automatically before calling the model: it compacts the transcript to the system messages plus the newest turns that fit in half the window, writes `.nib/agents/<name>/handoff.md` (goal, next-wake reason, tail of the last assistant message), logs an `auto_handoff` event in `events.jsonl`, and inserts a `[nib] context auto-handoff` note at the top of the kept turns telling the agent where the handoff note is. If a model call still overflows (for example with `context_window: 0`), the agent stops with status `errored` and reason `context_overflow`.

Fixes:

- Let the agent compact: edit `.nib/agents/<name>/transcript.jsonl` under its lock (`flock .nib/agents/<name>/transcript.lock <command>`), write atomically, then ping it (`nib -n <name> "continue"`).
- Or copy a shorter transcript over the current one while the agent is stopped.
- Set `context_window` to the real limit of your model (small local models are much lower than the inferred default of 200,000; `0` disables auto-handoff), or set `context_warn_pct` (`0` disables the warning).
- Set `max_output_tokens` lower if a single reply is filling the window.

## The registry says `running` but nothing is happening

A `running` entry whose pid is dead is a **crashed** agent (`status: crashed`, `reason: died` — distinct from `stopped` and `errored`). The next `nib wake`, `nib -n NAME ...` or `nib __reap` repairs the registry line and `meta.json` to `crashed`; check `.nib/agents/<name>/meta.json` and `events.jsonl`, fix the cause, and ping the agent — a message or due wake restarts it (through its recorded launcher wrapper when it has one). Stop a live agent with `kill -INT <pid>`, the pid from `.nib/agents.jsonl`; a plain `kill` counts as a crash.

## Skills are not in the system message

Skills are folders containing `SKILL.md` with `name` and `description` in the front matter. `nib` looks in `~/.agents/skills/`, `{root}/.agents/skills/`, `.nib/skills` (or `$NIB_STATE_DIR/skills`), `.claude/skills`, `~/.nib/skills` and `~/.config/nib/skills/` (plus any folders in the `skills` setting). `skills=off` disables them all. Only the name and description are injected; the agent reads the file body when the work matches. `AGENTS_DEPTH` (default `3`) limits how many rule tiers load.

## MCP tools are missing

`nib` merges `~/.agents/mcp-settings.json`, `{root}/.agents/mcp-settings.json` and `{root}/.mcp.json`; `mcpServers` entries use `stdio` or `http`, and `${ENV_VAR}` is expanded. If a server is misconfigured or fails to start, its tools will not appear in a session; run its command by hand with the same environment to see the error. The only built-in tools are `bash` and `view_image`; MCP tools are added on top.

## A local model replies in prose and never runs a command

Small local models often lack reliable tool calling. Either pick a tool-capable model or run with `--no-tools`, which removes the `bash` schema and asks for a single plain-text answer.

## Editing the transcript while a turn is running

`nib` takes `transcript.lock` only to append a finished reply, never while a model call is in flight. Edit under the lock and write atomically (temp file + rename): your edit lands first and the reply in flight is appended after it. `nib` records every external edit made while the agent runs in `events.jsonl` (`transcript_edited`) and `meta.json` (`edit_count`, `edit_history`).

## `invalid_transcript`: `transcript.jsonl` does not parse

When `transcript.jsonl` cannot be read (a bad hand-edit, a byte that is not UTF-8, a line cut off by a full disk), `nib` repairs it, both while the agent runs and when it starts: it keeps the damaged file as `transcript.corrupt-<ms>.jsonl` and goes on with the lines that can still be read, or with `transcript.last_good.jsonl` (the snapshot updated after every successful model call; also used to revert a transcript after an HTTP 400) when that has more messages. It says so on stderr and logs `transcript_autorecovered` in `events.jsonl`. A damaged transcript is never taken for an empty one.

If neither file has a readable message, or there is no room for the repaired file, nothing is changed. At start `nib` only prints the error. During a run the agent is recorded as `errored` with reason `invalid_transcript`, the broken `transcript.jsonl` is preserved and a `transcript.nib.jsonl` with nib's in-memory view is written next to it.

Fixes when that happens:

- Inspect `transcript.corrupt-<ms>.jsonl` (if present) and fix the broken line, or copy a known-good transcript back over `transcript.jsonl` while the agent is stopped, then ping it (`nib -n <name> "continue"`).
- If you edited the transcript by hand, write it atomically under `flock .nib/agents/<name>/transcript.lock` (temp file + rename) so a partial write cannot truncate it.

## Upgrading and rolling back

`nib` has no self-update command: an upgrade is a binary replacement. All agent state lives as plain files under `.nib/` (or `NIB_STATE_DIR`) and is not migrated by the installer, so a binary from an older or newer release can read the same state directory.

**Upgrade** to the latest release (the installer verifies the tarball against the release's `SHA256SUMS.txt` before replacing `~/.local/bin/nib`, or `NIB_INSTALL_DIR`):

```sh
cp ~/.local/bin/nib ~/.local/bin/nib.v$(nib --version | awk '{print $2}').bak   # optional backup
curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh
nib --version
```

**Pin or roll back** to a specific release by setting `NIB_VERSION`:

```sh
curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | NIB_VERSION=v0.3.13 sh
nib --version   # expected: nib 0.3.13
```

The installer exits non-zero on a checksum mismatch or when the downloaded binary cannot run on the host (for example glibc older than 2.35), and leaves the existing binary in place. To restore a backup you kept yourself, copy it back over `~/.local/bin/nib` (`install -m 0755 nib.v0.3.13.bak ~/.local/bin/nib`). Rollback does not touch `.nib/`; transcripts, goals, wakes and meters stay as they are, so agents resume where they stopped. A wake set by nib 0.3.22 or older is lost when the binary is replaced: set it again. New files written by a newer release (for example extra fields in `meta.json`) are ignored by older binaries.

See also: [CLI reference](CLI.md) · [Context Editing & Swarms](context-and-swarms.md) · [Settings](../README.md#settings) · [FAQ](../README.md#faq).
