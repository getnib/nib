# `.nib/bin/` Recipes

`nib` keeps its Rust kernel tiny (`nib _run`, `_edit`, `_ls`, `_msg`, `_tail`, `_stop`) and exposes the multi-agent orchestration layer as plain executable shell scripts in `.nib/bin/`.

Drop any recipe below into `.nib/bin/` and make it executable (`chmod +x`) — **no Rust recompilation needed**:

| Recipe | File | What it does |
| --- | --- | --- |
| [`git-worktree/`](git-worktree/README.md) | `.nib/bin/run` | Gives every named worker (`-n <name>`) its own git worktree and branch while sharing `.nib/agents/` messaging |
| [`docker-per-agent/`](docker-per-agent/README.md) | `.nib/bin/run` | Spins up an isolated `--network none` Docker container per worker |
| [`swarm-board/`](swarm-board/README.md) | `.nib/bin/ls` | Extends `nib ls` with active/done counts, total USD spend, and each worker's latest event |
| [`watch/`](watch/README.md) | `.nib/bin/ls` or CLI | Live swarm monitor tracking PIDs, turns, context %, USD spend, and latest event |
| [`autoresearch-loop/`](autoresearch-loop/README.md) | `.nib/bin/run` | Repeats hypothesis -> edit -> benchmark -> keep/revert cycles automatically in 25 lines of shell |
| [`say/`](say/README.md) | `.nib/bin/say` | Single-reply non-agentic (`--no-tools`) plain-text writer for clean updates with selected context files |
| [`cli-adapter/`](cli-adapter/README.md) | `model_cmd` | Pipe model requests over stdin/stdout to any custom endpoint or local CLI without touching Rust |

## Quick install of a recipe

```sh
nib init
cp recipes/git-worktree/run .nib/bin/run
cp recipes/swarm-board/ls .nib/bin/ls
chmod +x .nib/bin/run .nib/bin/ls
```

`nib init` never overwrites an existing file in `.nib/bin/`.
