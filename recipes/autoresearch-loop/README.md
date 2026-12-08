# Autonomous Loop Wrapper (`.nib/bin/run`)

Re-runs a fresh `nib` cycle up to `NIB_ITERS` times (default `5`), letting each run start with a clean context while keeping results on disk or in git commits.

## Setup

```sh
nib init
cp recipes/autoresearch-loop/run .nib/bin/run
chmod +x .nib/bin/run
NIB_ITERS=10 nib "read results.tsv, try one optimization, run bench.sh, keep commit if faster else git reset --hard HEAD~1"
```
