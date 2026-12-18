#!/usr/bin/env python3
"""Recompute a nib agent's cost from its meta.json and Sail flex prices.

The meter in meta.json reports cost_usd. This script reads the same token
counters, gets the prices from GET https://api.sailresearch.com/v1/models
(or from --input/--cached/--output per 1M tokens), and checks the arithmetic.

    SAIL_API_KEY=... python3 examples/usage-meter/verify.py .nib/agents/worker/meta.json
    python3 examples/usage-meter/verify.py meta.json --input 0.05 --cached 0 --output 0.15

Exit status is 0 only when every checked row matches to within 1e-12 USD.
Stdlib only.
"""
import argparse
import json
import os
import sys
import urllib.request

MODELS_URL = os.environ.get("SAIL_MODELS_URL", "https://api.sailresearch.com/v1/models")
TIER = os.environ.get("SAIL_TIER", "flex")


def live_prices(model, key):
    req = urllib.request.Request(MODELS_URL, headers={"Authorization": "Bearer " + key})
    with urllib.request.urlopen(req, timeout=20) as r:
        data = json.load(r)
    for row in data.get("data", []):
        if row.get("id") == model:
            p = row["pricing_usd_per_million_tokens"][TIER]
            return {"input": float(p["input"]), "cached": float(p.get("cached_input", p["input"])),
                    "output": float(p["output"])}
    raise SystemExit("No price for %s tier %s in %s" % (model, TIER, MODELS_URL))


def cost(tok_in, tok_cached, tok_out, p):
    cached = min(max(tok_cached, 0), max(tok_in, 0))
    return ((tok_in - cached) * p["input"] + cached * p["cached"] + tok_out * p["output"]) / 1e6


def rows(meta):
    by = meta.get("by_model")
    if isinstance(by, dict) and by:
        for model, st in sorted(by.items()):
            if "deepseek" not in model.lower() or not isinstance(st, dict):
                continue
            yield model, st
        return
    model = meta.get("model_served") or meta.get("model")
    if model:
        row = {"tok_in": meta.get("tok_in", 0), "tok_cached": meta.get("tok_cached", 0),
               "tok_out": meta.get("tok_out", 0), "cost_usd": meta.get("cost_usd")}
        if model:
            yield model, row


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("meta", nargs="+", help="path to .nib/agents/<name>/meta.json")
    ap.add_argument("--input", type=float, help="USD per 1M input tokens (skips /v1/models)")
    ap.add_argument("--cached", type=float, help="USD per 1M cached input tokens")
    ap.add_argument("--output", type=float, help="USD per 1M output tokens")
    args = ap.parse_args(argv)
    fixed = None
    if args.input is not None and args.cached is not None and args.output is not None:
        fixed = {"input": args.input, "cached": args.cached, "output": args.output}
    elif any(v is not None for v in (args.input, args.cached, args.output)):
        ap.error("pass all three of --input --cached --output or none")
    key = os.environ.get("SAIL_API_KEY", "")
    if fixed is None and not key:
        ap.error("SAIL_API_KEY is required to read live prices (or pass --input --cached --output)")
    cache = {}
    bad = False
    for path in args.meta:
        with open(path, encoding="utf8") as f:
            meta = json.load(f)
        found = False
        for model, st in rows(meta):
            found = True
            p = fixed
            if p is None:
                if model not in cache:
                    cache[model] = live_prices(model, key)
                p = cache[model]
            tin, tc, tout = (int(st.get(k) or 0) for k in ("tok_in", "tok_cached", "tok_out"))
            reported = st.get("cost_usd", st.get("api_cost_usd"))
            expect = cost(tin, tc, tout, p)
            if not isinstance(reported, (int, float)):
                print("%s: %s has no reported cost_usd" % (path, model))
                bad = True
                continue
            diff = abs(expect - float(reported))
            ok = diff <= 1e-12
            bad = bad or not ok
            hit = (100.0 * min(tc, tin) / tin) if tin else 0.0
            print("%s  %s" % (path, model))
            print("  %s in (%s cached, %.2f%%) / %s out -> reported $%.8f, recomputed $%.8f, diff $%.10f %s"
                  % (f"{tin:,}", f"{min(tc, tin):,}", hit, f"{tout:,}", float(reported), expect, diff,
                     "OK" if ok else "MISMATCH"))
            if ok:
                print("  prices: $%g input / $%g cached / $%g output per 1M"
                      % (p["input"], p["cached"], p["output"]))
        if not found:
            print("%s: no DeepSeek row found" % path)
            bad = True
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
