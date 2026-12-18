# Verify a nib meter

`verify.py` reads one or more `.nib/agents/<name>/meta.json` files, takes the
provider-reported token counters, fetches Sail flex prices from
`GET https://api.sailresearch.com/v1/models`, and recomputes `cost_usd`.
It exits 0 only when every DeepSeek row matches to within `1e-12` USD.

```sh
SAIL_API_KEY=... python3 examples/usage-meter/verify.py .nib/agents/worker/meta.json

# offline (explicit USD per 1M tokens, flex on 2026-12-18):
python3 examples/usage-meter/verify.py .nib/agents/worker/meta.json \
  --input 0.05 --cached 0 --output 0.15
```

Example output:

```
.nib/agents/worker/meta.json  deepseek-ai/DeepSeek-V4.1-Flash-1214
  20,181,063 in (19,741,440 cached, 97.82%) / 77,743 out -> reported $0.03364260, recomputed $0.03364260, diff $0.0000000000 OK
  prices: $0.05 input / $0 cached / $0.15 output per 1M
```

Stdlib only. The formula and the two-call cache test are in
[docs/usage-meter.md](../../docs/usage-meter.md).
