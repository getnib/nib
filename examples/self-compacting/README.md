# Self-Compacting Transcript

`nib` stores the model's conversation history as plain JSON at `.nib/agents/<name>/transcript.json` and checks for edits before every turn.

Unlike frameworks that silently summarize or drop older turns at a fixed token threshold, the model itself decides what stays in context.

## How it works

1. The system prompt tells the agent `{transcript}` and explains that any edit to that file becomes the exact prompt sent on the next turn.
2. When the meter (`[turn 14 | ctx 94.2k/128.0k | ...]`) approaches the limit, the model runs a shell command (for example `jq` or Python) to drop stale tool outputs or fold solved substeps into a concise state note.
3. `nib` detects that `transcript.json` changed on disk, logs a `transcript_edited` event in `events.jsonl`, and continues with the trimmed context. If an edit writes invalid JSON, `nib` ignores it and informs the model on the next turn.

## Try it

```sh
nib run -n compact "inspect this repository, write a short architecture summary to SUMMARY.md, and prune bulky command outputs from your transcript if ctx exceeds 20k" max_turns=25
```

Watch the `transcript_edited` events in real time:

```sh
nib tail compact 20
```
