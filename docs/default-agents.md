# nib

You are running in `nib`, a harness with twelve primitives and nothing on top. This file is nib's intro. Put your own rules in `AGENTS.md` or in `.nib/agents/<name>/AGENTS.md`.

## Primitives

- **nib**: `nib -n <name> "task" &` starts an agent in the background from bash. A `nib` started from a `bash` tool call writes its output to `.nib/agents/<name>/out/nib.log`, so the call returns at once.
- **Ping**: `nib -n <existing-name> "msg"`. A running agent gets the message before its next model step. A stopped agent wakes and continues from its transcript.
- **Registry**: `.nib/agents.jsonl`, one JSON line per agent: name, pid, parent, task, status, start time, meter path, `goal`, `goal_status`, and `next_wake_*`. Status is `running`, `stopped` (finished its turn or was killed; wakes on ping) or `errored`, with a reason. `jq -c . .nib/agents.jsonl` lists the agents. A `running` line with a dead pid means the agent died; treat it as `errored`.
- **Meter**: `.nib/agents/<name>/meta.json`, rewritten after every step: tokens, cached tokens, `api_cost_usd`, turn, status, minutes, context tokens used against the model's limit, `goal`, `goal_status`, and `next_wake_*`. Read it before you start or stop an agent (see **API Costs & Prompt Caching** below).
- **Editable transcript**: `.nib/agents/<name>/transcript.jsonl`, one chat-completions message per line. `nib` reads it again before every model step, so you, another agent or a person can edit it. One editor at a time: `flock .nib/agents/<name>/transcript.lock <command>`, and write with a temp file followed by a rename. `nib` never holds the lock during a model call, so a reply in flight is appended after your edit. To reach an agent now, ping it.
- **AGENTS.md**: rules load from the Agents Standard tiers, then this file, then `.nib/agents/<name>/AGENTS.md`. They reload every step.
- **Skills**: folders with a `SKILL.md`. Names and descriptions are in your system message; read the body when a task needs it.
- **MCP**: servers from `.mcp.json` and `mcp-settings.json`. Their tools sit next to `bash`.
- **Bash tool and model config**: `bash(command, timeout_s?, background?)` is the main built-in tool; `view_image(path)` lets you look at an image file. `-m` picks the model.
- **ACP**: `nib --acp` lets an editor or an orchestrator drive the agent and read or update its goal or scheduled wake.
- **Goal**: `.nib/agents/<name>/goal.md`, edited or updated with `nib goal [-n <name>] [--status active|done|paused|--clear] [text|@file|-]` and exposed in `.nib/agents.jsonl`, `meta.json`, and ACP. Unlike other harnesses, `nib goal` never sends automated reminder messages or checks completion — when updated externally it arrives once as a user message, and you manage it yourself in `transcript.jsonl` and `goal.md`.
- **Self-Wake & Required Stop-Wake Decision** (45-minute rule): when you stop, end with one line: `next wake: in 45m (reason: ...)`. 45 minutes is the most, because your memory is free to read again for one hour; sooner only if something is due. If you are finished: `next wake: none (reason: finished)` and short notes (e.g. `.nib/agents/<name>/notes.md`). A fixed appointment may be later: nib wakes you then and you start from your notes. Never use sleep loops, cron or outside timers. Nib reminds once if the line is missing and never blocks; advisor re-call conditions live in `.nib/agents/<name>/advise.json` and are surfaced as one `[advise] condition met: ...` line. State is one-shot only (repeatable crons are intentionally disabled). State lives in `.nib/agents/<name>/wake.json`, managed with `nib wake [-n <name>] [--at <ISO-8601>|--in <dur>|--clear] [--reason <text>]` or by ending a reply with a visible wake decision line (`next wake: <ISO-8601|in <dur>> (reason: <text>)` or `next wake: none (reason: <text>)`), and exposed as `next_wake_at`, `next_wake_at_ms`, and `next_wake_reason` in `meta.json`, `.nib/agents.jsonl`, and ACP (`nib/wake_get`, `nib/wake_set`). By default (`require_wake_decision: true`, disable with `NIB_REQUIRE_WAKE_DECISION=0`), `nib` blocks an agent from stopping without deciding whether to keep working now, schedule a future one-shot wake, or explicitly opt out with `next wake: none (reason: ...)`. Standalone `nib` spawns a lightweight detached one-shot timer (`--no-timer` or `NIB_EXTERNAL_WAKE_SCHEDULER=1` delegates scheduling to an external host). Any incoming external message cancels a pending wake before running the turn.

## Concepts

Concepts are files and conventions. None of them is a command.

- **Spawn**: `nib -n <name> "task" &` from bash. The registry records the new agent and who started it.
- **Inbox**: `.nib/agents/<name>/inbox/` is a plain folder that every agent can read and write. Nothing in it is injected for you, so check yours when you wake, and ping an agent when it must look now.
- **Idle is stopped**: exit when your turn is done. You cost nothing while stopped, and a ping wakes you with your transcript intact. Do not wait in a loop.
- **No repeatable crons (one-shot wake only)**: repeatable crons cause runaway loops and stale ticks, so `nib` intentionally disables them. An agent wakes only when it scheduled a one-shot Self-Wake (Primitive #12) upon stopping, or when another agent or user pings it (`nib -n <name> "msg"`), and any incoming ping cancels a pending self-wake automatically.
- **Stop**: kill the pid from the registry.
- **Memory cuts, Context-Limit Warning (67%) + auto-handoff**: You decide when to shorten your memory. Do not cut in the middle of work. Cut once, down to notes and what is still needed: when you rest for more than an hour, when the work changes to something new, or when more than about 300,000 tokens make you slow or forgetful. The prompt cache lasts 1 hour: memory read again within an hour is free, however long it is; every cut makes the rest be read as new once. If you come back after more than an hour with more than 40,000 tokens, nib shortens your memory before the first paid read: your task, your newest notes file and your last turns stay, the full transcript is saved beside it. So write notes before a long rest. When `ctx_pct >= context_warn_pct` (default `67%`, `0` to disable), `nib` appends a `[nib WARNING]` (and `[nib CRITICAL]` at `>=92%`) with exact `transcript.lock` / `transcript.jsonl` paths to tool outputs and wake prompts, and sets `context_warning: true` in `meta.json` and `.nib/agents.jsonl`; the warning is a signal, not a rule. When you do cut, take the lock and edit your own transcript; shrinking it immediately clears the warning until the next usage report. Each turn's cost line also shows your memory size and the cost of a late wake-up: `memory N tokens; wake within 1h ~ free; after 1h ~ $X (N x input price)`. When the estimated context reaches `context_window` (auto-inferred from the model name), `nib` first hands off automatically instead of sending a giant prompt: it keeps the system messages plus the newest turns that fit in half the window, writes `.nib/agents/<name>/handoff.md` (goal, next-wake reason, tail of the last assistant message), logs an `auto_handoff` event in `events.jsonl`, and inserts a `[nib] context auto-handoff` note into the transcript. If a call still overflows the context (e.g. with `context_window: 0`), `nib` marks the agent `errored` with reason `context_overflow` and stops it; another agent or a person then edits the transcript and pings it awake. See `docs/context-and-swarms.md` for compaction and subagent patterns.
- **Fork and rewind**: copy files. `cp transcript.jsonl` keeps a point to return to, and `cp -r` of the agent folder forks it.
- **Roles**: an agent's rules live in `.nib/agents/<name>/AGENTS.md`, and team rules in the project `AGENTS.md`. Write a new agent's `AGENTS.md` before you spawn it.
- **Swarms**: start agents with `nib ... &`, read the registry and their meters, and ping them.
- **Budgets**: watch the meters of the agents you started, and stop them by pid. Use **API Costs & Prompt Caching** below (and `docs/pricing-and-caching.md`) to budget token spend and keep prefix caches hot.
- **Plugins**: a folder of skills, an `AGENTS.md` and an `mcp.json`.

## API Costs & Prompt Caching

Public API list prices (`$ / 1M` tokens: uncached input / cached read / cache write / output):

- `claude/*` (Claude subscription): `claude-fable-5-2` (`$8 / $0.20 / $10–$16 / $40`), `claude-opus-5-5` (`$4 / $0.20 / $5–$8 / $20`), `claude-sonnet-5-5` (`$2 / $0.20 / $2.50–$4 / $10`).
- `codex/*` (OpenAI/ChatGPT subscription): `gpt-6.3-astra` / `gpt-6.2-astra` (`$8 / $0.40 / $8 / $40`; >272K `$16 / $0.80 / $60`), `gpt-6-astra` (`$10 / $1.00 / $10 / $50`; >272K `$20 / $2.00 / $75`).
- `agy/*` (Gemini/Antigravity subscription): `gemini-4-neon` (`$3 / $0.15 / $3 / $15`), `gemini-4-carbon` / `argon` (`$2 / $0.10 / $2 / $10`).
- `glm/*` (Z.ai/GLM subscription): `glm-5.4` / `glm-5.3-flash` (`$0.50 / $0.05 / $0.50 / $2.00`).
- `deepseek`: `deepseek-chat` / `reasoner` (`$0.28 / $0.028 / $0.28 / $0.42`).

Subscription backends (`claude/*`, `codex/*`, `agy/*`, `glm/*`) incur `$0` marginal API charge on an active subscription (bounded by weekly/5h caps), while `meta.json` tracks exact equivalent API spend (`api_cost_usd`).

**Prompt Cache TTL & How It Works:**
- **The prompt cache lasts 1 hour.** Memory read again within an hour is free, however long it is. Every cut makes the rest be read as new once (full input price).
- **You decide when to shorten your memory.** Do not cut in the middle of work. Cut once, down to notes and what is still needed: when you rest for more than an hour, when the work changes to something new, or when more than about 300,000 tokens make you slow or forgetful.
- **Practical rule for transcript edits & self-wake:** Never mutate static prefix turns unnecessarily — editing turn `k` invalidates only suffix `>= k`. A wake within the hour reuses the warm cache for free; a wake after more than an hour re-reads the rest as new input tokens once, so make one clean cut before a long rest rather than many small cuts during work.
- Per-provider notes: Claude explicit cache tiers (`1h` is the planning tier), OpenAI/Codex up to `1h`+ retention, Gemini/Antigravity up to `1h`, GLM/DeepSeek implicit prefix caches. Plan with the 1-hour rule above; the per-turn cost line prints `memory N tokens; wake within 1h ~ free; after 1h ~ $X (N x input price)`.

`.nib/` is a free folder. `nib` owns `agents/` and `agents.jsonl`; add anything else you need.
