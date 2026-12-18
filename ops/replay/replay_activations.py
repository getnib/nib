"""Replay stored agent trajectories through an open model and keep pooled activations.

Design: docs/ACTIVATION_REPLAY.md. Prototype for small Hugging Face causal LMs; the DeepSeek
V4.1 Flash run uses the same data format with the reference TP8 runtime instead of HF.

Optimizations shown here:
  * prefix sharing: an agent segment is append-only, so ONE causal forward pass over the whole
    segment gives the activations every turn's prompt produced (checked by --selftest);
  * only the layers needed: the forward stops after the deepest requested layer (no lm_head);
  * batching: segments are sorted by length and packed up to --max-batch-tokens, right-padded;
  * pooled storage: per assistant turn, the decision-point vector (last prompt token) and the
    mean over the turn's own tokens, fp16, for the requested layers only.

Commands:
  replay   --manifest m.jsonl --out DIR [--model M] [--layers 6,12]
  contrast --acts DIR --out steer.safetensors   (diff of means, good minus bad, per layer)
  selftest [--model M]                           (prefix-shared == per-turn, batched == single)

Manifest rows: {"id", "path", "task_id", "pair_id", "label": "good"|"bad", "score"}.
Trajectory rows: OpenAI chat messages (role, content, tool_calls, tool_call_id,
reasoning_content); optional "usage": {"prompt_tokens"} on assistant rows is used as a checksum.
"""
import argparse
import bisect
import json
import os
import sys
import tempfile

import torch
from safetensors.torch import load_file, save_file
from transformers import AutoModelForCausalLM, AutoTokenizer

DEFAULT_MODEL = "Qwen/Qwen2.5-0.5B-Instruct"
MARK = "[nib compaction]"  # compact.py summary rows start a new segment


class _Stop(Exception):
    pass


def load(model_name, device, dtype=torch.float32):
    tok = AutoTokenizer.from_pretrained(model_name)
    model = AutoModelForCausalLM.from_pretrained(model_name, dtype=dtype).to(device).eval()
    return tok, model


def decoder_layers(model):
    for path in ("model.layers", "transformer.h", "gpt_neox.layers"):
        obj = model
        try:
            for part in path.split("."):
                obj = getattr(obj, part)
            return obj
        except AttributeError:
            continue
    raise SystemExit("cannot find decoder layers on %s" % type(model).__name__)


def clean(row):
    """Keep what the template needs; tool-call arguments must be strings or dicts, not lost."""
    out = {k: row[k] for k in ("role", "content", "tool_calls", "tool_call_id", "name", "reasoning_content") if k in row}
    if out.get("content") is None:
        out["content"] = ""
    for tc in out.get("tool_calls") or []:
        fn = tc.get("function", {})
        if isinstance(fn.get("arguments"), str):
            try:
                fn["arguments"] = json.loads(fn["arguments"] or "{}")
            except ValueError:
                pass
    return out


def segments(rows):
    """Split a transcript at compaction summaries: each segment is one append-only context."""
    head = [r for r in rows[:1] if r.get("role") == "system"]
    segs, cur = [], []
    for row in rows:
        if isinstance(row.get("content"), str) and row["content"].startswith(MARK) and cur:
            segs.append(cur)
            cur = list(head)
        cur.append(row)
    if cur:
        segs.append(cur)
    return segs


def render(tok, msgs, gen=False):
    return tok.apply_chat_template(msgs, tokenize=False, add_generation_prompt=gen)


def plan_segment(tok, msgs):
    """Tokenize a segment once and find, per assistant turn, its decision point and token span.

    Returns ids, turns=[(msg_index, decision_pos, span_start, span_end)] and whether the
    template is append-only (every turn's prompt text is a prefix of the full text)."""
    msgs = [clean(m) for m in msgs]
    full = render(tok, msgs)
    enc = tok(full, return_offsets_mapping=True, add_special_tokens=False)
    ids, offs = enc["input_ids"], enc["offset_mapping"]

    ends = [end for _, end in offs]

    def tok_at(char):  # number of tokens that end at or before this char offset
        return bisect.bisect_right(ends, char)

    turns, append_only = [], True
    for i, m in enumerate(msgs):
        if m["role"] != "assistant" or i == 0:
            continue
        prompt = render(tok, msgs[:i], gen=True)
        done = render(tok, msgs[: i + 1])
        if not full.startswith(prompt) or not full.startswith(done):
            append_only = False
            continue
        p, d = tok_at(len(prompt)), tok_at(len(done))
        if p == 0 or d <= p:
            continue
        turns.append((i, p - 1, p, d))
    return ids, turns, append_only


@torch.no_grad()
def forward_layers(model, batch_ids, layers, device, pad_id):
    """Run a right-padded batch and return {layer: [B, T, D]} hidden states (block outputs).
    The forward stops right after the deepest requested layer."""
    blocks = decoder_layers(model)
    deepest = max(layers)
    width = max(len(x) for x in batch_ids)
    ids = torch.full((len(batch_ids), width), pad_id, dtype=torch.long)
    mask = torch.zeros_like(ids)
    for b, x in enumerate(batch_ids):
        ids[b, : len(x)] = torch.tensor(x)
        mask[b, : len(x)] = 1
    got, hooks = {}, []

    def make(idx):
        def hook(_mod, _inp, out):
            got[idx] = (out[0] if isinstance(out, tuple) else out).detach().float()
            if idx == deepest:
                raise _Stop

        return hook

    for idx in layers:
        hooks.append(blocks[idx].register_forward_hook(make(idx)))
    try:
        model(input_ids=ids.to(device), attention_mask=mask.to(device), use_cache=False)
    except _Stop:
        pass
    finally:
        for h in hooks:
            h.remove()
    return got


def pack(items, max_tokens):
    """Length-sorted batches whose padded size stays under max_tokens."""
    items = sorted(items, key=lambda it: len(it["ids"]))
    batch, out = [], []
    for it in items:
        if batch and len(it["ids"]) * (len(batch) + 1) > max_tokens:
            out.append(batch)
            batch = []
        batch.append(it)
    if batch:
        out.append(batch)
    return out


def replay(args):
    device = pick_device(args.device)
    tok, model = load(args.model, device)
    layers = [int(x) for x in args.layers.split(",")]
    pad = tok.pad_token_id if tok.pad_token_id is not None else 0
    os.makedirs(args.out, exist_ok=True)
    items = []
    with open(args.manifest) as fh:
        manifest = [json.loads(l) for l in fh if l.strip()]
    for meta in manifest:
        with open(meta["path"]) as fh:
            rows = [json.loads(l) for l in fh if l.strip()]
        for s, seg in enumerate(segments(rows)):
            ids, turns, ok = plan_segment(tok, seg)
            if not turns:
                continue
            if len(ids) > args.max_len:  # longer than the context we budget for: keep the tail
                cut = len(ids) - args.max_len
                ids = ids[cut:]
                turns = [(i, d - cut, a - cut, b - cut) for i, d, a, b in turns if a - cut >= 0]
            items.append({"meta": meta, "seg": s, "ids": ids, "turns": turns, "append_only": ok, "rows": seg})
    index, tokens = [], 0
    for batch in pack(items, args.max_batch_tokens):
        hs = forward_layers(model, [it["ids"] for it in batch], layers, device, pad)
        for b, it in enumerate(batch):
            tokens += len(it["ids"])
            tensors = {}
            for L in layers:
                h = hs[L][b]
                tensors["L%d.decision" % L] = torch.stack([h[d] for _, d, _, _ in it["turns"]]).half().cpu()
                tensors["L%d.span_mean" % L] = torch.stack([h[a:e].mean(0) for _, _, a, e in it["turns"]]).half().cpu()
            name = "%s.seg%d.safetensors" % (it["meta"]["id"], it["seg"])
            save_file(tensors, os.path.join(args.out, name))
            checks = []
            for i, d, _, _ in it["turns"]:
                want = (it["rows"][i].get("usage") or {}).get("prompt_tokens")
                if want:
                    checks.append({"msg": i, "stored": want, "replayed": d + 1})
            index.append({**{k: it["meta"].get(k) for k in ("id", "task_id", "pair_id", "label", "score")},
                          "segment": it["seg"], "file": name, "tokens": len(it["ids"]),
                          "turns": [t[0] for t in it["turns"]], "append_only": it["append_only"],
                          "prompt_token_checks": checks, "model": args.model, "layers": layers})
    with open(os.path.join(args.out, "index.jsonl"), "w") as fh:
        for row in index:
            fh.write(json.dumps(row) + "\n")
    print(json.dumps({"segments": len(index), "tokens": tokens, "layers": layers, "out": args.out}))


def contrast(args):
    """Steering direction per layer = mean(good turns) - mean(bad turns), within pairs."""
    with open(os.path.join(args.acts, "index.jsonl")) as fh:
        index = [json.loads(l) for l in fh if l.strip()]
    sums, report = {}, {}
    for row in index:
        if row.get("label") not in ("good", "bad"):
            continue
        t = load_file(os.path.join(args.acts, row["file"]))
        for key, v in t.items():
            if not key.endswith("." + args.pool):
                continue
            L = key.split(".")[0]
            s = sums.setdefault(L, {"good": [0, 0], "bad": [0, 0]})[row["label"]]
            s[0] = s[0] + v.float().sum(0)
            s[1] += v.shape[0]
    out = {}
    for L, s in sums.items():
        if not s["good"][1] or not s["bad"][1]:
            continue
        g, b = s["good"][0] / s["good"][1], s["bad"][0] / s["bad"][1]
        vec = g - b
        out[L] = vec
        report[L] = {"norm": round(vec.norm().item(), 4), "good_turns": s["good"][1], "bad_turns": s["bad"][1],
                     "cos_good_bad_means": round(torch.nn.functional.cosine_similarity(g, b, dim=0).item(), 4)}
    save_file({k: v.contiguous() for k, v in out.items()}, args.out)
    print(json.dumps({"out": args.out, "pool": args.pool, "layers": report}))


def pick_device(name):
    if name != "auto":
        return name
    if torch.cuda.is_available():
        return "cuda"
    return "cpu"  # MPS sdpa with padding masks is not bit-stable enough for the self-test


def _synthetic(good):
    tools_call = {"id": "c1", "type": "function", "function": {"name": "run", "arguments": json.dumps({"cmd": "pytest -q"})}}
    rows = [
        {"role": "system", "content": "You are a careful coding agent."},
        {"role": "user", "content": "Fix the failing test in utils.py."},
        {"role": "assistant", "content": "I will run the tests first." if good else "Done, it is fixed.",
         "tool_calls": [tools_call] if good else []},
        {"role": "tool", "tool_call_id": "c1", "content": "1 failed: test_parse (KeyError 'x')"},
        {"role": "assistant", "content": "The parser drops key x; patching and re-running." if good else "Probably fine."},
        {"role": "user", "content": "Status?"},
        {"role": "assistant", "content": "All tests pass after the patch." if good else "I did not check."},
    ]
    if not good:
        rows[2].pop("tool_calls")
    return rows


def selftest(args):
    device = pick_device(args.device)
    tok, model = load(args.model, device)
    n = len(decoder_layers(model))
    layers = [n // 3, (2 * n) // 3]
    pad = tok.pad_token_id if tok.pad_token_id is not None else 0
    worst = 0.0
    for good in (True, False):
        ids, turns, ok = plan_segment(tok, _synthetic(good))
        assert ok and turns, "template is not append-only for this conversation"
        full = forward_layers(model, [ids], layers, device, pad)
        for _, d, _, _ in turns:  # the prompt that turn actually saw, run on its own
            alone = forward_layers(model, [ids[: d + 1]], layers, device, pad)
            for L in layers:
                worst = max(worst, (full[L][0, d] - alone[L][0, d]).abs().max().item()
                            / (alone[L][0, d].abs().max().item() + 1e-6))
    a, _, _ = plan_segment(tok, _synthetic(True))
    b, _, _ = plan_segment(tok, _synthetic(False))
    one = forward_layers(model, [b], layers, device, pad)
    both = forward_layers(model, [a, b] if len(a) >= len(b) else [b, a], layers, device, pad)
    row = 1 if len(a) >= len(b) else 0
    batch_err = max((one[L][0] - both[L][row, : len(b)]).abs().max().item() for L in layers)
    assert worst < 1e-3, "prefix-shared activations differ from per-turn ones (rel %.2e)" % worst
    assert batch_err < 1e-3, "batched activations differ from single (abs %.2e)" % batch_err
    with tempfile.TemporaryDirectory() as tmp:
        man = os.path.join(tmp, "m.jsonl")
        with open(man, "w") as fh:
            for good in (True, False):
                p = os.path.join(tmp, "%s.jsonl" % good)
                with open(p, "w") as tf:
                    for r in _synthetic(good):
                        tf.write(json.dumps(r) + "\n")
                fh.write(json.dumps({"id": "t-%s" % ("good" if good else "bad"), "path": p, "task_id": "fix-utils",
                                     "pair_id": "p1", "label": "good" if good else "bad"}) + "\n")
        ns = argparse.Namespace(model=args.model, device=device, manifest=man, out=os.path.join(tmp, "acts"),
                                layers=",".join(map(str, layers)), max_batch_tokens=8192, max_len=32768)
        replay(ns)
        contrast(argparse.Namespace(acts=ns.out, out=os.path.join(tmp, "steer.safetensors"), pool="span_mean"))
    print(json.dumps({"selftest": "ok", "prefix_vs_per_turn_max_rel_err": worst, "batched_vs_single_max_abs_err": batch_err}))


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("replay")
    r.add_argument("--manifest", required=True)
    r.add_argument("--out", required=True)
    r.add_argument("--model", default=DEFAULT_MODEL)
    r.add_argument("--layers", default="8,16")
    r.add_argument("--max-batch-tokens", type=int, default=16384)
    r.add_argument("--max-len", type=int, default=32768)
    r.add_argument("--device", default="auto")
    c = sub.add_parser("contrast")
    c.add_argument("--acts", required=True)
    c.add_argument("--out", required=True)
    c.add_argument("--pool", default="span_mean", choices=["span_mean", "decision"])
    s = sub.add_parser("selftest")
    s.add_argument("--model", default=DEFAULT_MODEL)
    s.add_argument("--device", default="auto")
    args = ap.parse_args(argv)
    {"replay": replay, "contrast": contrast, "selftest": selftest}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
