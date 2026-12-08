# Swarm Status Board (`.nib/bin/ls`)

Extends `nib ls` with per-status agent counts, cumulative USD spend across the swarm, and the latest recorded event from each agent's `events.jsonl`.

## Setup

```sh
nib init
cp recipes/swarm-board/ls .nib/bin/ls
chmod +x .nib/bin/ls
nib ls
```
