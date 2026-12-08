# nib

A minimal agent loop. One tool, an editable transcript, a cost meter.

nib sends the conversation to a model, runs the bash commands it asks for, and
appends the results. That is the whole harness. There are no skills, no planner
and no built-in subagent tool. The model decides how to reach the goal,
including whether to start more agents.

## What it gives the model

- **One tool:** `bash(command, timeout_s?, background?)`. Every call has a
  timeout. `background=true` returns at once with a pid and a log file.
- **Its own context as a file.** The transcript is plain JSON on disk. The model
  can shorten or reorganize it; nib sends the edited version next turn.
- **A meter.** After each turn nib appends one line: turn, context size,
  tokens, cost, elapsed time.
- **Other agents.** `nib run -d -n helper "<goal>"` starts another agent.
  `nib msg helper "<text>"` sends it a message. Agents can read each other's
  transcripts at any time.

## Use

```sh
export NIB_MODEL=<model> NIB_API_BASE=<OpenAI-compatible base URL> NIB_API_KEY=<key>
nib "find why the tests fail and fix them"
```

```
nib <goal>                       run an agent named 'main' in the foreground
nib run [-n NAME] [-d] <goal|@file> [key=value ...]
nib ls                           agents: status, turn, cost, minutes
nib msg <NAME|all> <text>        deliver a message to an agent
nib tail <NAME> [N]              last N events of an agent
nib stop <NAME>                  stop an agent
nib init                         create .nib/ with default settings
```

If an `AGENTS.md` file sits next to `.nib/`, nib puts it in front of the goal.
If `.nib/prompt.md` exists it replaces the built-in system prompt.

## The .nib folder

```
.nib/
  config.json                  settings
  agents/<name>/
    transcript.json            the model's context; it may edit this
    events.jsonl               every model call, tool call and message
    meta.json                  status, turn, tokens, cost
    inbox/                     messages waiting; delivered/ once read
    out/                       output of long or background commands
```

Messages are safe under concurrency: a sender writes a file into the target's
inbox with an atomic rename, and only the agent that owns a transcript ever
appends to it.

## Settings

`.nib/config.json`, then `~/.config/nib/config.json`, then `key=value` on the
command line.

| key | default | meaning |
| --- | --- | --- |
| `model` | `$NIB_MODEL` | model name |
| `api_base` | `$NIB_API_BASE` | OpenAI-compatible chat completions endpoint |
| `api_key_env` | `NIB_API_KEY` | environment variable holding the key |
| `context_window` | 128000 | shown in the meter |
| `max_turns` | 200 | stop after this many turns |
| `max_cost_usd`, `max_minutes` | 0 (off) | budget limits |
| `timeout_s`, `max_timeout_s` | 120, 3600 | default and maximum command timeout |
| `output_max_chars` | 20000 | longer output is cut in the middle and saved to `out/` |
| `shell` | `["bash","-c"]` | argv prefix that receives each command, for example a `docker exec` wrapper |
| `price_in_per_m`, `price_out_per_m` | 0 | dollars per million tokens, for the meter |

## Credit

The design follows FreeHand (Microsoft, arXiv 2612.02442): one shell tool,
model-managed context and a status meter. nib is a separate implementation in
Rust that adds background commands, multiple agents and messaging.

## License

MIT
