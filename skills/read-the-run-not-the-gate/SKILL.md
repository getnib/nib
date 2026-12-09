---
name: read-the-run-not-the-gate
description: After any check, recording, build or gate passes, read the actual output for errors before saying it worked.
---
# Read the run, not the gate

A wrapper exiting 0 only says the wrapper finished.

1. Open the raw output (log, recording, test report) and search it for `Error`, `FAIL`, `panic`, `0 passed`, and "skipped".
2. Count the expected success lines; the count must match the number of things you ran.
3. If an external service is involved (RPC, registry, API), confirm the data came from it and not from a fallback or cache. Old pinned blocks are often pruned on public RPCs: use a recent block or an archive endpoint.
4. Take the time from `date -u`, not from memory, when you write a timestamp.
5. If something failed, fix and rerun; never report the first run's pass.
