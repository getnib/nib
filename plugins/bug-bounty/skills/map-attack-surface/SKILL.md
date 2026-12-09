---
name: map-attack-surface
description: Enumerate entry points, trust boundaries, auth checks, state writes, and dangerous sinks into a compact surface map before deep code review.
---
# Map the attack surface

1. Inventory external entry points (`HTTP`/`RPC` handlers, CLI args, parsers, file/archive readers, deserializers, webhooks, cron jobs) using fast shell search (`rg`, `grep`, `fd`).
2. Mark each trust boundary where untrusted input crosses into privileged state, filesystem paths, shell execution, crypto checks, or token accounting.
3. Note existing middleware/guards and config toggles protecting each boundary, plus obvious high-risk sinks (`Command::new`, `eval`, SQL formatting, unsafe blocks, symlink traversal, unauthenticated mutators).
4. Write a concise ranked surface table to `.nib/surface.md` so workers target non-overlapping high-value components rather than skimming randomly.
