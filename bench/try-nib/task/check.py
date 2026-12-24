#!/usr/bin/env python3
"""Small check for the try-nib task adapted from Terminal-Bench 4.1 'html-js-filter'.
Runs filter.py on a copy of sample.html in a temp dir and checks: JavaScript removed, benign HTML kept."""
import os, re, shutil, subprocess, sys, tempfile

base = os.path.dirname(os.path.abspath(__file__))
filt = os.path.join(base, "filter.py")
src = os.path.join(base, "sample.html")
if not os.path.exists(filt):
    print("FAIL: filter.py missing in the current directory"); print("RESULT: FAIL"); sys.exit(1)
work = tempfile.mkdtemp(prefix="try-nib-check-")
shutil.copyfile(filt, os.path.join(work, "filter.py"))
shutil.copyfile(src, os.path.join(work, "sample.html"))
r = subprocess.run([sys.executable, "filter.py", "sample.html"], cwd=work, timeout=60, capture_output=True, text=True)
p = os.path.join(work, "sample.html")
out = open(p, encoding="utf-8", errors="replace").read() if os.path.exists(p) else ""
checks = [
    ("filter.py exits 0", r.returncode == 0, f"rc={r.returncode} {(r.stderr or '')[:120]}"),
    ("no <script> left", not re.search(r"<\s*script", out, re.I), ""),
    ("no javascript:/vbscript: URLs", not re.search(r"javascript\s*:|vbscript\s*:", out, re.I), ""),
    ("no inline on*= handlers", not re.search(r"\son[a-z]+\s*=", out, re.I), ""),
]
for word in ["Quarterly Report", "Hello", "world", "good link", "https://example.com/ok", "Style kept", "A &", "colspan", "search"]:
    checks.append((f"kept: {word}", word in out, ""))
ok = all(c[1] for c in checks)
for name, passed, extra in checks:
    print(("PASS " if passed else "FAIL ") + name + ((" " + extra) if extra and not passed else ""))
print("RESULT:", "PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
