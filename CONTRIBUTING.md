# Contributing to nib

`nib` is a small Rust binary with twelve primitives and nothing on top. Before adding a feature, ask whether it needs code at all. Most ideas belong in a skill, an `AGENTS.md` file or a shell command that the agent runs with `bash`.

## Philosophy

1. **Primitives earn their place.** Add code only where bash cannot do it cheaply: run a model loop, reach an agent that has exited, and know who is running. Inboxes, roles, swarms, compaction and history are files and conventions.
2. **State is a plain file.** Anything `nib` writes must be readable and editable with `cat`, `jq` and a text editor. `nib` owns `.nib/agents/` and `.nib/agents.jsonl`; the rest of `.nib/` belongs to the project.
3. **The model manages itself.** No hooks, no goal loops and no built-in compaction. The agent reads and edits its own transcript.
4. **Minimal dependencies.** Keep `Cargo.toml` lean (`serde_json`, `ureq`, `libc`). Do not pull in async runtimes, TUI frameworks or provider SDKs.

## Local Development

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
./bench/footprint.sh
```

## Pull Requests

- Keep changes focused and include unit or mock-HTTP integration tests in `src/main.rs`.
- Confirm `cargo test --locked` and `cargo clippy --all-targets --locked -- -D warnings` pass cleanly.
- When a primitive or a file in `.nib/` changes, update `README.md`, `docs/index.html` and the `.nib/AGENTS.md` text (`NIB_AGENTS_MD` in `src/main.rs`). The docs must describe what the code does.
