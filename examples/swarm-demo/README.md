# Reproducible Multi-Agent Swarm & Editable `.nib/bin/run` Demo (Zero API Key)

This example runs the real `nib` binary against a local deterministic HTTP mock server (`127.0.0.1`) so anyone can verify `nib`'s multi-agent primitives end-to-end with zero API key:

1. **Self-modifying `.nib/bin/run`:** Coordinator `main` rewrites `.nib/bin/run` via `bash` to log every spawn to `.nib/spawn.log` before exec'ing `"$NIB_BIN" _run "$@"`.
2. **Detached peer spawning:** `main` launches `alpha` and `beta` via `nib run -d -n ...`, routing both through the rewritten shell hook with zero Rust recompilation.
3. **Lock-free atomic `nib msg`:** `main` sends `"append CHECK=ok"` to `alpha`, whose next turn drains `.nib/agents/alpha/inbox/` into `transcript.json` (moving the `.msg` file to `delivered/`) and writes `CHECK=ok` to `alpha.txt`.

> **Note:** Like `examples/recorded-trace/`, this is a **deterministic test-harness demo** using a local mock server (`$0`, zero live LLM calls).

## Run locally

```sh
python3 examples/swarm-demo/reproduce.py
```

Or point directly at a freshly built release binary:

```sh
NIB_BIN=./target/release/nib python3 examples/swarm-demo/reproduce.py
```
