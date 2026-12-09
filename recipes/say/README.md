# `say`: Non-agentic Plain-Text Writer (`.nib/bin/say`)

Lets an orchestrator or operator invoke a single-reply plain-text LLM call with **zero tools** (`nib -p --no-tools`) and selected context files, printing a clean update and optionally appending it to a log or status file.

## Install

`nib init` installs `.nib/bin/say` automatically on new workspaces. On an existing workspace:

```sh
cp recipes/say/say .nib/bin/say
chmod +x .nib/bin/say
```

## Usage

```sh
# Emit a 3-line progress update from selected artifacts using a fast writer model
nib say -m claude-sonnet-5-5 \
  -f .nib/agents/main/events.jsonl \
  -f PROGRESS.md \
  -o updates.md \
  "Summarize verified progress and next step in 3 crisp bullet points."

# Direct one-shot CLI usage without .nib/bin/say (zero tools, max 1 turn)
git diff --stat | nib -p --no-tools -m gpt-6.2-astra "Write a plain-text PR summary:"
```

Because `--no-tools` omits `"tools"` on both OpenAI and Anthropic requests and runs ephemerally when `-n` is omitted, an active orchestrator can invoke `nib say` inside `bash` without touching its own `.nib/agents/main/` transcript or lock state.
