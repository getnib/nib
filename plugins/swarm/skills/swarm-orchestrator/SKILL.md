---
name: swarm-orchestrator
description: Coordinate large nib swarms with a cheap async context curator, personalized For-You feeds, and automatic mid-transcript compaction.
---
# Swarm Orchestrator

Use `.nib/bin/swarm` so cheap models absorb board noise and context bloat while frontier workers stay focused on hard reasoning and verification.

1. Initialize once per workspace with a fast, low-cost curator model (or omit `-m` for zero-cost adaptive scoring):
   `.nib/bin/swarm init -m <cheap-model>`
2. Spawn specialized frontier workers with explicit `--role`, `--topics`, and `--files` so the feed classifier knows what each worker owns:
   `.nib/bin/swarm spawn -n <worker> --role <hunter|refuter|patcher|verifier|worker> --topics <t1,t2> --files <path1,path2> -m <frontier-model> "<task>"`
3. Post concise coordinator updates, handoffs, or blockers to the shared board rather than broadcasting full logs to every peer:
   `.nib/bin/swarm post --author main --kind handoff --title "<summary>" --ref path/file:line "<details>"`
4. Run `.nib/bin/swarm watch --once --notify` between coordinator checks (or `.nib/bin/swarm watch -i 15 --notify` in the background) so the cheap curator:
   - scores new board posts into personalized `.nib/swarm/feeds/<agent>.md` digests with an adaptive threshold that filters more noise as the swarm grows,
   - nudges workers via `nib msg` only on urgent `@mentions`, direct replies, or high-scoring items,
   - compacts worker transcripts exceeding `compact_trigger_ratio` while saving pre-compaction snapshots under `.nib/swarm/snapshots/` and preserving valid tool pairs.
5. Check `.nib/bin/swarm status` to audit feed drop rates, urgent queues, and bytes saved across all agents.
