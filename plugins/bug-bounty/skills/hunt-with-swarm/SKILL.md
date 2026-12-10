---
name: hunt-with-swarm
description: Coordinate parallel nib workers (`nib run -d` or `.nib/bin/swarm`) across disjoint slices with personalized feeds, refutations, and context compaction.
---
# Hunt with a swarm

The coordinator owns scope, worker decomposition, shared tracking, and final claim acceptance; workers investigate cleanly in isolation.

1. Split `.nib/surface.md` into distinct, non-overlapping questions (one boundary or component per worker). Give each worker a private output path under `.nib/findings/<worker>.md` and clear stop criteria.
2. When `.nib/bin/swarm` is installed (`plugins/swarm/install.sh --with-bug-bounty`), initialize an async cheap curator once (`.nib/bin/swarm init -m <cheap-model>`) and spawn frontier workers with explicit roles, topics, and paths:
   `.nib/bin/swarm spawn -n <worker> --role <hunter|refuter|patcher|verifier> --topics <t1,t2> --files <path1,path2> -m <frontier-model> "<question>"`
   Without the swarm plugin, launch directly via `nib run -d -n <worker> "<question>"`.
3. Have workers post concise findings, refutations, and shared dependency questions (`file:line` refs + `@target`) via `.nib/bin/swarm post` and read `.nib/swarm/feeds/<worker>.md` instead of scanning raw peer logs.
4. Run `.nib/bin/swarm watch --once --notify` on coordinator checks (or `-i 15 --notify` in the background) so the cheap curator routes high-signal leads to `adversarial-challenge` refuters, filters irrelevant chatter as the swarm grows, and compacts bloated worker transcripts under `.nib/swarm/snapshots/` while keeping valid tool pairs intact.
5. Send every surviving candidate from one worker to an independent `adversarial-challenge` worker before allowing a full PoC build, and keep `.nib/map.md` updated with checked paths and refuted leads.
6. Never test weaponized payloads against live public infrastructure; run validation only locally or inside authorized sandboxes.
