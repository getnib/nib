# Contributing to nib

`nib` is a small Rust binary with twelve primitives and nothing on top. Before adding a feature, ask whether it needs code at all. Most ideas belong in a skill, an `AGENTS.md` file or a shell command that the agent runs with `bash`.

## Philosophy

1. **Primitives earn their place.** Add code only where bash cannot do it cheaply: run a model loop, reach an agent that has exited, and know who is running. Inboxes, roles, swarms, compaction and history are files and conventions.
2. **State is a plain file.** Anything `nib` writes must be readable and editable with `cat`, `jq` and a text editor. `nib` owns `.nib/agents/` and `.nib/agents.jsonl`; the rest of `.nib/` belongs to the project.
3. **The model manages itself.** No hooks, no goal loops and no built-in compaction. The agent reads and edits its own transcript.
4. **Minimal dependencies.** Keep `Cargo.toml` lean: `serde_json`, `ureq`, `base64`, `rustls`, `rustls-pki-types`, `url`, `webpki-roots`, plus the safe platform crates `ctrlc`, `command-group`, `fs4`, `rustix` (Unix) and `process_alive` (Windows). `src/` is safe Rust only (`#![forbid(unsafe_code)]`). Do not pull in async runtimes, TUI frameworks or provider SDKs.

## Local Development

```sh
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo build --release --locked
./bench/footprint.sh
```

## Repository map

| Path | What it is |
| --- | --- |
| `AGENTS.md` | Short guide for agents (and people) working on this repo: the docs to read before changing a primitive. |
| `src/main.rs` | The harness: CLI, agent loop, providers, tools, ACP server, and the unit tests (`#[cfg(test)] mod tests` at the bottom). |
| `src/mcp.rs`, `src/tls.rs` | MCP client (stdio / http) and TLS roots. |
| `docs/` | User docs; start at [docs/README.md](docs/README.md). `docs/index.html` plus its assets is the GitHub Pages landing page. |
| `examples/` | Small stdlib reference pieces: `kg/kg.py` (append-only knowledge graph writer) and `lane-keys/` (age reader). |
| `bench/` | Footprint and comparison helpers (`footprint.sh`, `compaction.py`, `compare.sh`). |
| `tests/` | Integration tests (ACP goal and parent). |
| `ops/` | Research helpers that are not part of the binary, e.g. `ops/replay/replay_activations.py` ([docs/ACTIVATION_REPLAY.md](docs/ACTIVATION_REPLAY.md)). `ops/check_words.py` keeps private words out of files, pictures and commits; a new picture needs a line in `ops/pictures.txt`. |
| `install.sh`, `install.ps1` | Installers that verify `SHA256SUMS.txt` from the latest release. |
| `.github/workflows/` | `ci.yml` (tests on Linux, macOS and Windows), `pages.yml` (deploys `docs/` to GitHub Pages on pushes to `main` that touch `docs/**`), `release.yml` (tag-triggered builds, archives and checksums). |

## Docs and the site

- User docs are markdown under `docs/`. Add new pages to the index in [docs/README.md](docs/README.md).
- The landing page is the static `docs/index.html`; the Pages workflow publishes `docs/` to https://getnib.github.io/nib/. Open the file locally to check a change and keep the relative asset paths (`og-card.png`, `demo.gif`, `charts/`, `nib-mark.svg`) valid.
- The README is the front door. Tie every claim or number to a receipt in [docs/PROOF.md](docs/PROOF.md), [docs/usage-meter.md](docs/usage-meter.md) or [BENCHMARKS.md](BENCHMARKS.md), and keep the README, `docs/index.html` and the built-in intro (`NIB_AGENTS_MD`) describing the same behaviour.

## Pull Requests

- Keep changes focused and include unit or mock-HTTP integration tests in `src/main.rs`.
- Confirm `cargo test --locked` and `cargo clippy --all-targets --locked -- -D warnings` pass cleanly.
- When a primitive or a file in `.nib/` changes, update `README.md`, `docs/index.html` and the `.nib/AGENTS.md` text (`NIB_AGENTS_MD` in `src/main.rs`). The docs must describe what the code does.
