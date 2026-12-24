#!/bin/sh
# try-nib.sh — one install command, one tiny public task, one cheap model, exact cost, one transcript.
# Task adapted from the public Terminal-Bench 4.1 task "html-js-filter" (tiny, 244 KB) with a small local check.
set -eu
MODEL="${NIB_TRY_MODEL:-deepseek-ai/DeepSeek-V4.1-Flash-1214}"
MAX_TURNS="${NIB_TRY_MAX_TURNS:-20}"
MAX_COST="${NIB_TRY_MAX_COST:-0.25}"
case "$0" in
  */*) HERE="$(cd "$(dirname "$0")" && pwd)" ;;
  *) HERE="" ;;
esac
PUBLIC_RAW="${NIB_TRY_RAW:-https://raw.githubusercontent.com/getnib/nib/main/bench/try-nib}"
if [ -z "${NIB_TRY_OUT:-}" ]; then
  if [ -n "$HERE" ] && [ -d "$HERE/task" ]; then OUT="$HERE/output"; else OUT="$PWD/try-nib-out"; fi
fi
OUT="${OUT}"
mkdir -p "$OUT"

# 1) one install command (skipped only if nib is already on PATH)
if ! command -v nib >/dev/null 2>&1; then
  echo "== install nib =="
  curl -fsSL https://raw.githubusercontent.com/getnib/nib/main/install.sh | sh
  PATH="$HOME/.local/bin:$PATH"; export PATH
fi
echo "nib: $(command -v nib) version $(nib --version 2>/dev/null | head -1)"

if [ -z "${SAIL_API_KEY:-}" ] && [ "$MODEL" = "deepseek-ai/DeepSeek-V4.1-Flash-1214" ]; then
  echo "SAIL_API_KEY is needed for the cheap model $MODEL (Sail flex: \$0.05 in / \$0 cached / \$0.15 out per 1M tokens)." >&2
  echo "Set it (export SAIL_API_KEY=...) or choose another cheap model: NIB_TRY_MODEL=... ./try-nib.sh" >&2
  exit 2
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/try-nib-XXXXXX")"
if [ -n "$HERE" ] && [ -f "$HERE/task/instruction.md" ]; then
  TASK="$HERE/task"
else
  TASK="$WORK/task"; mkdir -p "$TASK"
  for f in instruction.md sample.html check.py; do
    curl -fsSL "$PUBLIC_RAW/task/$f" -o "$TASK/$f" || { echo "could not fetch $PUBLIC_RAW/task/$f" >&2; exit 2; }
  done
fi
cp "$TASK/instruction.md" "$TASK/sample.html" "$TASK/check.py" "$WORK/"
echo "== workdir: $WORK"

# 2) one public small task, one cheap model, one nib run
START=$(date +%s)
( cd "$WORK" && NIB_ROOT="$WORK" NIB_STATE_DIR="$WORK/.nib" timeout 180 \
  nib -n try -m "$MODEL" --fresh "max_turns=$MAX_TURNS" "max_cost_usd=$MAX_COST" \
  "$(cat instruction.md)" ) > "$OUT/run.log" 2>&1 || true
END=$(date +%s)
SECS=$((END - START))

# 3) check the result
( cd "$WORK" && python3 check.py ) > "$OUT/check.log" 2>&1 || true
cp "$WORK/.nib/agents/try/transcript.jsonl" "$OUT/transcript.jsonl" 2>/dev/null || : > "$OUT/transcript.jsonl"
cp "$WORK/.nib/agents/try/events.jsonl" "$OUT/events.jsonl" 2>/dev/null || : > "$OUT/events.jsonl"

# 4) numbers + what the transcript/events prove
python3 - "$OUT" "$MODEL" "$SECS" "$MAX_TURNS" "$MAX_COST" "$WORK" <<'PY'
import json, os, sys
out, model, secs, max_turns, max_cost, work = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], sys.argv[5], sys.argv[6]
def load(p):
    try: return [json.loads(l) for l in open(p) if l.strip()]
    except Exception: return []
T = load(os.path.join(out, "transcript.jsonl")); E = load(os.path.join(out, "events.jsonl"))
C = open(os.path.join(out, "check.log")).read() if os.path.exists(os.path.join(out, "check.log")) else ""
passed = "RESULT: PASS" in C
sail = [e for e in E if e.get("kind") == "sail_response"]
cost = round(sum(float(e.get("cost_usd") or 0) for e in sail), 6)
tin = sum(int(e.get("input_tokens") or 0) for e in sail); tc = sum(int(e.get("cached_tokens") or 0) for e in sail); tout = sum(int(e.get("output_tokens") or 0) for e in sail)
asst = [x for x in T if x.get("role") == "assistant"]
with_reason = sum(1 for x in asst if (x.get("reasoning_content") or "").strip())
# one reply per model turn, never a second request while one is still running
turns = sorted(set(e.get("turn") for e in sail if e.get("turn") is not None))
per_turn = {}
for t in turns:
    seq = [e for e in E if str(e.get("turn")) == str(t) and e.get("kind") in ("sail_status", "sail_response")]
    states = [e.get("status") for e in seq]
    requeued = 0; seen_inprog = False
    for s in states:
        if s == "in_progress": seen_inprog = True
        if s == "queued" and seen_inprog: requeued += 1
    per_turn[t] = {"responses": sum(1 for e in seq if e.get("kind") == "sail_response"), "requeued_after_in_progress": requeued}
bad = [t for t, v in per_turn.items() if v["responses"] != 1 or v["requeued_after_in_progress"] > 0]
res = {"model": model, "passed": passed, "elapsed_s": secs, "cost_usd": cost, "cost_note": "exact cost from Sail flex token counts written by nib (input/cached/output)",
       "turns": len(asst), "requests": len(sail), "input_tokens": tin, "cached_tokens": tc, "output_tokens": tout,
       "assistant_messages": len(asst), "assistant_with_reasoning": with_reason,
       "one_reply_per_turn": len(bad) == 0, "turns_checked": len(turns), "bad_turns": bad,
       "transcript": os.path.join(out, "transcript.jsonl"), "events": os.path.join(out, "events.jsonl")}
json.dump(res, open(os.path.join(out, "result.json"), "w"), indent=1)
print("== result ==")
print(("PASS" if passed else "FAIL") + f" | {secs} s | ${cost:.4f} | turns {len(asst)} | model {model}")
print(f"tokens: in {tin}, cached {tc}, out {tout}")
print(f"reasoning kept: {with_reason} of {len(asst)} assistant messages have reasoning_content in transcript.jsonl")
print(f"one reply per turn: {res['one_reply_per_turn']} ({len(bad)} bad turns of {len(turns)}); no re-send after in_progress")
print("transcript:", res["transcript"])
print("events:    ", res["events"])
print("result:    ", os.path.join(out, "result.json"))
PY
echo "(workdir kept at $WORK)"
