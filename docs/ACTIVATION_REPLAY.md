# Activation replay (checklist 56b / 57)

Goal: get DeepSeek V4.1 Flash activations for stored nib trajectories, cheaply, so we can find
steering directions from paired swarm runs and bake them into LoRA iterations (item 55).
Prototype: `ops/replay/replay_activations.py` (runs on a small HF model; `selftest` passes).

## 1. The key trick: one forward pass per segment

An agent segment is append-only. When tools are defined, the V4.1 encoder keeps every earlier
turn's `reasoning_content` (`encoding.py`: `effective_drop_thinking = False` if any message has
tools). So turn N's prompt is a token prefix of the full segment, and causal attention means one
forward pass over the full segment yields the exact activations every turn saw.

- Measured on two real transcripts: the sum of per-turn prompt lengths is 53x and 58x the segment
  length. Naive per-turn replay would cost ~55x more.
- `selftest` checks this on Qwen2.5-0.5B: prefix-shared vs per-turn activations agree to a
  max relative error of 1e-6, and batched vs single to 1e-5 (fp32).
- Where it breaks: (a) `compact.py` compactions rewrite the transcript, so the replay unit is a
  segment between compactions, not a file; (b) `fit_messages` may prune a single request before a
  call, so that call saw something the transcript does not show; (c) no tools plus thinking mode
  drops old reasoning at each new user turn. The script splits at `[nib compaction]` rows and
  records `append_only` per segment; (b) needs the request log below.

## 2. Data format

Input stays what boxes already write: `transcript.jsonl`, one OpenAI-style message per line
(`role, content, tool_calls, tool_call_id, reasoning_content`). The 4 non-migrated GCS
transcripts I checked have reasoning and tool arguments intact. Boxes must add three things, all
async to GCS like events:

1. `replay.json` per chat: `model` (exact id + HF revision), `thinking_mode`, `reasoning_effort`,
   `tools` (the JSON schemas: they render into the prompt), sampler settings, `task_id`,
   `swarm_id`, `pair_id`, provenance (`sail` = on-policy, `migrated:<harness>` = off-policy).
2. `requests.jsonl`: per model call, `{call, rows, pruned, request_sha256, prompt_tokens}`. The
   replay re-encodes and must hit `prompt_tokens` exactly; a mismatch means a template or
   pruning drift and the segment is dropped. The script already compares stored
   `usage.prompt_tokens` with the replayed decision position.
3. `outcome.json`: judge score and benchmark result, written when the task is judged.

Manifest for a replay job (one JSON row per trajectory): `{id, path, task_id, pair_id, label, score}`.

Output per segment, `ACTS/<id>.seg<k>.safetensors`, fp16, for each captured layer L:
`L<L>.decision` = [assistant turns, d] (last prompt token before each turn, the point where the
model decides) and `L<L>.span_mean` = [turns, d] (mean over the turn's own tokens), plus
`index.jsonl` (tokens, turn indices, `append_only`, prompt-token checks, model, layers).
Storage: 2 vectors x 4 layers x 5120 x 2 B = 82 KB per turn; ~100 turns gives ~8 MB per
trajectory, so ~8 GB per 1k trajectories in `gs://cindersec-durable/replay/`. Keeping every token
of even one layer would be 163k x 5120 x 2 B = 1.7 GB per trajectory, so we pool on the GPU and
never ship full sequences.

Provenance matters. Only trajectories sampled from V4.1-Flash-1214 through Sail are on-policy.
Migrated BB/claude-code threads (e.g. `thr_5scqsquq8v`, 7.2 MB, over 1M tokens) only tell us how
the model reads that text, and should not feed steering.

## 3. Which checkpoint

`deepseek-ai/DeepSeek-V4.1-Flash-1214` on Hugging Face is the exact release Sail serves (MIT,
uploaded 2026-12-14). It is 510 GB (FP8 attention, FP4 routed experts, int8 engram tables), 40
layers, d=5120, 384 routed experts with 6 active plus 1 shared, about 13B active params (my
estimate from the shapes). The only runtime published is a reference TP8 torchrun (`inference/`)
with Hyper-Connections (`hc_mult=4`): the residual stream is 4 copies of 5120.
To do: confirm with Sail that they serve the unmodified weights (same quantization).

Hook points in `inference/model.py` `Block.forward`:
- Read: the collapsed FFN input `hc_pre(x, attn_pre)`, [b, s, 5120]. This is the closest thing to
  a single residual vector. Optionally also the block output stream, [b, s, 4, 5120].
- Steer: add `alpha * v` to the attention output just before `hc_post`. `post` spreads it over the
  4 copies, and this is the same space `attn.wo_b` writes, which is where a LoRA lands (section 5).
- Only the layers needed: patch `Transformer.forward` to stop after the deepest captured layer and
  skip the head. Capturing up to layer 28 of 40 saves ~30% of FLOPs. Pool on the GPU, at decision
  and span positions only, before anything goes to host memory.
- Long segments: chunked prefill (`start_pos` chunks of 16-32k); V4.1's compressed KV keeps a
  160k-token segment cheap. Batching: sort segments by length and pack by tokens (as in the
  prototype). Forked swarms share a prefix: prefill it once and copy the KV per branch.

## 4. Compute: what the org has today

Checked 2026-12-17 on GCP project `example-project`:
- It is billed to **01B9DF** (0xcindersec AI Ultra), not 01F570 as the task says. the owner to confirm
  which account should pay.
- `GPUS_ALL_REGIONS` = 1. On-demand A100, A100-80GB, H100, H200 and B200 quota is 0. One L4 (24 GB)
  per region. The only big-GPU quota is preemptible (4x A100-40GB, 2x A100-80GB in us-central1),
  which the no-spot rule rules out.
- Hugging Face: the CLI is not logged in on the Mac, and we have no HF compute. The weights are
  public, so no token is needed to download them.
- **Blocked:** a 510 GB model needs 8x H200 (1128 GB) or, tightly, 8x H100 (640 GB). That means a
  quota request for `a3-ultragpu-8g` (8x H200) or `a3-highgpu-8g` on-demand, plus
  `GPUS_ALL_REGIONS` >= 8. The DWS calendar-mode reservation (non-spot) is the cheaper path if
  policy allows it. Until then the L4 can run the prototype on small models.

## 5. Cost per 1k trajectories

cost = tokens per trajectory x 1000 / prefill tok/s / 3600 x $/hr

- Tokens: 125k-188k per transcript (mean ~163k), measured on only 4 files with the Qwen
  tokenizer, so this is a rough number. Total: 1.63e8 tokens per 1k trajectories.
- $/hr (GCP SKU catalog, us-central1, GPU part only): H200 on-demand $9.31/GPU-hr, so 8x =
  $74.5, plus ~$10 of host, which gives ~$85/hr. DWS calendar H200 is $7.77/GPU-hr (~$72/hr).
  H100 on-demand is $9.80/GPU-hr.
- Throughput is **unmeasured**. 13B active is ~26 GFLOP/token. 8x H200 FP8 peaks near
  15.8 PFLOP/s, so 3-10% MFU on the reference runtime gives 15k-60k tok/s (30k central).
  Stopping at layer 28 makes this ~1.4x faster.

| throughput | GPU hours per 1k | cost per 1k (8x H200 on-demand) |
|---|---|---|
| 60k tok/s | 0.75 h | ~$64 |
| 30k tok/s (central) | 1.5 h | **~$128** |
| 15k tok/s | 3.0 h | ~$256 |

Add ~$10 per job start for loading 510 GB from GCS, and ~$0.16/month to store the activations.
For scale: the same tokens as Sail input cost $0.034/M x 163M = $5.5, so owning the activations
costs ~25x the API price of reading them. Naive per-turn replay would be ~$7k per 1k. The first
real run measures tok/s and replaces this table.

## 6. Paired swarms to contrast pairs (item 57)

1. Run N agents (N=4) on the same `task_id` and the same benchmark item, all with the same model
   and settings. Prefer forked swarms: share messages 0..k, then branch.
2. Judge each with the benchmark scorer (not a vibe judge). Keep pairs where the score gap is at
   least a threshold. Label best `good` and worst `bad`, with the same `pair_id`.
3. Replay both. There are two kinds of contrast:
   - Trajectory-level: per pair, mean of `span_mean` over good turns minus bad turns (what
     `contrast` does now). It is noisy, since the turns are not aligned.
   - Fork-level (cleaner): at the first divergent assistant turn after a shared prefix, the
     `decision` vectors are equal by construction. Contrast the divergent turns' `span_mean`, and
     the next decision point after each branch.
4. Direction v_L = mean over pairs of (good - bad), per layer. Controls before trusting it:
   a shuffled-label null (|v| must beat the null), a held-out pair probe (projection onto v must
   separate good and bad above chance), and regressing out length and task identity.
5. Validate by steering. Add alpha*v at layer L (section 3 hook) in our own inference, rerun
   held-out benchmark items, and sweep alpha. Sail cannot add activations, so this needs the same
   GPU box.

## 7. Feeding LoRA (item 55)

A constant steering vector is not a LoRA. Plan:
- Steering distillation: train a LoRA so the unsteered model matches the steered model
  (KL on next-token distributions over good-trajectory prompts). Targets: `attn.wq_b`,
  `attn.wo_a/wo_b` and the shared expert `w1/w2/w3`. Avoid the FP4 routed experts.
  Rank 8-32.
- Baselines in the same budget: SFT on good trajectories, and DPO on the (good, bad) pairs. The
  steering LoRA has to beat these to be worth keeping.
- Each LoRA is one iteration: fixed compute and time budget, scored on the benchmarks with speed,
  $ and quality, and the best is promoted. Activations from each new iteration are replayed again,
  because directions drift as the weights change.
- Open item: Sail LoRA serving for V4.1 Flash is not confirmed anywhere in this repo. Ask Sail
  about supported target modules and rank before training.

Prototype usage: `replay_activations.py selftest | replay --manifest m.jsonl --out acts --layers 8,16
| contrast --acts acts --out steer.safetensors`. Tested with torch 2.16, transformers 5.27, CPU.
