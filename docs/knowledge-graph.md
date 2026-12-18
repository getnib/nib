# The knowledge graph: what an agent learned, in files nothing overwrites

An agent session ends; its reasoning is gone unless someone wrote it down. A knowledge graph (KG)
is the smallest record that survives: one JSON event per line, one new file per write, never edited
and never deleted. A later event with the same `id` supersedes an earlier one when the graph is
read, so corrections are history too.

This is how hunts and harness iterations are tracked in practice (see [PROOF.md](PROOF.md) for the
method and the measured results). The reference implementation is two files and needs only Python:
[`examples/kg/kg.py`](../examples/kg/kg.py) and [`examples/kg/kg_schema.json`](../examples/kg/kg_schema.json).

## Event shape

```json
{"id": "find:parser-oob", "type": "finding", "target": "acme", "commit": "abc1234",
 "agent": "hunter", "model": "deepseek-v4.1-flash", "ts": "2026-01-01T12:00:00Z",
 "cost_usd": 0.004,
 "evidence": ["src/parser.py:12@abc1234", "poc/parser-oob/output.txt"],
 "edges": [{"rel": "violates", "to": "inv:parser.no_out_of_bounds"}],
 "data": {"location": "src/parser.py:12@abc1234", "vuln_class": "CWE-125",
          "stage": "reproduced", "severity_claim": "high"}}
```

- **Types**: `component`, `invariant`, `spec`, `verdict`, `counterexample`, `assumption`, `leak`,
  `finding`, `run`, `advisor`.
- **Edges**: `depends_on`, `calls`, `assumes`, `discharged_by`, `violates`, `found_by`,
  `patched_by`, `checks`, `leaks_in`.
- **Required on every node**: `id`, `type`, `target`, `commit`, `agent`, `model`, `ts`. Evidence is
  paths or URIs, so a claim can be checked later without trusting the author.
- **Superseding**: write a new event with the same `id` and a later `ts` — and re-state its `edges`,
  because the newer event replaces the older one entirely when folded.

## Five stages, five kinds of evidence

| Stage | Event | What makes it real |
| --- | --- | --- |
| target | `component` + `invariant` | pinned commit, paths, public interface, the invariant as one sentence |
| detect | `finding` (`stage=detected`) | `file:line@sha`, class (CWE/SWC), severity claim, counterexample or trace |
| validate | `verdict` + `counterexample` | tool, spec hash, result, concrete inputs; a `proved` carries a vacuity check |
| reproduce | `finding` (`stage=reproduced`) | a command that ran and its output, hash recorded |
| patch | `finding` (`stage=patched`) + `verdict` | the same check fails before and passes after |

"Nothing counts because a model said so; it counts when the failing check is on disk." Negative
results (`proved`, `timeout`, `fuzz-clean`) are kept too: a `proved` invariant at the same commit
removes that property from the next search, and a `timeout` says do not retry the same spec.

## Reading it: fold, then act

- `list` / `snapshot` fold events to the latest event per `id` and show counts by type and edge.
- A commit watcher maps changed files back to the `component` nodes that list them, adds
  dependents, and queues only the invariants that need re-checking at the new commit.
- Because every write is a new object, two agents can write at once with no lock and no merge.

## Try it

```sh
python3 examples/kg/kg.py --store .nib/kg append --target demo --type component \
  --id comp:parser --commit abc123 --agent me --model my-model \
  --data '{"paths":["src/parser.py"],"interface":["parse(bytes)"],"owner":"me"}' \
  --edge depends_on:comp:lexer
python3 examples/kg/kg.py --store .nib/kg list --target demo
python3 examples/kg/kg.py --store .nib/kg snapshot --target demo

# Watch a local clone: first pass records the baseline, then one run event per new commit
cat > watch.json <<'JSON'
{"repo": ".", "branch": "main", "target": "demo", "scope": ["src/**"], "agent": "watcher", "model": "git"}
JSON
python3 examples/kg/watch.py --config watch.json --store .nib/kg
python3 -m unittest discover -s examples/kg -p 'test_watch.py'
```

An example skill that drives all five stages with these commands lives at
[`examples/skills/bug-hunting/SKILL.md`](../examples/skills/bug-hunting/SKILL.md); copy its
folder into `.agents/skills/` or `.nib/skills/` to load it.

The store is a directory: commit it, sync it to a bucket, or leave it in `.nib/`. `kg.py` has no
update or delete path — files are created with `O_EXCL` and a repeat write fails.

## Why this is in `nib`

`nib` keeps every piece of state as a plain file that another agent or a script can read and edit
([docs/CONCEPTS.md](CONCEPTS.md)). A graph of what was checked and how is the same idea applied to
knowledge: no database, no service, just append-only JSON lines in a folder.
