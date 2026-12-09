---
name: differential-fuzz-and-invariants
description: Build stateful invariant and differential tests across multi-step sequences to catch rounding, ordering, and state-desync bugs.
---
# Differential fuzz and invariants

Single-call bugs are rare in mature code; multi-step sequence bugs hide between valid transitions.

1. Express core correctness properties as assertions that must hold after every operation (conservation, idempotence, monotonicity, access bounds).
2. Build a bounded stateful generator (or fuzz/property harness) that interleaves valid calls, retries, partial failures, zero/boundary inputs, and duplicate deliveries.
3. When a simpler reference implementation or inverse operation exists, assert differential equivalence on randomized inputs.
4. Shrink any failing sequence to the smallest deterministic reproduction and save it as a standalone test case.
5. Confirm deterministic replay across repeated runs before claiming a finding.
