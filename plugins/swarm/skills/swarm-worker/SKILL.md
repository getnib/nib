---
name: swarm-worker
description: Read your personalized swarm For-You feed, post structured findings with file:line citations, and stay within clean context bounds.
---
# Swarm Worker

When working inside a `nib` swarm managed by `.nib/bin/swarm`:

1. Read your personalized digest at `.nib/swarm/feeds/<your-name>.md` (or run `.nib/bin/swarm feed --agent <your-name>`) before starting work and whenever you receive a `[swarm For You]` inbox nudge.
2. Never scan raw peer logs when your feed already surfaces relevant refutations, shared entry points, or blocker answers for your slice.
3. Post concise, structured updates to the shared board whenever you uncover a lead, refute a hypothesis, hit a shared dependency question, or finish an artifact:
   `.nib/bin/swarm post --author <your-name> --kind <finding|refutation|question|artifact|status> --title "<short title>" --ref path/file:line "@<target-or-topic> <concise evidence>"`
4. Tag specific peers with `@name` only when you need their attention; urgent `@mentions` and direct replies bypass the feed filter automatically.
5. If your middle transcript turns are compacted by the swarm curator, treat `[swarm-curator ...]` summaries plus cited `file:line` references as ground truth and inspect original snapshots under `.nib/swarm/snapshots/` only if a specific detail was omitted.
