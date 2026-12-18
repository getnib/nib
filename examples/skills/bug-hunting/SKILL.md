---
name: bug-hunting
description: Hunt bugs stage by stage (target, detect, validate, reproduce, patch) and write each stage as an append-only knowledge-graph event with examples/kg/kg.py so every claim has evidence on disk.
---
# Bug hunting with a knowledge graph

A finding counts only when the failing check is on disk. Keep the graph in a local store
(`.nib/kg` by default) and write one file per event with `examples/kg/kg.py` — never edit or
delete an event; correct it by appending a new event with the same `id` and a later timestamp.

Every command below uses the same flags as the quickstart in `docs/knowledge-graph.md`
(`--store`, `--target`, `--commit`, `--agent`, `--model`, `--data`, `--evidence`, `--edge`).
Set `STORE=.nib/kg`, `TARGET=<project>`, `COMMIT=<pinned sha>`, `AGENT=<you>`, `MODEL=<model>`,
and read `docs/knowledge-graph.md` for event shape and field lists.

## 1. Target — `component` + `invariant`

Pin the commit and record what exists and what must stay true. Write a `component` with its
paths, interface and owner, then one `invariant` per property (one sentence, tied to the component).

```sh
python3 examples/kg/kg.py --store .nib/kg append --target demo --type component \
  --id comp:parser --commit abc123 --agent me --model my-model \
  --data '{"paths":["src/parser.py"],"interface":["parse(bytes) -> Node"],"owner":"me"}'
python3 examples/kg/kg.py --store .nib/kg append --target demo --type invariant \
  --id inv:parser.no_oob --commit abc123 --agent me --model my-model \
  --data '{"component":"comp:parser","statement":"parse never reads past the buffer end"}' \
  --edge checks:comp:parser
```

## 2. Detect — `finding` (`stage=detected`)

Report a candidate with location `file:line@sha`, class (CWE/SWC), severity claim and a trace or
counterexample pointer. Link it to the invariant it may violate.

```sh
python3 examples/kg/kg.py --store .nib/kg append --target demo --type finding \
  --id find:parser-oob --commit abc123 --agent me --model my-model \
  --data '{"location":"src/parser.py:42@abc123","vuln_class":"CWE-125","stage":"detected","severity_claim":"high"}' \
  --evidence src/parser.py:42@abc123 --edge violates:inv:parser.no_oob
```

## 3. Validate — `verdict` + `counterexample`

Run a real check (proof, symbolic execution, fuzzer, sanitizer) against the invariant. A `verdict`
needs `invariant_id`, `tool`, `spec_hash`, `result` (`proved`, `violated`, `unknown`, `timeout`,
`fuzz-clean`) and `log_uri`; if `violated`, add a `counterexample` with concrete `inputs`.
Never invent a log URI or spec hash — point at the file you ran.

```sh
python3 examples/kg/kg.py --store .nib/kg append --target demo --type verdict \
  --id ver:parser-oob-1 --commit abc123 --agent me --model my-model \
  --data '{"invariant_id":"inv:parser.no_oob","tool":"pytest","spec_hash":"sha256:<spec>","result":"violated","log_uri":"out/parser-oob.log"}' \
  --edge checks:inv:parser.no_oob
python3 examples/kg/kg.py --store .nib/kg append --target demo --type counterexample \
  --id ce:parser-oob-1 --commit abc123 --agent me --model my-model \
  --data '{"invariant_id":"inv:parser.no_oob","inputs":{"hex":"ff00"}}' \
  --edge violates:inv:parser.no_oob --edge found_by:find:parser-oob
```

## 4. Reproduce — `finding` (`stage=reproduced`)

Re-state the finding with `stage=reproduced` (same `id`, later timestamp), and attach the command
and output hash that failed on the real target. Record the exact command in evidence.

```sh
python3 examples/kg/kg.py --store .nib/kg append --target demo --type finding \
  --id find:parser-oob --commit abc123 --agent me --model my-model \
  --data '{"location":"src/parser.py:42@abc123","vuln_class":"CWE-125","stage":"reproduced","severity_claim":"high"}' \
  --evidence "cmd:python3 -c 'import parser; parser.parse(bytes.fromhex(\"ff00\"))'" \
  --evidence out/repro-abc123.txt --edge violates:inv:parser.no_oob
```

## 5. Patch — `finding` (`stage=patched`) + `verdict`

Fix the code, then append the finding at `stage=patched` with the fix diff/commit as evidence,
and a new `verdict` showing the same check now passes at the new commit (the before log stays).

```sh
python3 examples/kg/kg.py --store .nib/kg append --target demo --type finding \
  --id find:parser-oob --commit def456 --agent me --model my-model \
  --data '{"location":"src/parser.py:42@def456","vuln_class":"CWE-125","stage":"patched","severity_claim":"high"}' \
  --evidence patch:def456 --edge violates:inv:parser.no_oob --edge patched_by:patch:def456
python3 examples/kg/kg.py --store .nib/kg append --target demo --type verdict \
  --id ver:parser-oob-2 --commit def456 --agent me --model my-model \
  --data '{"invariant_id":"inv:parser.no_oob","tool":"pytest","spec_hash":"sha256:<spec>","result":"proved","log_uri":"out/parser-oob-after.log"}' \
  --edge checks:inv:parser.no_oob
```

Negative results are useful too: keep `proved`, `timeout` and `fuzz-clean` verdicts so the next
pass skips already-settled invariants. Fold the graph with `list` or `snapshot` to see what is
open, and use `examples/kg/watch.py` to queue re-verification when a changed path maps to a
component.
