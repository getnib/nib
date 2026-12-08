# Providers

`nib` supports OpenAI-compatible Chat Completions endpoints and native Anthropic `/v1/messages` with zero SDK dependencies.

## Auto-detected environment variables

Set `NIB_MODEL` plus any standard provider key:

```sh
# Anthropic (native /v1/messages)
export ANTHROPIC_API_KEY=sk-ant-...
export NIB_MODEL=claude-sonnet-4-5
nib "summarize src/"

# OpenAI
export OPENAI_API_KEY=sk-...
export NIB_MODEL=gpt-4o
nib "summarize src/"

# OpenRouter
export OPENROUTER_API_KEY=sk-or-...
export NIB_MODEL=anthropic/claude-sonnet-4
nib "summarize src/"

# DeepSeek
export DEEPSEEK_API_KEY=sk-...
export NIB_MODEL=deepseek-chat
nib "summarize src/"

# Gemini (OpenAI-compatible endpoint)
export GEMINI_API_KEY=...
export NIB_MODEL=gemini-2.5-pro
nib "summarize src/"
```

## Local models (Ollama, llama.cpp, vLLM)

```sh
export NIB_API_BASE=http://localhost:11434/v1
export NIB_MODEL=qwen3:8b
nib "write a makefile for this project"
```

## Explicit config (`.nib/config.json` or `~/.config/nib/config.json`)

```json
{
  "model": "claude-sonnet-4-5",
  "api_base": "https://api.anthropic.com/v1",
  "api_key_env": "ANTHROPIC_API_KEY",
  "api_format": "anthropic",
  "price_in_per_m": 3.0,
  "price_out_per_m": 15.0,
  "max_cost_usd": 5.0
}
```
