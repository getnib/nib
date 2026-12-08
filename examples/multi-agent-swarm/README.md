# Multi-Agent Swarm

`nib` has no built-in orchestrator or subagent tool. Instead, any running agent can call the `nib` CLI via `bash` to spawn detached workers, send messages, inspect transcripts, and stop finished peers.

## Commands

```sh
nib run -d -n worker-a "find and fix failing tests in crates/parser"
nib run -d -n worker-b "add benchmarks for crates/lexer"
nib ls
nib msg worker-a "focus on utf-8 edge cases first"
nib tail worker-a 20
nib stop worker-b
```

## How messaging stays safe under concurrency

- `nib msg <name> <text>` writes a temporary file into `.nib/agents/<name>/inbox/` and moves it into place with an atomic `rename(2)` ending in `.msg`.
- Only `<name>`'s own loop reads `inbox/`, moves delivered `.msg` files to `inbox/delivered/`, and appends them to its `transcript.json`.
- Any agent can read `.nib/agents/<peer>/transcript.json` or `.nib/agents/<peer>/events.jsonl` directly to inspect a peer's progress.

## Example coordinator prompt

```sh
nib "split the test suite fixes across two detached workers (nib run -d -n ...), monitor them with nib ls and nib tail, collect their findings, and run the full test suite before replying"
```
