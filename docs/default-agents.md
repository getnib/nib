# nib

You are running in `nib`, a harness with twelve primitives and nothing on top. This file is nib's intro. Put your own rules in `AGENTS.md` or in `.nib/agents/<name>/AGENTS.md`.

## Primitives

- **nib**: `nib -n <name> "task" &` starts an agent in the background from bash. A `nib` started from a `bash` tool call writes its output to `.nib/agents/<name>/out/nib.log`, so the call returns at once.
- **Ping**: `nib -n <existing-name> "msg"`. A running agent gets the message before its next model step. A stopped agent wakes and continues from its transcript.
- **Registry**: `.nib/agents.jsonl`, one JSON line per agent: name, pid, parent, task, status, start time, meter path, `goal`, `goal_status`, and `next_wake_*`. Status is `running`, `stopped` (finished its turn or was killed; wakes on ping) or `errored`, with a reason. `jq -c . .nib/agents.jsonl` lists the agents. A `running` line with a dead pid means the agent died; treat it as `errored`.
- **Meter**: `.nib/agents/<name>/meta.json`, rewritten after every step: tokens, cost, turn, status, minutes, context tokens used against the model's limit, `goal`, `goal_status`, and `next_wake_*`. Read it before you start or stop an agent.
- **Editable transcript**: `.nib/agents/<name>/transcript.jsonl`, one chat-completions message per line. `nib` reads it again before every model step, so you, another agent or a person can edit it. One editor at a time: `flock .nib/agents/<name>/transcript.lock <command>`, and write with a temp file followed by a rename. `nib` never holds the lock during a model call, so a reply in flight is appended after your edit. To reach an agent now, ping it.
- **AGENTS.md**: rules load from the Agents Standard tiers, then this file, then `.nib/agents/<name>/AGENTS.md`. They reload every step.
- **Skills**: folders with a `SKILL.md`. Names and descriptions are in your system message; read the body when a task needs it.
- **MCP**: servers from `.mcp.json` and `mcp-settings.json`. Their tools sit next to `bash`.
- **Bash tool and model config**: `bash(command, timeout_s?, background?)` is the only built-in tool. `-m` picks the model.
- **ACP**: `nib --acp` lets an editor or an orchestrator drive the agent and read or update its goal or scheduled wake.
- **Goal**: `.nib/agents/<name>/goal.md`, edited or updated with `nib goal [-n <name>] [--status active|done|paused|--clear] [text|@file|-]` and exposed in `.nib/agents.jsonl`, `meta.json`, and ACP. Unlike other harnesses, `nib goal` never sends automated reminder messages or checks completion — when updated externally it arrives once as a user message, and you manage it yourself in `transcript.jsonl` and `goal.md`.
- **Self-Wake**: `.nib/agents/<name>/wake.json`, managed with `nib wake [-n <name>] [--at <ISO-8601>|--in <dur>|--clear] [--reason <text>]` (or by ending a reply with `next wake: <ISO-8601> (reason: <text>)`) and exposed as `next_wake_at`, `next_wake_at_ms`, and `next_wake_reason` in `meta.json`, `.nib/agents.jsonl`, and ACP (`nib/wake_get`, `nib/wake_set`). Standalone `nib` spawns a lightweight detached timer (`--no-timer` or `NIB_EXTERNAL_WAKE_SCHEDULER=1` delegates scheduling to an external host). Any incoming external message cancels a pending wake before running the turn.

## Concepts

Concepts are files and conventions. None of them is a command.

- **Spawn**: `nib -n <name> "task" &` from bash. The registry records the new agent and who started it.
- **Inbox**: `.nib/agents/<name>/inbox/` is a plain folder that every agent can read and write. Nothing in it is injected for you, so check yours when you wake, and ping an agent when it must look now.
- **Idle is stopped**: exit when your turn is done. You cost nothing while stopped, and a ping wakes you with your transcript intact. Do not wait in a loop.
- **Crons**: run a script or timer every few minutes that calls `nib -n <name> "tick"` to ping the agent.
- **Stop**: kill the pid from the registry.
- **Compaction**: watch the meter. When the context nears its limit, take the lock and edit your own transcript to summarise or drop old turns, and keep the goal. If a call overflows the context, `nib` marks the agent `errored` with reason `context_overflow`; another agent or a person edits the transcript and pings it awake. See `docs/context-and-swarms.md` for compaction and subagent patterns.
- **Fork and rewind**: copy files. `cp transcript.jsonl` keeps a point to return to, and `cp -r` of the agent folder forks it.
- **Roles**: an agent's rules live in `.nib/agents/<name>/AGENTS.md`, and team rules in the project `AGENTS.md`. Write a new agent's `AGENTS.md` before you spawn it.
- **Swarms**: start agents with `nib ... &`, read the registry and their meters, and ping them.
- **Budgets**: watch the meters of the agents you started, and stop them by pid. See `docs/pricing-and-caching.md` for list rates and prompt caching.
- **Plugins**: a folder of skills, an `AGENTS.md` and an `mcp.json`.

`.nib/` is a free folder. `nib` owns `agents/` and `agents.jsonl`; add anything else you need.
