# Contributing to nib

`nib` aims to stay small, fast, and readable in one sitting. Before adding features, ask whether a change belongs in the compiled kernel (`src/main.rs`) or in the editable `.nib/bin/` shell scaffold.

## Philosophy

1. **Kernel stays tiny.** Only loop mechanics, atomic state/inbox I/O, provider wire framing, and safety limits belong in `src/main.rs`.
2. **Orchestration lives in `.nib/bin/`.** Custom spawning, routing, logging, or sandboxing should be editable shell scripts or external tools, not hardcoded Rust flags.
3. **Minimal dependencies.** Keep `Cargo.toml` lean (`serde_json`, `ureq`, `libc`). Do not pull in async runtimes, TUI frameworks, or provider SDKs.

## Local Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
./bench/footprint.sh
```

## Pull Requests

- Keep changes focused and include unit or mock-HTTP integration tests in `src/main.rs`.
- Confirm `cargo test` and `cargo clippy --all-targets -- -D warnings` pass cleanly.
- Preserve backwards compatibility for `.nib/` on-disk layout (`transcript.json`, `events.jsonl`, `meta.json`, `inbox/`, `out/`) and existing CLI flags.
