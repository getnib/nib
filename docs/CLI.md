# CLI reference

One binary. Everything it keeps is under `.nib/` (or `$NIB_STATE_DIR`). Run `nib --help` for the short version; this page is the long one.

## Synopsis

```text
nib                                            interactive session (when stdin/stdout are a terminal)
nib -i [-n NAME] [-m MODEL] [--fresh]          start the interactive session explicitly
nib [-n NAME] [-m MODEL] [--fresh] [--no-tools] <task|@file|->
                                               run one task and exit when it ends; `-` reads the task from stdin
nib -p ...                                     the same, explicitly (print mode)
nib -n <name> "task" &                         start an agent in the background
nib goal [-n NAME] [--status S|--clear] [text|@file|-]
                                               read or set the chat-scoped goal.md
nib wake [-n NAME] [--at ISO|--in DUR|--clear] [--reason TEXT] [--json]
                                               one-shot self-wake only
nib eta set TITLE --eta HH:MM --cost USD [--why TEXT] [--org ORG] [--id ID] [--chat THR] [--agent NAME]
nib eta close ID [--cost ACTUAL] | nib eta list [--org ORG] | nib eta
                                               ETA + predicted cost per work item (delegates to nib-eta on PATH)
nib scaffold [--org ORG] [--print|--snapshot]
                                               print or snapshot the current org scaffold (delegates to nib-scaffold on PATH)
nib --acp                                      Agent Client Protocol server (JSON-RPC over stdio)
nib -V | --version                             print the version
nib -h | --help                                print the built-in help
```

The command is always `nib`. The task is text, `@file`, or `-` for stdin.

## Global flags

| Flag | Meaning |
| --- | --- |
| `-n`, `--name NAME` | The agent, kept in `.nib/agents/NAME` (default: `main`). |
| `-m`, `--model MODEL` | Model ID: `opencode-go/*`, `sail/<model>`, or an API model ID. Subscription prefixes `claude/*`, `agy/*`, `codex/*` were removed in v0.3.6 and are refused. |
| `-i`, `--interactive` | Force the interactive session. |
| `-p`, `--print` | Force a single task run, even in a terminal. |
| `--fresh` | Drop the agent's transcript and meter before it starts. |
| `--no-tools` | Omit the `bash` tool schema and answer in one turn. |
| `key=value` | Override any setting for this run: `max_turns=0`, `api_base=...`, `context_window=...`, ... See [Settings](../README.md#settings). |

A task sent to an agent that is already running is a **message**: it arrives before that agent's next model step and the command returns at once. A task sent to a stopped agent wakes it and continues from its transcript.

## `nib goal`

```text
nib goal [-n NAME] [--status active|done|paused | --clear] [--no-ping] [--json] [text|@file|-]
```

Reads or sets the chat-scoped goal in `.nib/agents/NAME/goal.md`, mirrored as `goal` / `goal_status` in `.nib/agents/<name>/meta.json`, `.nib/agents.jsonl` and ACP. Setting the goal delivers one plain user message into `transcript.jsonl` (`--no-ping` skips it). `--clear` removes the goal and cannot be combined with goal text. To close an active goal, the agent ends a final reply with `<!-- GOAL_COMPLETE -->` on a line of its own (`<!-- GOAL_CANCELLED -->` clears the goal; cancel wins if both appear); quoting either marker mid-line does nothing. A goal file with the line `<!-- nib:ongoing -->` is never closed by a marker, and paused or done goals are left alone. `nib goal` never sends automated reminders and never polls for completion: the agent manages the goal itself.

## `nib wake`

```text
nib wake [-n NAME] [--at <ISO-8601> | --in <dur> | --clear] [--reason <text>] [--no-timer] [--json] [reason]
```

Schedules **one** self-wake for the agent. Durations need a unit: `30s`, `15m`, `2h`, `1d`. State lives in `.nib/agents/NAME/wake.json` and surfaces as `next_wake_at`, `next_wake_at_ms`, `next_wake_reason` in `meta.json` and `.nib/agents.jsonl`.

- Repeatable crons are intentionally disabled; there is no `--every`/`--cron`.
- In standalone mode `nib` spawns a lightweight detached one-shot timer. `--no-timer` or `NIB_EXTERNAL_WAKE_SCHEDULER=1` leaves timing to an external host. `NIB_WAKE_BIN` points at an alternate wake handler.
- Waiting wakes survive an update of nib. On Linux a link named `nib (deleted)` may stand beside `nib` for a while after one: timers started by nib 0.3.22 or older find the new program through it. nib removes it when the last of them has ended.
- Any incoming external message (a ping, a new task) cancels the pending wake automatically, so there is no duplicate turn.
- An agent can also arm a wake by ending a reply with a visible line: `next wake: <ISO-8601 | in 12m> (reason: ...)`.
- **A limit you set ends the agent.** At `max_turns`, `max_cost_usd` or `max_minutes` the run stops and nothing starts the agent again by itself; a wake it has set in that run is removed. A message starts it again, and the limits count anew. Limits on the command line hold until the next message, also for runs that nib starts by itself, each of them counted for itself.
- **Auto-rearm after an abnormal stop.** When a run ends because of a `model_error`, `context_overflow` or the built-in 200 turns (nobody set `max_turns`) and no future wake is armed, `nib` arms one for `auto_rearm_delay_s` from now (`auto_rearm_overflow_s` for `context_overflow`) with reason `auto-rearm after <why> stop`, so the agent does not go silent. While the model does not answer, each further `model_error` doubles the delay, up to 30 minutes; a message is always tried at once. It is logged as an `auto_rearm` event. `auto_rearm=false` (or `NIB_AUTO_REARM=0`) turns it off; an already-armed future wake is left alone.

## `nib __reap` (alias `nib reap`)

```text
nib __reap [--json]
```

Runs the missed-wake reaper once and prints what changed (`reaped` / `crashed` / `delivered` / `rearmed`, or `nib: no stale agents`). `nib -n NAME ...` and `nib wake ...` run the same pass automatically, so a stale agent is repaired on the next ping or wake call. `cat`, `jq` and a `nib goal` that only reads do not repair a dead-pid `running` line.

- **A dead pid is never `running`.** A `.nib/agents.jsonl` entry with `status: running` and a dead pid (a zombie counts as dead; a live `__wake-wait` timer does not keep it running) is `crashed` — distinct from `running`, `stopped` and `errored`. A `nib` command that looks the line up rewrites it to `status: crashed`, `reason: died` (and `meta.json` the same, plus one `crashed` event). The reaper sets `status: crashed`, `reason: reaped`, `pid: null` in the registry line and `meta.json`, appends a `reaped` event, and logs `nib: reaped NAME (...)`.
- **A message or due wake restarts a dead agent.** `nib -n NAME "msg"` for a crashed agent starts it again (it does not queue into the void); if the agent ran under its own launcher wrapper (`launcher` recorded from `NIB_WAKE_BIN`, e.g. `nib-wake-opus` for a `model_cmd` agent), the restart spawns through that wrapper, never plain `nib`. A due/overdue wake is delivered the same way.
- **The end of a sender does not end the turn.** `nib -n NAME "msg"` starts the turn in a process of its own, shows its output and waits for it. `timeout`, Ctrl-C, a tool's time limit or a closed terminal ends only the waiting; until the next message the output is in `.nib/agents/NAME/out/restart-*.log`. To stop the agent itself, use its pid from the registry. `nib -p` runs stay part of their caller and end with it.
- **Queued wakes are delivered.** If the reaped (or any other) agent still has a `wake.json` whose `__wake-wait` timer is gone: an overdue wake (`wake_at_ms <= now`) is cleared and fired now as `[self-wake] <reason>` (logged as `wake_fire`, `source: reap`); a future wake gets a new timer.
- **Skipped when the host schedules wakes.** With `NIB_EXTERNAL_WAKE_SCHEDULER=1` the wake-timer checks are off (the external scheduler owns delivery); only stale statuses are reaped.
- On a busy box, run `nib __reap` at boot/resume and from the watchdog.

## `nib eta` and `nib scaffold`

```text
nib eta set TITLE --eta HH:MM --cost USD [--why TEXT] [--org ORG] [--id ID] [--chat THR] [--agent NAME]
nib eta close ID [--cost ACTUAL]
nib eta list [--org ORG]
nib eta
nib scaffold [--org ORG] [--print|--snapshot]
```

`nib` does not implement these itself: it hands the arguments to the `nib-eta` / `nib-scaffold` helper found on `PATH` (the `ops/nibops/nib-eta.py` and `nib-scaffold.py` shims in nib-orchestration) and passes the helper's exit code through. If the helper is missing it prints `nib: nib-eta not runnable (...)` and exits `127`. `nib eta` tracks ETA + predicted cost per work item (`set`, `close --cost`, `list`); `nib scaffold` prints or publishes (`--snapshot`) the current org scaffold. `nib` preserves the `eta` field in `meta.json` when it rewrites the meter.

## `nib --acp`

Speaks the [Agent Client Protocol](https://agentclientprotocol.com) (JSON-RPC 2.0 over stdio) so an editor or orchestrator can drive `nib` with its `bash` tool (`view_image` included) and `.nib/` state. It exposes the goal (`session/get_goal`, `session/set_goal`, `goal_update`) and the self-wake (`nib/wake_get`, `nib/wake_set`, `wake_update`) in addition to turns. Editor setup examples are in the [README](../README.md#editor-and-acp).

## Interactive session

Streams the reply, prints each command before running it, and Ctrl+C stops the current turn without leaving the session.

| Input | Effect |
| --- | --- |
| `/help` (`/h`, `/?`) | Built-in command list. |
| `/diff` | Show `git status` and `git diff` in the workspace. |
| `/cost` | Show tokens, cached tokens, cost and transcript size. |
| `/model [NAME [api_base=URL]]` | Show or switch the model for the next turn. When the model runs at another server, nib asks for the address first. |
| `/goal [TEXT\|status S\|clear]` | Read, set or update the chat goal. |
| `/wake [DUR\|ISO [REASON]\|clear]` | Show, arm or clear the one-shot self-wake. |
| `/clear` | Reset the conversation history for a new task. |
| `/exit`, `/quit` | Save state and exit. |
| `!<cmd>` | Run a local shell command without calling the model. |
| `<line>\` | Continue the prompt across multiple lines. |

## How an agent is started

A message never decides how a named agent runs. `agents/NAME/start.json` holds it:

```json
{"state_dir": "/home/me/.nib", "env": {"NIB_ROOT": "/home/me/project", "NIB_MODEL": "..."}, "set": {"model": "..."}}
```

- `env`: `NIB_ROOT`, `NIB_WAKE_BIN` (the launcher), `NIB_MODEL`, `NIB_MODEL_CMD`, `NIB_API_BASE`, `NIB_API_FORMAT`, `NIB_REASONING_EFFORT`, `NIB_TAIL_EFFORT` and `NIB_TAIL_EFFORT_TURN` as they were when the agent was created. Keys such as `NIB_API_KEY` are not kept: they come from the shell or the launcher that starts the agent.
- `set`: later changes with `-m`, `model=...`, `model_cmd=...`, `api_base=...`, `api_format=...`, `api_key_env=...` or `/model`.
- **The server is kept apart, in `agents/NAME/server.json`,** also for the unnamed agent `main` and for editor sessions. nib writes it before the agent's first request. From then on the conversation goes to no other server until you name one: `api_base=URL` with a message, `/model NAME api_base=URL` in a session, for `main` also `NIB_API_BASE`, and `api_base` in the config file the agent got its server from; nib says so when it moves. The shell of another agent and a wake name nothing. A provider key in the shell, a model name or a lost config file never move it. `-m` changes only the model; when only another provider has that model, nib stops and shows the line that moves the agent.
- An agent with a conversation from nib 0.3.24 or older has no such file. `NIB_API_BASE` in your shell or `api_base` in a config file names its server; an agent that last ran on Sail stays there. Otherwise nib stops before the first request, says where the conversation would have gone, and keeps the message. Name the server once: `nib -n NAME api_base=URL "go on"`; for the unnamed agent with its model: `nib -m MODEL api_base=URL "go on"`. `nib wake -n NAME --start` shows model, server and launcher of the next start and whether nib would stop (`"starts":false`, `"why_not"`); it sends and changes nothing.
- nib does not follow a redirect of a model server; it shows the address.
- A model that came from a config file is not copied here; editing that file still changes the agent.
- `-m` is recorded with that model's first answer. A running agent does not take it; nib says so.
- When a config file cannot be read or does not parse, nib does not go on without it, whatever else is known: it keeps the message, names the file and the line and exits with 1.
- Every refusal keeps the message of an agent that already has a conversation, and its wake stays set: it comes again every 45 minutes until the agent can start.
- An agent of an older nib has no such file. It is started with the setup, its project's or the sender's, that gives the model it last ran on. When there is none and the model's name does not say where it runs, nib keeps the message in the transcript (or sets the due wake again, 45 minutes later), calls no model and exits with 1.
- `NIB_API_KEY` of the sender is not used for an agent that works with another server than the sender's variables, config or command line name.
- An agent started by another agent takes over its project, not its launcher.
- To change anything else, such as the launcher, edit the file while the agent is stopped.

`nib -n NAME` looks for the agent in `~/.nib` first, whatever folder it is run from, unless `NIB_STATE_DIR` or `NIB_ROOT` is set, or the project's own `.nib` has an agent of that name with a `start.json`. The unnamed agent `main` belongs to the folder and the shell it is used from.

## Environment variables

| Variable | Meaning |
| --- | --- |
| `NIB_MODEL` | Default model (`-m` wins). Like the other model variables it counts when a named agent is created; after that the agent keeps its own (see [How an agent is started](#how-an-agent-is-started)). |
| `NIB_ROOT` | Project root; rules and `.nib/` are resolved from here. Defaults to `AGENTS_ROOT`, else the nearest folder with a `.nib`, from the directory where you launched `nib` upwards, else that directory. |
| `NIB_STATE_DIR` | Override only where state goes (default `<root>/.nib`). Always set in every agent shell and child process; a value nested inside another `.nib` (`X/.nib/.nib`) collapses to the outer `.nib`, and a `.nib` folder is never used as the project root. |
| `NIB_API_BASE`, `NIB_API_KEY`, `NIB_API_FORMAT` | OpenAI- or Anthropic-compatible endpoint, key and wire format. |
| `NIB_MODEL_CMD` | Command that receives the request JSON on stdin and writes the response JSON on stdout. |
| `NIB_REASONING_EFFORT` | `low`, `medium`, `high` where the provider supports it. |
| `NIB_AGENT` | The agent name stamped into registry entries and child processes. |
| `NIB_REQUIRE_WAKE_DECISION` | `1` reminds an agent once that stops without a wake decision, then arms a wake in 45 minutes. Default `0`. |
| `NIB_FINISH_CHECK` | One-shot runs: how many times nib sends the model back to test the result against the task text before the run ends (`0` = off, default). Same as the `finish_check` setting. |
| `NIB_TRUST_PROJECT` | `1`: use the settings every project brings without asking, for everything started from this shell. See `nib trust`. |
| `NIB_AUTO_REARM` | `1` (default) arms a wake after an abnormal stop when none is set; `0`/`false`/`off` disables. |
| `NIB_AGENT_CODE` | `0` (default). `1`: on Sail, a fixed code of the agent's own in the first line and the cache key, so that agents with the same folder and name in many containers do not all share one server. Useful when comparing versions; it does not make replies faster on average. |
| `NIB_AUTO_REARM_DELAY_S` | Delay in seconds for the auto-rearmed wake (default `120`; `auto_rearm_overflow_s`, default `1800`, after `context_overflow`). |
| `NIB_EXTERNAL_WAKE_SCHEDULER` | `1` delegates wake timing to an external host (same as `--no-timer`). |
| `NIB_WAKE_BIN` | Alternate wake timer executable. |
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY`, `ZAI_API_KEY`, `SAIL_API_KEY` | Provider keys. `nib` also uses a signed-in `opencode` CLI without a key. |
| `NIB_TAIL_EFFORT`, `NIB_TAIL_EFFORT_TURN` | Env defaults for the `tail_effort` / `tail_effort_turn` settings. |
| `NIB_COLOR` | `1` forces colour in the interactive session; `NO_COLOR` disables it. |
| `NIB_QUIET` | Set (any value) to silence progress output in non-interactive runs; the closing `done` and `cost` lines stay. |
| `NIB_SKIP_OLLAMA` | `1` skips probing local Ollama models at startup. |
| `OLLAMA_HOST` | Ollama endpoint probed for local models (default `http://127.0.0.1:11434`). |
| `AGENTS_ROOT` | Root for project `AGENTS.md` rules; `NIB_ROOT` wins over it. |
| `NIB_ORG`, `NIB_ADVISOR_*` | Labels and limits for the `advisor` tool. See [Providers](../README.md#providers). |
| `NIB_OWNERS_FILE` | Owners map (JSON: agent name → Sailbox id; also accepts `{"owners": {...}}`, and the `agents-index.json` shape `{"agents": {name: {"box": "sb_..."}}}`). Default `/var/lib/nibtree/owners.json`. When a box has an owners map and `SAILBOX_ID` set and `NAME` belongs to another box, `nib -n NAME <message>` **delivers the message to that box through the ops relay** (one request in `.nib/ops/outbox`, `op=ping_name`) and prints the home box it routed to; it never creates or wakes a local copy. `nib -i -n NAME` and `nib wake -n NAME` refuse (exit 1, naming the owner box). |
| `NIB_OWNERS_GS` | Optional `gs://` URL of the owners map. Used only when the local file is missing: best-effort `gcloud storage cat` with a 3s hard timeout, cached back to `NIB_OWNERS_FILE`. Any failure is silent (no map = guard off). |
| `SAILBOX_ID`, `NIB_BOX_ID` | This box's id, compared against the owners map and against a local agent dir's `meta.json` `box` / `sailbox_id` / `sailbox` field. Unset = the owners map is not checked, but `nib -n NAME <message>` still treats an agent whose `meta.json` names a box as foreign. Full and short `sb_xxxxxxxx` ids match by prefix. |
| `NIB_CROSS_BOX_WAIT_S` | How long `nib -n NAME` waits for the ops relay result after queueing a cross-box message (default `25`; `0` returns as soon as the request is queued). |

The guard has two halves (#85): (1) the owners map says NAME belongs to another box; (2) a local agent dir exists but its `meta.json` records another box — it was copied/forked from there, and waking it would run a stray duplicate. In both cases `nib -n NAME <message>` routes the message to that box through the ops relay (`op=ping_name`; the relay resolves the global name index and pings the home box) and reports where it went — there is no override env (`NIB_ALLOW_CROSS_BOX` was removed 2026-12-22: agents used it to make 78 stray local copies). To message by name from the shell, `ops/nibops/nib_msg.py NAME <message>` does the same resolution and refuses an unknown name unless `--new`. Unit tests (`cargo test`) run in-process, so under `cfg(test)` the guard ignores ambient `SAILBOX_ID` / owners-map env and stays off.

Precedence: CLI flags / `key=value` > `NIB_*` environment variables > `.nib/config.json` > `~/.config/nib/config.json`.

## Sail flex queue waits

When a Sail (flex) call sits in the provider queue for more than 60s, `nib` records the wait and starts the next turn with a `[nib queue]` notice: the previous model call waited `Ns` in the Sail flex queue (a provider-side stall, not a tool or context problem) and there is no need to retry the model because of it. The meter exposes `queue_wait_s` (most recent single wait over the threshold this run, whole seconds) and `queued_s` (total queued time this run), and each wait over the threshold is appended to `events.jsonl` as a `queue_wait` event with `queued_ms`, `queued_s` and `threshold_s`.

## Files and state

```text
.nib/
  agents.jsonl              registry: one line per agent (name, pid, parent, task, status, goal, next_wake_*)
  AGENTS.md                 nib's short built-in intro (docs/default-agents.md)
  config.json               settings
  agents/<name>/
    transcript.jsonl        the conversation, one message per line (editable under the lock)
    transcript.lock         lock for transcript edits
    transcript.last_good.jsonl  last-known-good snapshot, updated after each successful model call
    transcript.corrupt-<ms>.jsonl  a broken transcript.jsonl kept aside when nib auto-recovered
    start.json              how the agent is started: project, launcher, model settings
    server.json             the server its conversation goes to
    run.lock                held by the process that runs the agent
    model.json              the running model_cmd program, there only during the call
    goal.md                 chat-scoped goal document
    wake.json               scheduled self-wake state (if armed)
    handoff.md              auto-handoff note written when context reaches context_window
    meta.json               the meter: age_s, turn, status, tok_in / tok_cached / tok_out / tok_cache_write, ctx, ctx_pct, cost_usd, api_cost_usd, cache_hit_pct, edit_count / edit_history, goal / goal_status, next_wake_at* / next_wake_reason, eta, box, queue_wait_s / queued_s
    events.jsonl            transcript edit and goal/wake event log
    AGENTS.md               this agent's rules (optional)
    inbox/                  plain folder, yours to use
    out/                    full tool output when truncated
```

`.nib/` is a free folder: `nib` owns `agents/` and `agents.jsonl`, you may add anything else. Stop an agent with `kill -INT <pid>`, the pid from the registry: it saves its state and rests until the next message. A wake it has set stays; `nib wake -n NAME --clear` removes it. After a plain `kill` it counts as crashed, and nib resumes it about a minute later. Read the meter with `jq . .nib/agents/<name>/meta.json`, the registry with `jq -c . .nib/agents.jsonl`.

See also: [Primitives](PRIMITIVES.md) · [Concepts](CONCEPTS.md) · [Settings](../README.md#settings) · [FAQ](../README.md#faq).

## Task heartbeat (automatic)

On every agent turn the harness writes one local file, `.nib/agents/<name>/heartbeat`, with a
single line of JSON (`agent`, `turn`, `ts_ms`, `task_id` from `NIB_TASK_ID` when set, and a short
preview of the latest user text). It never spawns a child process and makes no HTTP request to the
hub, so a busy task store cannot slow the turn; a hub-side reader can use the file's mtime to stamp
`last_update_heartbeat`. Settings: `task_heartbeat=false` (or `NIB_TASK_HEARTBEAT=0`) disables it.
The old `task_heartbeat_bin` setting is ignored.

## `nib trust`: settings a project brings with it

A cloned or unpacked project can carry a `.nib/config.json`, an `.mcp.json` or whole agents. Such files can start programs and decide where your text and keys go, so they count only after you have said yes once:

- At a terminal nib shows the lines and asks. Without one it stops and names the command: `nib trust FOLDER` shows the lines and asks, `nib trust FOLDER --yes` says yes in a script. An editor (`nib --acp`) shows the same text as an error.
- Asked about: settings in the project's `config.json` that differ from your own and from nib's defaults, except the harmless ones named below; a `model` that leads to another server than without the project's file (with the keys in your shell); MCP servers; programs other than nib itself that the project names to start its agents; agents nib did not make in this home; links that lead out of the project.
- Harmless: `reasoning_effort`, `tail_effort`, `tail_effort_turn`, `context_window`, `context_warn_pct`, `max_output_tokens`, `output_max_chars`, `stream`, `prompt_cache`, `send_reasoning`, `no_tools`, and a `model` on the same server.
- Not asked about: `max_turns`, `max_cost_usd` and `max_minutes` that are no looser than yours. A project may make nib more careful.
- Every setting is asked about once. Later only what is new or changed is asked, also in a git worktree of the same repository.
- Never asked about: your home folder and `~/.config/nib/config.json`, and agents nib made in this home, also when the project was moved or copied.
- `AGENTS.md`, `CLAUDE.md`, skills, and chats of agents an older nib made are texts. nib uses them and says so once.
- While a question is open, nib exits with 1. A message to an agent that 0.3.26 or later made here is kept, one to an older agent is not. A wake waits. What is kept is delivered after the yes. A waiting wake says so in the agent's `events.jsonl` (`wake_waits_for_yes`) and `out/nib.log`.
- A waiting task (`nib wake`) of an agent this nib did not make, because the agent came with the project or an older nib made it there: nib does not start it by itself, names it once and goes on with everything else. `nib trust FOLDER` shows its text; after the yes it starts. A wake you set yourself with `nib wake` needs no yes. Agents in the home's own `.nib` are never held up.
- `NIB_TRUST_PROJECT=1` switches the question off for everything started from that shell. It is meant for containers and services, where nobody can answer or the home cannot be written.
- The question protects you from files, not from an agent: an agent can run `nib trust --yes` in its shell, as it can run any other program.

The answers are in `~/.config/nib/trusted.json`; with `~/.config/nib/secret` nib recognises the agents it made. Keep that file to yourself. If it is lost, nib asks once more.
