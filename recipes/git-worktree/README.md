# Parallel Git-Worktree Swarm (`.nib/bin/run`)

Run N workers in parallel without file conflicts. Each named worker (`nib run -d -n <name> "..."`) gets its own git worktree at `.nib/worktrees/<name>` on branch `nib/<name>`, while all agents keep sharing `.nib/agents/` for `nib ls`, `nib msg`, and `nib tail`.

## Setup

```sh
nib init
cp recipes/git-worktree/run .nib/bin/run
chmod +x .nib/bin/run
```

## Usage

```sh
nib run -d -n parser "fix utf-8 edge cases in src/parser.rs"
nib run -d -n tests  "add property tests in tests/"
nib ls
```

Because `main` stays on the repository root and named workers run inside `.nib/worktrees/<name>`, you can inspect diffs cleanly (`git diff main..nib/parser`) and merge the winning branches when ready.
