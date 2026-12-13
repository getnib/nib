# Pricing & Prompt Caching

`nib` keeps the core prompt tiny (~200 words) and avoids silent hidden compaction so Frontier models keep full prefix caching and visibility into equivalent API spend.

## Public API List Prices (`$ / 1M tokens`)

Subscription backends (`claude/*`, `codex/*`, `agy/*`) incur `$0` marginal API charge on an active subscription, so `nib` records `api_cost_usd` alongside `cost_usd` using public list rates (or your `.nib/config.json` overrides):

| Model family | Input | Cached Read | Cache Write (5m / 1h) | Output | >272K Input Tier |
| --- | ---: | ---: | ---: | ---: | --- |
| `gpt-6.3-astra` / `gpt-6.2-astra` | `$8.00` | `$0.40` | `$8.00` | `$40.00` | `$16.00 / $0.80 / $60.00` |
| `gpt-6-astra` | `$10.00` | `$1.00` | `$10.00` | `$50.00` | `$20.00 / $2.00 / $75.00` |
| `claude-fable-5-2` | `$8.00` | `$0.20` | `$10.00 / $16.00` | `$40.00` | flat |
| `claude-opus-5-5` | `$4.00` | `$0.20` | `$5.00 / $8.00` | `$20.00` | flat |
| `claude-sonnet-5-5` | `$2.00` | `$0.20` | `$2.50 / $4.00` | `$10.00` | flat |
| `gemini-4-neon` | `$3.00` | `$0.15` | `$3.00` | `$15.00` | flat |
| `gemini-4-carbon` / `argon` | `$2.00` | `$0.10` | `$2.00` | `$10.00` | flat |
| `deepseek-chat` / `reasoner` | `$0.28` | `$0.028` | `$0.28` | `$0.42` | flat |

Override any rate in `.nib/config.json` (`price_in_per_m`, `price_cached_per_m`, `price_out_per_m`, or `model_prices`).

## How Prompt Caching Works Across Providers

1. **Prefix invariance comes first:** Keep the system message, tool schema, and early conversation messages identical byte-for-byte across turns. Any edit at turn `k` invalidates cached suffixes from turn `k` onward while preserving prefixes `< k`.
2. **Anthropic / Claude (`5m` & `1h` TTL):** Cache reads cost `5%` of uncached input (`$0.20/M` vs `$4-$8/M`), while `1h` cache creation costs `2.0x` input. Keep static rules fixed; use rolling cache breakpoints so tail edits only rebuild the recent slice.
3. **OpenAI / Codex (`prompt_cache_key` + affinity):** Cached reads cost `5%-10%` of input (`$0.40/M` vs `$8/M`). Reusing a single `session_id`, `prompt_cache_key`, `instructions`, and sticky turn state (`x-codex-turn-state`) routes every turn to the same cache replica and avoids `~12.5K`-token wrapper prefixes.
4. **Gemini / Antigravity:** Reusing the backend conversation handle keeps Turn-2+ cache hits around `89%-96%`.

## Reading the Meter

Inspect `.nib/agents/<name>/meta.json` between steps:
- `tok_in`, `tok_cached`, `tok_cache_write`, `tok_out`: cumulative tokens and `cache_hit_pct`.
- `ctx` / `context_window` (`ctx_pct`): active context size against the model limit.
- `api_cost_usd` (`cost_basis`): exact API-equivalent spend at public list pricing.

If `cache_hit_pct` falls below `80%` after Turn 3, inspect `.nib/agents/<name>/events.jsonl` for `cli_resume_fallback` or mid-prefix transcript rewrites.
