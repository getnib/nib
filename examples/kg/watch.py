#!/usr/bin/env python3
"""Map new git commits to knowledge-graph components and queue re-verification.

Stdlib only. Reads a small JSON config:

  {"repo": "../nib", "branch": "main", "target": "nib",
   "scope": ["src/**"], "agent": "watcher", "model": "git"}

First pass records the current head as a baseline and writes nothing. Each later
pass runs `git diff --name-only <last>..<head>`, maps changed files to component
nodes by their data.paths, adds transitive dependents (depends_on edges) and
writes one append-only `run` event to the store. A repeat pass at the same head
writes nothing. Optional "last_run" in the config overrides the stored baseline.
"""
import argparse
import fnmatch
import json
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import kg  # noqa: E402


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args], text=True).strip()


def in_scope(path, scope):
    if not scope:
        return True
    return any(fnmatch.fnmatch(path, pat) or (pat.endswith("/") and path.startswith(pat))
               for pat in scope)


def changed_files(repo, old, new):
    out = git(repo, "diff", "--name-only", old, new)
    return [line for line in out.splitlines() if line.strip()]


def component_ids(file, nodes):
    found = []
    for node_id, ev in nodes.items():
        if ev.get("type") != "component":
            continue
        for path in (ev.get("data") or {}).get("paths") or []:
            p = str(path).rstrip("/")
            if file == p or file.startswith(p + "/") or fnmatch.fnmatch(file, p):
                found.append(node_id)
                break
    return found


def with_dependents(nodes, components):
    """Changed components plus every component that transitively depends_on them."""
    reverse = {}
    for node_id, ev in nodes.items():
        for edge in ev.get("edges") or []:
            if edge.get("rel") == "depends_on":
                reverse.setdefault(edge.get("to"), set()).add(node_id)
    seen, stack = set(components), list(components)
    while stack:
        for dep in reverse.get(stack.pop(), ()):
            if dep not in seen:
                seen.add(dep)
                stack.append(dep)
    return sorted(seen)


def invariants_for(nodes, components):
    return sorted(nid for nid, ev in nodes.items()
                  if ev.get("type") == "invariant"
                  and (ev.get("data") or {}).get("component") in components)


def state_path(store, target, branch):
    safe = "".join(c if c.isalnum() or c in "-_." else "-" for c in branch)
    return os.path.join(store, target, "watch-" + safe + ".json")


def last_sha(store, target, branch, config):
    explicit = config.get("last_run") or config.get("last_run_sha")
    if explicit:
        return str(explicit)
    try:
        with open(state_path(store, target, branch)) as f:
            return json.load(f).get("sha")
    except (OSError, ValueError):
        pass
    latest = None
    for _, _, ev in kg.read_events(store, target):
        data = ev.get("data") or {}
        if ev.get("type") == "run" and data.get("branch") in (None, branch) and data.get("new"):
            if latest is None or (ev.get("ts") or "") >= latest[0]:
                latest = (ev.get("ts") or "", data["new"])
    return latest[1] if latest else None


def save_state(store, target, branch, sha, ts):
    path = state_path(store, target, branch)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path + ".tmp", "w") as f:
        json.dump({"branch": branch, "sha": sha, "updated": ts}, f, sort_keys=True)
    os.replace(path + ".tmp", path)


def watch(config, store=".nib/kg", dry_run=False):
    repo = config.get("repo")
    branch = config.get("branch") or "main"
    target = config.get("target")
    if not repo or not target:
        raise ValueError("config needs repo and target")
    head = git(repo, "rev-parse", branch)
    old = last_sha(store, target, branch, config)
    now = kg.utc_now()
    if not old:
        if not dry_run:
            save_state(store, target, branch, head, now)
        return {"baseline": head, "written": None}
    if old == head:
        return {"unchanged": head, "written": None}

    files = [f for f in changed_files(repo, old, head) if in_scope(f, config.get("scope"))]
    nodes = kg.fold(kg.read_events(store, target))
    changed = sorted({cid for f in files for cid in component_ids(f, nodes)})
    reverify = with_dependents(nodes, changed)
    event = {
        "id": "run:watch-%s-%s" % (target, head[:10]),
        "type": "run",
        "target": target,
        "commit": head,
        "agent": config.get("agent") or "watcher",
        "model": config.get("model") or "git",
        "ts": now,
        "evidence": files[:200] or ["git:%s..%s" % (old[:12], head[:12])],
        "edges": [{"rel": "checks", "to": cid} for cid in reverify],
        "data": {
            "trigger": config.get("trigger") or "commit",
            "old": old,
            "new": head,
            "branch": branch,
            "changed_files": files,
            "changed_components": changed,
            "reverify_components": reverify,
            "reverify_invariants": invariants_for(nodes, reverify),
        },
    }
    path = None if dry_run else kg.append_event(store, event)
    if not dry_run:
        save_state(store, target, branch, head, now)
    return {"old": old, "new": head, "changed_components": changed,
            "reverify_components": reverify, "written": path, "event": event}


def main(argv=None):
    ap = argparse.ArgumentParser(description="Watch a git clone and write KG run events")
    ap.add_argument("--config", required=True, help="JSON file: repo, branch, target, scope")
    ap.add_argument("--store", default=".nib/kg")
    ap.add_argument("--dry-run", action="store_true")
    args = ap.parse_args(argv)
    try:
        with open(args.config) as f:
            config = json.load(f)
        result = watch(config, args.store, args.dry_run)
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as e:
        print("watch: %s" % e, file=sys.stderr)
        return 1
    print(json.dumps({k: v for k, v in result.items() if k != "event"}, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
