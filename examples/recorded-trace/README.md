# Reproducible Self-Compacting Trace (Zero API Key)

This example runs the real `nib` binary against a local deterministic HTTP mock server (`127.0.0.1`) so anyone can reproduce `nib`'s synchronous `transcript.json` editing, `bash` execution, truncation, and meter output locally with zero API cost.

> **Note:** `trace/` is a **deterministic test-harness trace** captured by running `reproduce.py` against `nib 0.2.1`, not a live LLM session.

## Reproduce locally

```sh
python3 examples/recorded-trace/reproduce.py
```

Or save fresh sanitized outputs:

```sh
NIB_BIN=./target/release/nib python3 examples/recorded-trace/reproduce.py --out examples/recorded-trace/trace
```

## What happens turn by turn

1. **Turn 1:** runs `python3 -m unittest -v` (2 SemVer tests fail).
2. **Turn 2:** runs `cat build.log` (~24 KB output enters `transcript.json`).
3. **Turn 3:** edits `.nib/agents/main/transcript.json` directly via `bash` to drop the bulky `build.log` turn -> `nib` detects the edit immediately and emits `transcript_edited`, shrinking the Turn 4 HTTP request payload.
4. **Turn 4:** patches `semver.py` and runs `python3 -m unittest -v` (`Ran 5 tests ... OK`).
5. **Turn 5:** finishes cleanly (`status: "done"`).

Inspect the interactive trace viewer at [`docs/trace.html`](../../docs/trace.html) ([live](https://getnib.github.io/nib/trace.html)).
