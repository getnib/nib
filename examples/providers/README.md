# Providers & Subscriptions

`nib` auto-detects signed-in subscription CLIs (`claude`, `agy`, `codex`), OpenAI-compatible Chat Completions endpoints, native Anthropic `/v1/messages` (with prompt caching enabled by default), local Ollama, and custom `model_cmd` stdin/stdout adapters with zero SDK dependencies.

Run `nib setup` to detect everything ready on your machine and pick a default in two keystrokes, or `nib models` to inspect available providers.

## Signed-in subscription CLIs

When using a subscription prefix (`claude/*`, `agy/*`, `codex/*`), `nib` removes paid API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`) from the child CLI environment so requests bill strictly to your signed-in subscription:

```sh
# Claude Code (Pro / Max subscription via `claude auth`)
nib -m claude/claude-opus-5-5 "find why the tests fail and fix them"

# Antigravity CLI (Gemini 4 Carbon / Neon or Claude 5.5)
nib -m agy/gemini-4-carbon "audit src/ and add missing edge-case tests"

# OpenAI Codex CLI (ChatGPT subscription via `codex login`)
nib -m codex/gpt-6.2-astra "refactor parser and run cargo test"
```

## Auto-detected API key environment variables

Set `NIB_MODEL` plus any standard provider key:

```sh
# OpenRouter
export OPENROUTER_API_KEY=sk-or-...
export NIB_MODEL=anthropic/claude-opus-5-5
nib "summarize src/"

# Anthropic (native /v1/messages with ephemeral prompt caching)
export ANTHROPIC_API_KEY=sk-ant-...
export NIB_MODEL=claude-sonnet-5-5
nib "summarize src/"

# OpenAI (with optional reasoning_effort)
export OPENAI_API_KEY=sk-...
export NIB_MODEL=gpt-6.2-astra
nib run "summarize src/" reasoning_effort=medium

# DeepSeek
export DEEPSEEK_API_KEY=sk-...
export NIB_MODEL=deepseek-chat
nib "summarize src/"

# Gemini (OpenAI-compatible endpoint)
export GEMINI_API_KEY=...
export NIB_MODEL=gemini-4-carbon
nib "summarize src/"

# Z.ai Coding Plan
export ZAI_API_KEY=...
export NIB_MODEL=glm-5.4
nib "summarize src/"
```

## Local models (Ollama, llama.cpp, vLLM)

```sh
export NIB_API_BASE=http://127.0.0.1:11434/v1
export NIB_MODEL=qwen3:8b
nib "write a makefile for this project"
```

## Explicit config (`.nib/config.json` or `~/.config/nib/config.json`)

```json
{
  "model": "claude-sonnet-5-5",
  "api_base": "https://api.anthropic.com/v1",
  "api_key_env": "ANTHROPIC_API_KEY",
  "api_format": "anthropic",
  "prompt_cache": true,
  "price_in_per_m": 3.0,
  "price_out_per_m": 15.0,
  "max_cost_usd": 5.0
}
```

## Custom stdio adapter (`model_cmd`)

Pipe OpenAI-format requests to any external command instead of HTTP:

```json
{
  "model": "claude-sonnet-5-5",
  "reasoning_effort": "medium",
  "model_cmd": ["python3", "recipes/cli-adapter/adapter.py"]
}
```

See [`recipes/cli-adapter/`](../../recipes/cli-adapter/README.md) for a working example.
