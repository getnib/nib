#!/usr/bin/env python3
"""Append-only knowledge graph for agent work. Stdlib only.

One event is one JSON line in a NEW file:

    <store>/<target>/events/<UTC>-<agent>-<rand>.jsonl

Nothing is overwritten or deleted: a file is created with O_EXCL ("x" mode) and
there is no update or delete code path. A later event with the same `id`
supersedes an earlier one when the graph is folded (latest `ts` wins).
Schema (checked here for required fields and enums; full JSON Schema in
kg_schema.json next to this file):

  {"id": "comp:parser", "type": "component", "target": "acme", "commit": "<sha>",
   "agent": "me", "model": "deepseek-v4.1-flash", "ts": "2026-01-01T00:00:00Z",
   "evidence": ["src/parser.py#L1-L80"], "edges": [{"rel": "depends_on", "to": "comp:lexer"}],
   "data": {"paths": ["src/parser.py"], "interface": ["parse(bytes) -> Node"], "owner": "me"}}

Usage:
  python3 examples/kg/kg.py --store .nib/kg append --target acme --event event.json
  python3 examples/kg/kg.py --store .nib/kg append --target acme --type finding \
      --id find:1 --commit abc123 --agent me --model m --data '{"stage":"detected"}' \
      --evidence src/parser.py:12 --edge violates:inv:parser.no_oob
  python3 examples/kg/kg.py --store .nib/kg list --target acme
  python3 examples/kg/kg.py --store .nib/kg snapshot --target acme
"""
import argparse
import datetime as dt
import json
import os
import sys
import uuid

TYPES = ["component", "invariant", "spec", "verdict", "counterexample", "assumption",
         "leak", "finding", "run", "advisor"]
RELS = ["depends_on", "calls", "assumes", "discharged_by", "violates", "found_by",
        "patched_by", "checks", "leaks_in"]
REQUIRED = ["id", "type", "target", "commit", "agent", "model", "ts"]
# minimum `data` keys per type that the bug-hunting / formal-verification loop relies on
DATA_REQUIRED = {"component": ["paths", "interface", "owner"],
                 "invariant": ["component", "statement"],
                 "verdict": ["invariant_id", "tool", "spec_hash", "result", "log_uri"],
                 "counterexample": ["invariant_id", "inputs"],
                 "assumption": ["on_component", "statement", "status"],
                 "leak": ["component", "hides"],
                 "finding": ["location", "vuln_class", "stage", "severity_claim"],
                 "run": ["trigger", "new"]}
FINDING_STAGES = ["detected", "validated", "reproduced", "patched", "held", "filed", "killed"]
VERDICT_RESULTS = ["proved", "violated", "unknown", "timeout", "fuzz-clean"]


def utc_now():
    return dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def validate(ev):
    if not isinstance(ev, dict):
        raise ValueError("event must be a JSON object")
    errs = [f"{k} is required" for k in REQUIRED if k not in ev]
    if ev.get("type") not in TYPES:
        errs.append(f"type {ev.get('type')!r} not in {TYPES}")
    for e in ev.get("edges") or []:
        if not isinstance(e, dict) or "rel" not in e or "to" not in e:
            errs.append("each edge needs rel and to")
        elif e["rel"] not in RELS:
            errs.append(f"edge rel {e['rel']!r} not in {RELS}")
    d = ev.get("data")
    if d is not None and not isinstance(d, dict):
        errs.append("data must be an object")
    if isinstance(d, dict):
        for k in DATA_REQUIRED.get(ev.get("type"), []):
            if k not in d:
                errs.append(f"data.{k} is required for type {ev.get('type')}")
        if ev.get("type") == "finding" and d.get("stage") not in FINDING_STAGES:
            errs.append(f"data.stage {d.get('stage')!r} not in {FINDING_STAGES}")
        if ev.get("type") == "verdict" and d.get("result") not in VERDICT_RESULTS:
            errs.append(f"data.result {d.get('result')!r} not in {VERDICT_RESULTS}")
    if errs:
        raise ValueError("; ".join(errs))
    return ev


def events_dir(store, target):
    return os.path.join(store, target, "events")


def snapshots_dir(store, target):
    return os.path.join(store, target, "snapshots")


def append_event(store, ev, rand=None):
    ev = dict(ev)
    ev.setdefault("ts", utc_now())
    validate(ev)
    d = events_dir(store, ev["target"])
    os.makedirs(d, exist_ok=True)
    stamp = ev["ts"].replace("-", "").replace(":", "")
    agent = "".join(c if c.isalnum() or c in "-_." else "-" for c in str(ev["agent"]))[:48] or "unknown"
    path = os.path.join(d, f"{stamp}-{agent}-{(rand or uuid.uuid4().hex[:8])}.jsonl")
    with open(path, "x") as f:  # "x": fails if the object exists. Never overwrites.
        f.write(json.dumps(ev, sort_keys=True) + "\n")
    return path


def read_events(store, target):
    d = events_dir(store, target)
    out = []
    if not os.path.isdir(d):
        return out
    for name in sorted(os.listdir(d)):
        if not name.endswith(".jsonl"):
            continue
        with open(os.path.join(d, name)) as f:
            for i, line in enumerate(f):
                line = line.strip()
                if line:
                    out.append((name, i, json.loads(line)))
    return out


def fold(events):
    """Latest ts wins per id; equal ts: later file/line wins."""
    best = {}
    for name, i, ev in events:
        key = ev.get("id")
        if not key:
            continue
        order = (ev.get("ts") or "", name, i)
        if key not in best or order >= best[key][0]:
            best[key] = (order, ev)
    return {k: v[1] for k, v in best.items()}


def edges_of(nodes):
    return [dict(src=nid, rel=e["rel"], to=e["to"])
            for nid, ev in sorted(nodes.items()) for e in (ev.get("edges") or [])]


def summary(nodes, edges):
    by_type, by_rel = {}, {}
    for ev in nodes.values():
        by_type[ev["type"]] = by_type.get(ev["type"], 0) + 1
    for e in edges:
        by_rel[e["rel"]] = by_rel.get(e["rel"], 0) + 1
    return dict(nodes=len(nodes), edges=len(edges), by_type=dict(sorted(by_type.items())),
                by_rel=dict(sorted(by_rel.items())))


def snapshot(store, target, ts=None):
    ts = ts or utc_now()
    nodes = fold(read_events(store, target))
    edges = edges_of(nodes)
    doc = dict(kind="kg-snapshot", target=target, ts=ts, generated_at=ts,
               counts=summary(nodes, edges), nodes=[nodes[k] for k in sorted(nodes)], edges=edges)
    d = snapshots_dir(store, target)
    os.makedirs(d, exist_ok=True)
    path = os.path.join(d, ts.replace("-", "").replace(":", "") + "-snapshot.json")
    with open(path, "x") as f:
        f.write(json.dumps(doc, indent=1, sort_keys=True) + "\n")
    return path, doc


def _ev_from_args(a):
    ev = {k: getattr(a, k) for k in ("id", "type", "target", "commit", "agent", "model") if getattr(a, k)}
    if a.evidence:
        ev["evidence"] = a.evidence
    if a.edge:
        ev["edges"] = [dict(zip(("rel", "to"), item.split(":", 1))) for item in a.edge]
    if a.data:
        ev["data"] = json.loads(a.data)
    return ev


def main(argv=None):
    ap = argparse.ArgumentParser(description="Append-only knowledge graph (local files)")
    ap.add_argument("--store", default=".nib/kg")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("append")
    p.add_argument("--target", required=True)
    p.add_argument("--event", help="event JSON file (otherwise build from flags)")
    p.add_argument("--id"); p.add_argument("--type"); p.add_argument("--commit")
    p.add_argument("--agent", default=os.environ.get("USER") or "agent")
    p.add_argument("--model", default="unknown")
    p.add_argument("--data"); p.add_argument("--evidence", action="append"); p.add_argument("--edge", action="append")
    l = sub.add_parser("list"); l.add_argument("--target", required=True)
    s = sub.add_parser("snapshot"); s.add_argument("--target", required=True); s.add_argument("--json", action="store_true")
    a = ap.parse_args(argv)
    try:
        if a.cmd == "append":
            ev = json.load(open(a.event)) if a.event else _ev_from_args(a)
            ev.setdefault("target", a.target)
            print(append_event(a.store, ev))
        elif a.cmd == "list":
            for k, ev in sorted(fold(read_events(a.store, a.target)).items()):
                print(f"{k}\t{ev['type']}\t{ev['target']}\t{ev['ts']}")
        elif a.cmd == "snapshot":
            path, doc = snapshot(a.store, a.target)
            print(json.dumps(doc, indent=1, sort_keys=True) if a.json else json.dumps(doc["counts"]))
            print(path, file=sys.stderr)
    except (ValueError, KeyError, json.JSONDecodeError) as e:
        print(f"kg: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
