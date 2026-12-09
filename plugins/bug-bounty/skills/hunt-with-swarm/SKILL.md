---
name: hunt-with-swarm
description: Coordinate parallel nib workers (`nib run -d`) across disjoint components and questions, tracking checked paths, refutations, and surviving leads.
---
# Hunt with a swarm

The coordinator owns scope, worker decomposition, shared tracking, and final claim acceptance; workers investigate cleanly in isolation.

1. Split `.nib/surface.md` into distinct, non-overlapping questions (one boundary or component per worker). Give each worker a private output path under `.nib/findings/<worker>.md` and clear stop criteria.
2. Launch independent workers via bash with `nib run -d -n <worker> "<question>"` and monitor via `nib ls` / `nib tail <worker>` or message updates via `nib msg <worker> "<note>"`.
3. Send every promising candidate from one worker to an independent `adversarial-challenge` worker before allowing a full PoC build.
4. Keep `.nib/map.md` updated with checked paths, negative/refuted leads (so workers do not re-investigate dead ends), open leads, and next questions. Redirect stalled workers early.
5. Never test weaponized payloads against live public infrastructure; run validation only locally or inside authorized sandboxes.
