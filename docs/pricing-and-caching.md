# Pricing & Prompt Caching

`nib` keeps the core prompt tiny and avoids silent hidden compaction so Frontier models keep full prefix caching and visibility into equivalent API spend.

## Public API List Prices (`$ / 1M tokens`)

> **Note (v0.3.6):** the `claude/*`, `agy/*` and `codex/*` subscription backends were removed from the harness. The rows below remain as pricing bookkeeping for historical transcripts metered under those ids. `glm/*` still routes through the Z.ai API key.

Subscription backends (`claude/*`, `codex/*`, `agy/*`, `glm/*`) incur `$0` marginal API charge on an active subscription (bounded by weekly/5h caps), while `nib` records exact equivalent API spend (`api_cost_usd`) alongside `cost_usd` in `meta.json` using public list rates (or your `.nib/config.json` overrides):

| Model family | Subscription / Backend | Input | Cached Read | Cache Write (5m / 1h) | Output | >272K Input Tier |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| `claude-fable-5-2` | `claude/*` (Claude) | `$8.00` | `$0.20` | `$10.00 / $16.00` | `$40.00` | flat |
| `claude-opus-5-5` | `claude/*` (Claude) | `$4.00` | `$0.20` | `$5.00 / $8.00` | `$20.00` | flat |
| `claude-sonnet-5-5` | `claude/*` (Claude) | `$2.00` | `$0.20` | `$2.50 / $4.00` | `$10.00` | flat |
| `gpt-6.3-astra` / `gpt-6.2-astra` | `codex/*` (OpenAI/ChatGPT) | `$8.00` | `$0.40` | `$8.00` | `$40.00` | `$16.00 / $0.80 / $60.00` |
| `gpt-6-astra` | `codex/*` (OpenAI/ChatGPT) | `$10.00` | `$1.00` | `$10.00` | `$50.00` | `$20.00 / $2.00 / $75.00` |
| `gemini-4-neon` | `agy/*` (Gemini/Antigravity) | `$3.00` | `$0.15` | `$3.00` | `$15.00` | flat |
| `gemini-4-carbon` / `argon` | `agy/*` (Gemini/Antigravity) | `$2.00` | `$0.10` | `$2.00` | `$10.00` | flat |
| `glm-5.4` / `glm-5.3-flash` | `glm/*` (Z.ai/GLM) | `$0.50` | `$0.05` | `$0.50` | `$2.00` | flat |
| `deepseek-chat` / `reasoner` | `deepseek` | `$0.28` | `$0.028` | `$0.28` | `$0.42` | flat |
| `deepseek-ai/DeepSeek-V4.1-Flash-1214` | Sail Research (`flex`) | `$0.05` | `$0.00` | — | `$0.15` | flat |

Override any rate in `.nib/config.json` (`price_in_per_m`, `price_cached_per_m`, `price_out_per_m`, or `model_prices`).

For Sail Research (`sail_flex`), prices are read live from `GET /v1/models` every hour instead of hard-coded; on 2026-12-18 the flex tier was `$0.05` input, `$0.00` cached input and `$0.15` output per 1M. See [The Usage Meter](usage-meter.md) for a cache-hit proof with real token counts.

## Prompt Cache TTL & How It Works

| Provider / Backend | Cache TTL | Cached Read Cost | Cache Write Surcharge | Affinity & Prefix Behavior |
| --- | --- | --- | --- | --- |
| **Claude (`claude/*`)** | `1 hour` (sliding, resets on hit) | `5%` of input (`95%` off) | `2.0x` (1h) | Exact prefix match; rolling cache breakpoints protect earlier turns when editing tail turns |
| **OpenAI / Codex (`codex/*`)** | `1 hour` (up to `24h` extended retention) | `5%–10%` of input | `0` (`1.0x` input) | Byte-identical prefix + persistent `session_id` / `prompt_cache_key` / `x-codex-turn-state` |
| **Gemini / Antigravity (`agy/*`)** | `1 hour` | `5%` of input | `0` (`1.0x` input) | Reusing the backend conversation handle keeps `89%–96%` cache hit rates |
| **GLM (`glm/*`)** | `1 hour` | `10%` of input | `0` (`1.0x` input) | Implicit prefix matching across identical leading messages |
| **DeepSeek (`deepseek`)** | `1 hour` | `10%` of input | `0` (`1.0x` input) | Implicit prefix matching across identical leading messages |

1. **Prefix invariance comes first:** Keep the system message, tool schema, and early conversation messages identical byte-for-byte across turns. Any edit at turn `k` invalidates cached suffixes from turn `k` onward while preserving prefixes `< k`.
2. **Claude (`1h` TTL):** Sliding TTL resets on every hit. Cache reads cost `5%` of uncached input (`$0.20/M` vs `$4–$8/M`), while `1h` cache creation costs `2.0x` input. Keep static rules fixed; rolling cache breakpoints protect earlier turns when editing tail turns.
3. **OpenAI / Codex (`prompt_cache_key` + affinity):** Cached reads cost `5%–10%` of input (`$0.40/M` vs `$8/M`) with `0` write surcharge. Reusing a single `session_id`, `prompt_cache_key`, `instructions`, and sticky turn state (`x-codex-turn-state`) routes every turn to the same cache replica and avoids `~12.5K`-token wrapper prefixes.
4. **Gemini / Antigravity & GLM / DeepSeek:** Cached reads cost `5%`–`10%` of input with `0` write surcharge; reusing the conversation handle / identical leading messages keeps later turns cached. Plan with a `1 hour` prompt cache TTL.

## Compaction & Self-Wake Cache Tradeoff

- **Never mutate static prefix turns unnecessarily:** Editing turn `k` in `transcript.jsonl` invalidates only suffix `>= k`, leaving earlier cached blocks intact.
- **The prompt cache lasts 1 hour.** Memory read again within an hour is free, however long it is: a one-shot self-wake or peer ping that lands within the hour reuses the warm prefix cache.
- **Every cut makes the rest be read as new once.** A wake after more than an hour re-reads the remaining memory as new input tokens once. You decide when to shorten your memory: do not cut in the middle of work; cut once, down to notes and what is still needed, when you rest for more than an hour, when the work changes to something new, or when more than about 300,000 tokens make you slow or forgetful. The per-turn cost line prints `memory N tokens; wake within 1h ~ free; after 1h ~ $X (N x input price)`.

## Reading the Meter

Inspect `.nib/agents/<name>/meta.json` between steps:
- `tok_in`, `tok_cached`, `tok_cache_write`, `tok_out`: cumulative tokens and `cache_hit_pct`.
- `ctx` / `context_window` (`ctx_pct`): active context size against the model limit.
- `api_cost_usd` (`cost_basis`): exact API-equivalent spend at public list pricing.

If `cache_hit_pct` falls below `80%` after Turn 3, inspect `.nib/agents/<name>/events.jsonl` for `cli_resume_fallback` or mid-prefix transcript rewrites.
