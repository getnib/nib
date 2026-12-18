import json
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import kg
import watch


def run(cwd, *args):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


class WatchTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = os.path.join(self.tmp.name, "repo")
        os.makedirs(self.repo)
        self.store = os.path.join(self.tmp.name, "kg")
        run(self.repo, "git", "init", "-q", "-b", "main")
        run(self.repo, "git", "config", "user.email", "t@t")
        run(self.repo, "git", "config", "user.name", "t")
        os.makedirs(os.path.join(self.repo, "src"))
        self.commit("src/parser.py", "x = 1\n", "init")
        kg.append_event(self.store, {
            "id": "comp:parser", "type": "component", "target": "acme", "commit": "init123",
            "agent": "me", "model": "m", "ts": "2026-01-01T00:00:00Z",
            "data": {"paths": ["src/parser.py"], "interface": ["parse()"], "owner": "me"}})
        kg.append_event(self.store, {
            "id": "comp:cli", "type": "component", "target": "acme", "commit": "init123",
            "agent": "me", "model": "m", "ts": "2026-01-01T00:00:00Z",
            "edges": [{"rel": "depends_on", "to": "comp:parser"}],
            "data": {"paths": ["src/cli.py"], "interface": ["main()"], "owner": "me"}})
        kg.append_event(self.store, {
            "id": "inv:parser.bounds", "type": "invariant", "target": "acme", "commit": "init123",
            "agent": "me", "model": "m", "ts": "2026-01-01T00:00:00Z",
            "data": {"component": "comp:parser", "statement": "index in range"}})
        self.config = {"repo": self.repo, "branch": "main", "target": "acme",
                       "scope": ["src/**"], "agent": "watch", "model": "git"}

    def tearDown(self):
        self.tmp.cleanup()

    def commit(self, path, text, message):
        full = os.path.join(self.repo, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "w") as f:
            f.write(text)
        run(self.repo, "git", "add", "-A")
        run(self.repo, "git", "commit", "-q", "-m", message)
        return run(self.repo, "git", "rev-parse", "HEAD")

    def runs(self):
        return [ev for _, _, ev in kg.read_events(self.store, "acme") if ev.get("type") == "run"]

    def test_baseline_then_one_commit_then_idempotent(self):
        base = watch.watch(self.config, self.store)
        self.assertEqual(base["written"], None)
        self.assertEqual(self.runs(), [])
        head = self.commit("src/parser.py", "x = 2\n", "change parser")
        first = watch.watch(self.config, self.store)
        self.assertEqual(first["changed_components"], ["comp:parser"])
        self.assertEqual(first["reverify_components"], ["comp:cli", "comp:parser"])
        self.assertEqual(len(self.runs()), 1)
        ev = self.runs()[0]
        self.assertEqual(ev["commit"], head)
        self.assertEqual(ev["data"]["old"], first["old"])
        self.assertEqual(ev["data"]["new"], head)
        self.assertEqual(ev["data"]["trigger"], "commit")
        self.assertEqual(ev["data"]["reverify_invariants"], ["inv:parser.bounds"])
        again = watch.watch(self.config, self.store)
        self.assertEqual(again["written"], None)
        self.assertEqual(len(self.runs()), 1)

    def test_scope_ignores_outside_commit(self):
        watch.watch(self.config, self.store)
        self.commit("README.md", "docs\n", "docs")
        result = watch.watch(self.config, self.store)
        self.assertEqual(result["changed_components"], [])
        self.assertEqual(len(self.runs()), 1)

    def test_config_last_run_overrides_baseline(self):
        head = self.commit("src/parser.py", "x = 3\n", "change parser")
        cfg = dict(self.config, last_run=run(self.repo, "git", "rev-parse", "HEAD~1"))
        result = watch.watch(cfg, self.store)
        self.assertEqual(result["new"], head)
        self.assertEqual(result["changed_components"], ["comp:parser"])


if __name__ == "__main__":
    unittest.main()
