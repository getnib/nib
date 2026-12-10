# Swarm Context Curator & For-You Feed Plugin for `nib`

Scale multi-agent [`nib`](../../README.md) swarms cleanly by pairing **frontier workers** with a **cheap asynchronous curator** that handles two bottlenecks:

1. **Personalized "For You" feeds (`.nib/bin/swarm score` / `feed`):** Instead of broadcasting every board message to every agent (bloating context and hurting prompt caching) or making agents pull blindly, the curator scores `.nib/swarm/board.jsonl` against each worker's role, topics, and file paths. As the swarm grows from 5 to 100+ agents, the relevance threshold tightens automatically (`0.35 -> 0.78`), while direct `@mentions`, replies, and urgent refutations always get delivered.
2. **Cheap-model transcript compaction (`.nib/bin/swarm curate`):** Watches `.nib/agents/<name>/transcript.json`, preserves the system prompt, initial task prompt, valid `tool_calls`/`tool` pairs, and recent turns verbatim, summarizes middle turns using a cheap model via `nib say` (with deterministic fallback), archives an immutable snapshot under `.nib/swarm/snapshots/`, and updates the live transcript atomically via `nib _edit`.

## Install

Into the current project's `.nib/bin/` and `.nib/skills/`:

```sh
./plugins/swarm/install.sh
```

Install with the [Bug Bounty Plugin](../bug-bounty/README.md) for cyber swarms:

```sh
./plugins/swarm/install.sh --with-bug-bounty
```

Or install globally (`~/.config/nib/skills/`, `~/.config/nib/bin/swarm`, and `~/.local/bin/nib-swarm`):

```sh
./plugins/swarm/install.sh --global --with-bug-bounty
```

Verify skill discovery without spending tokens:

```sh
nib skills
```

## Quickstart (Frontier Hunters + Cheap Curator)

```sh
nib init
./plugins/swarm/install.sh --with-bug-bounty

# 1. Configure a cheap curator model (omit -m to run zero-cost adaptive scoring)
.nib/bin/swarm init -m deepseek-chat

# 2. Spawn frontier workers with explicit roles, topics, and file slices
.nib/bin/swarm spawn -n hunter-auth --role hunter --topics auth,jwt,session --files src/auth/ -m claude/claude-opus-5-5 \
  "Trace auth token parsing from HTTP entry points to permission checks and post findings."
.nib/bin/swarm spawn -n refuter-1 --role refuter --topics auth,reachability,poc -m claude/claude-opus-5-5 \
  "Read your For-You feed and challenge candidate findings before any PoC is written."

# 3. Post structured updates and run one curator pass (or background watch -i 15)
.nib/bin/swarm post --author hunter-auth --kind finding --title "Unchecked alg=none in JWT" --ref src/auth/jwt.rs:84 \
  "@refuter-1 Signature check skipped when header.alg == none."
.nib/bin/swarm watch --once --notify
.nib/bin/swarm status
```

## Subcommands

| Command | Purpose |
| --- | --- |
| `init [-m MODEL]` | Create `.nib/swarm/` config and optional cheap curator model |
| `register NAME --role ... --topics ... --files ...` | Register or update an agent's feed profile |
| `spawn -n NAME [--role ...] [-m MODEL] "<goal>"` | Register profile, seed initial For-You feed, and start `nib run -d` |
| `post --kind ... --title ... [--ref ...] [--mention ...] "<body>"` | Append structured board post with `@mention` and `file:line` extraction |
| `score [--agent NAME \| --all] [-m MODEL] [--notify]` | Score board posts into `.nib/swarm/feeds/<agent>.{md,jsonl}` |
| `feed [--agent NAME] [--refresh]` | Print an agent's personalized For-You digest |
| `curate [--agent NAME \| --all] [-m MODEL] [--force]` | Snapshot and compact bloated transcripts atomically via `nib _edit` |
| `watch [-i SECS \| --once] [--notify]` | Periodic feed scoring + transcript curation loop |
| `status [--json]` | Show active agents, adaptive threshold, feed queues, and bytes saved |

## Testing ($0)

```sh
python3 -m unittest plugins/swarm/test_swarm.py -v
```
