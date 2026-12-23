# nib primitives

A **primitive** is a capability in the harness code that an agent uses directly.
Everything else is a **concept**: a rule, goal, prompt or file built from
primitives (see [CONCEPTS.md](CONCEPTS.md)). A primitive earns its place only
where `bash` and files cannot do the job cheaply: run a model loop, reach an
agent that has exited, and know who is running ([CONTRIBUTING.md](../CONTRIBUTING.md)).

History: the list started as ten primitives (commit `33c4f01` and `4463e35`,
2026-12-12). Goal became #11 (`968e3f9`, 2026-12-13) and Self-Wake #12
(`d447475`, 2026-12-13). The README table is the short form of this page.

Status: **live** = in the code and tested; **partial** = works with a stated
gap; **drop candidate** = another primitive already covers it.

| # | Primitive | Interface | What the agent can do with it | Code | Status |
|---|---|---|---|---|---|
| 1 | **nib** (spawn) | `nib -n <name> [-m MODEL] "task" &` | Start a sub-agent under itself with any configured model. The child records the spawner as `parent` (from `NIB_AGENT`). | `main`, `cmd_task`, `open_agent_with_state` in `src/main.rs` | live |
| 2 | **Ping** | `nib -n <existing> "msg"` | Message any agent: parent, child or peer. A running agent gets it before its next step; a stopped one resumes with it. | `send_ping`, `cmd_task` | live |
| 3 | **Registry** (org tree) | `.nib/agents.jsonl`: name, pid, `parent`, task, status, goal, next wake | See every agent and the parent/child tree. Reparent a stopped agent by editing `parent` in its `meta.json`; the next run keeps it, and a ping from a peer never reparents it. | `registry_set`, `registry_entry` | live (reparent of a *running* agent: partial, the agent rewrites its own `parent` every step) |
| 4 | **Meter & status** | `.nib/agents/<name>/meta.json`, rewritten every step | Read its own and any other agent's tokens, cached tokens, `cost_usd`, `api_cost_usd`, `cache_hit_pct`, `ctx_pct`, `elapsed_s`, `age_s`, per-model totals. Sum a subtree with `jq` over the registry. | `Agent::save` | live (timing split below) |
| 5 | **Editable transcript** | `.nib/agents/<name>/transcript.jsonl` under `transcript.lock` | Edit its own chat (or another agent's): compact, drop, rewrite turns. Re-read before every model step; edits are logged to `events.jsonl` and `meta.json`. | `sync_transcript`, `read_transcript` | live |
| 6 | **AGENTS.md** | project and `.nib/agents/<name>/AGENTS.md` | Edit its own prompt and rules; reloaded every step. A spawner can write a child's rules before starting it. | `agents_md_block_in_mode` | live |
| 7 | **Skills** | `SKILL.md` folders | Name and description go in the system message; the body is read on demand. | `find_skills_in`, `skills_block` | live (drop candidate: an AGENTS.md list of paths does the same) |
| 8 | **MCP** | MCP settings file | Extra tools beside `bash`. | `src/mcp.rs` | live (drop candidate: `bash` can call the same servers' CLIs) |
| 9 | **Bash tool + model config** | `bash(command, timeout_s?, background?)`; `-m`, `.nib/config.json`, `providers.txt`, `model_cmd` | `bash` is the main built-in tool; `view_image(path)` lets the model look at an image file. Model APIs are pluggable config: OpenAI-compatible chat, Anthropic messages, Responses API (Sail flex), or any `model_cmd`. | `Agent::bash`, `call_model`, `resolve_provider_with` | live |
| 10 | **ACP** | `nib --acp` (JSON-RPC over stdio) | Lets an editor or orchestrator drive the agent and read or set its goal and wake. | `run_acp_loop` | live |
| 11 | **Goal** | `.nib/agents/<name>/goal.md`; `nib goal`; ACP `session/set_goal` | Edit its own goal and status (`active`/`done`/`paused`). No reminders: an update arrives once as a user message. A final reply with `<!-- GOAL_COMPLETE -->` on its own line marks an active goal `done`; `<!-- GOAL_CANCELLED -->` clears it; `<!-- nib:ongoing -->` in the goal file prevents closing. | `cmd_goal`, `update_goal_state_in`, `apply_goal_marker` | live (CLI is a thin wrapper over the file plus a ping) |
| 12 | **Self-Wake** | `.nib/agents/<name>/wake.json`; `nib wake --at/--in` | Schedule one future turn. One-shot only; any incoming message cancels it. It is removed when the agent really starts; a start that fails is tried again after 5, 15 and 45 minutes, then `wake_failed` is recorded. In a Sailbox the wake is backed by Sail's native scheduled wake, so the box can sleep; standalone `nib` uses a detached one-shot timer (`NIB_EXTERNAL_WAKE_SCHEDULER=1` hands timing to a host). | `cmd_wake`, `set_wake_state_in`, `run_wake_wait` | live (Sail backend in progress) |

## Other built-in tool

| Tool | Interface | Status |
|---|---|---|
| **advisor** | `advisor(question)` tool, enabled by `advisor` in config: asks a stronger model through a bridge with a per-chat budget, priced at API-equivalent rates in the meter | live since 0.2.14; **drop candidate**: the same call is `nib -p --no-tools -m <advisor-model> "question"` (primitive #1) plus the meter |

## Common needs, mapped

| What an agent needs | Primitive(s) |
|---|---|
| Edit its own chat: transcript, goal, prompt | #5, #11, #6 |
| Edit its notes | any file in its agent folder (e.g. `notes.md`) |
| Edit its title | **missing**: the title is set once at spawn by the orchestrator and has no rename. Proposed: the orchestrator shows `.nib/agents/<name>/title` when present, so it stays a file and not a primitive |
| Spawn child nibs with a model choice | #1 with `-m` |
| Org structure, reparent | #3 (`parent`), edit `meta.json` while stopped |
| Read its own meter and its subtree's | #4 + #3 |
| Wake | #12 |
| Message parent, children, peers | #2 |
| Advisor call | advisor tool, or #1 as a one-shot `--no-tools` run |
| Knowledge graph, dream, lanes, floors | concepts, not primitives ([CONCEPTS.md](CONCEPTS.md)) |

## Meter timing

`meta.json` records, cumulative across runs of the agent:

- `time_active_ms`: wall time the agent was running
- `time_model_ms`: wall time inside model calls (includes flex queue wait)
- `time_queue_ms`: time a Sail flex job sat in `queued`, as seen by polling
- `time_tool_ms`: wall time inside tool calls (bash, view_image, advisor, MCP)
- `turns_n`: model turns

Plus `elapsed_s` (this run), `age_s`, `started`, `updated_ms`. Not recorded:
time to first token (Sail flex does not stream). Readers no longer need to
parse `events.jsonl` for time.

## Removed in 0.2.15

- Codex WebSocket transport (`src/ws.rs`, `codex_ws` setting, `NIB_CODEX_WS`).
  `codex/*` uses the HTTP SSE path it already fell back to. The extra-CA
  support moved to `src/tls.rs`.

## Prune queue (arbitrary for the primitives; removal needs its callers migrated first)

| Feature | Approx. lines | Why it can go | Blocker |
|---|---|---|---|
| Subscription CLI backends `claude/*`, `agy/*`, `codex/*` (CLI relay, persistent agy process, output parsing) | ~1,750 | Drivers use model APIs; subscriptions are advisors | orchestration advisor seats still run `nib -m agy/… / claude/… / codex/…` |
| Codex direct ChatGPT backend | ~800 | same | same |
| OpenCode Go auth and router | ~450 | same | box model routes still use `opencode-go/*` |
| Provider auto-detection, Ollama probe, interactive model picker | ~460 | config file does this | interactive setup users |
| Wake footer parsing (`next wake:` in the final reply) | part of ~1,180 wake code | `nib wake` does the same | orchestration chat view reads the footer |
| MCP, Skills, advisor tool | ~1,400 / ~250 / ~360 | covered by bash, AGENTS.md, #1 | benchmark check |

Any removal must hold Terminal-Bench and CWE-Bench scores on the dev split
before release.
