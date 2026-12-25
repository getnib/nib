# The Usage Meter: verified prices, real cache savings

`nib` writes a meter file per agent after every step, so every claim about spend can be checked with `jq` and re-arithmetic. This page shows the receipts: where prices come from, a cache-hit test on the same prompt prefix, a real agent's lifetime meter, and the actual invoice versus a budget-rate estimate.

## Where the numbers come from

| What | Where | Notes |
| --- | --- | --- |
| Per-agent tokens and cost | `.nib/agents/<name>/meta.json` | `tok_in`, `tok_cached`, `tok_out`, `cache_hit_pct`, `cost_usd`, `cost_basis`, `by_model` |
| Sail flex prices | `GET https://api.sailresearch.com/v1/models` | read live and cached for 1 hour; a built-in price is used when that fails |
| Sail invoice for a day | Sail `box spend` (`cost_usd_nanos`) | the billed amount, distinct from any rate estimate |
| Budget-rate estimate | `$0.025` per active vCPU-h, `$0.015` per GB-h RAM, `$0.00012` per GB-h disk | shown separately and labelled as an estimate |

On **2026-12-18**, `GET /v1/models` returned for `deepseek-ai/DeepSeek-V4.1-Flash-1214`, tier `flex`:

| USD per 1M tokens | input | cached input | output |
| --- | ---: | ---: | ---: |
| Sail flex | **$0.05** | **$0.00** | **$0.15** |

The meter uses `cost_basis: "sail_flex"` and computes
`cost_usd = ((tok_in - tok_cached) × price_in + tok_cached × price_cached + tok_out × price_out) / 1e6`.
If `/v1/models` cannot be read, the driver is reported as unpriced rather than guessed.

## Receipt 1: the same prefix twice, 99.6% cheaper

Two `flex` Responses calls shared a ~50 KB system prefix. The second call only appended one user message, so the prefix stayed identical and the request was not a replay.

| Call | prompt tokens | cached tokens | output tokens | reported `cost_usd` | recomputed | diff |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 (cold) | 11,276 | 0 | 8 | `$0.00056500` | `$0.00056500` | `$0.0` |
| 2 (same prefix) | 11,285 | **11,264** (99.8%) | 8 | `$0.00000225` | `$0.00000225` | `$0.0` |

![Two same-prefix Sail flex calls: call 1 costs $0.000565, call 2 costs $0.00000225 with 11,264 of 11,285 prompt tokens cached](charts/usage-cache-proof.svg)

At the same price without cache, call 2 would cost `$0.00056545`; it cost `$0.00000225`, saving **`$0.00056320` (99.6%)**. Both calls together cost `$0.00056725`.

Reproduce: run two calls with the same `prompt_cache_key` against Sail flex and compare `usage.prompt_tokens_details.cached_tokens` (or `ops/cache_hit_proof.py` in the orchestration repo). `examples/usage-meter/verify.py` checks the per-agent arithmetic in receipt 2.

## Receipt 2: a real agent's lifetime meter

The `nib-usage` agent (this work) at the time of writing:

| tokens in | cached in | cache hit | tokens out | reported `cost_usd` | recomputed at $0.05/$0.00/$0.15 | diff |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 20,181,063 | 19,741,440 | **97.82%** | 77,743 | `$0.03364260` | `$0.03364260` | `$0.0` |

Without cache the same tokens would list at `$1.02071460`; the cache cut that to `$0.03364260`, saving **`$0.98707200` (96.7%)**.

Check any DeepSeek agent yourself:

```sh
jq '{model_served,tok_in,tok_cached,tok_out,cache_hit_pct,cost_usd,cost_basis}' \
  .nib/agents/<name>/meta.json
# live prices from /v1/models and exact recompute (exit 0 only if diff <= 1e-12):
SAIL_API_KEY=... python3 examples/usage-meter/verify.py .nib/agents/<name>/meta.json
# or offline with explicit flex prices:
python3 examples/usage-meter/verify.py .nib/agents/<name>/meta.json \
  --input 0.05 --cached 0 --output 0.15
```

## Receipt 3: the invoice, not an estimate

A page that labels a budget-rate estimate as "spend" overstates the bill. On 2026-12-15 our budget-rate estimate was 40% above Sail's bill for the day (`$13.05` against `$9.30`) and 54% above it for the month to date (`$56.70` against `$36.93`); in the picture below, two days later, it was 11% above. The dashboard now shows both, invoice first:

![Sail invoice $7.17 beside a $7.93 budget-rate estimate, with active vCPU-h, RAM GB-h, disk GB-h and running/sleeping boxes](../assets/usage-meter-cards.png)

*Live Usage page, 2026-12-17 9:24 PM PT: Sail's billed cost (`cost_usd_nanos`) is $7.17; the budget-rate estimate at the owner's rates is $7.93.*

## What this does and does not claim

- **Does:** every token and dollar above is recomputed from the provider's own reported usage and live `/v1/models` prices; the formulas and files are shown so you can repeat the check.
- **Does not:** claim savings against a published competitor benchmark. The no-cache figure is the same token counts priced at the uncached input rate. Subscription CLI seats are flat-rate and are tracked as API-equivalent cost, not bills.

See [Pricing & Prompt Caching](pricing-and-caching.md) for the per-provider cache TTL table and list prices.
