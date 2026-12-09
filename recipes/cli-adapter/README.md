# CLI Adapter (`model_cmd`)

Plug any custom transport, local CLI, or signing proxy into `nib` over standard input/output without editing Rust.

When `model_cmd` is set (in `.nib/config.json`, `NIB_MODEL_CMD`, or CLI `model_cmd=...`), `nib` writes an OpenAI Chat Completions JSON request to the command's `stdin` and reads an OpenAI Chat Completions JSON response from its `stdout`.

- Exit `0`: `nib` parses `stdout` as JSON (`choices` + optional `usage`).
- Exit `2`: permanent/auth failure; `nib` stops immediately without retrying.
- Any other non-zero exit code: retried with exponential backoff.

## Usage

Forward to a custom OpenAI-compatible endpoint:

```sh
export NIB_ADAPTER_UPSTREAM="http://localhost:11434/v1/chat/completions"
nib run "check repo status" model=qwen3:8b 'model_cmd=["python3","recipes/cli-adapter/adapter.py"]'
```

Or wrap a local `claude` CLI installation:

```sh
export NIB_ADAPTER_MODE=claude-cli
nib run "fix failing unit tests" model=claude-sonnet-4-5 reasoning_effort=medium \
  'model_cmd=["python3","recipes/cli-adapter/adapter.py"]'
```

Or configure it persistently in `.nib/config.json`:

```json
{
  "model": "claude-sonnet-4-5",
  "reasoning_effort": "medium",
  "model_cmd": ["python3", "recipes/cli-adapter/adapter.py"]
}
```
