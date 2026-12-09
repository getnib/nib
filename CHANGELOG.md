# Changelog

## Unreleased

- **Skills:** `.nib/skills/NAME/SKILL.md` (then `~/.config/nib/skills/`). One line per skill in the first message; the agent reads the file itself. `nib skills` lists them, `skills=off` disables. Starter skills in `skills/`.

## v0.2.2

- **Interrupted tool-call recovery (`repair_pairs`):** closes dangling `tool_calls` IDs and drops orphaned `tool` results before every model request so resumed runs do not fail with provider HTTP 400 errors.
- **Repeat-command loop guard:** appends a nudge to the tool result starting on the 4th consecutive identical shell command so stuck loops break early.
- **Startup benchmark & packaging:** added `bench/compare.sh` (cold start and RSS comparison across `nib`, `/bin/sh`, `python3`, and `node`), `flake.nix` for `nix run github:getnib/nib`, and architecture notes at `docs/walkthrough.html`.

## v0.2.1

- **Synchronous `transcript.json` self-editing fix:** save the in-flight `assistant` message before executing `bash` and reload any changes immediately after `bash` completes (preserving pairing with the current turn's `tool` result), so models compacting `transcript.json` inside a `bash` tool call take effect on the very next turn and emit `transcript_edited`.
- **Drop-in `.nib/bin/` recipes:** added `recipes/` covering parallel git-worktree isolation (`recipes/git-worktree/`), per-agent `--network none` Docker sandboxes (`recipes/docker-per-agent/`), swarm spend/event boards (`recipes/swarm-board/`), and autonomous experiment loops (`recipes/autoresearch-loop/`).
- **Reproducible trace harness & viewer:** added zero-API-key `examples/recorded-trace/reproduce.py` and interactive viewer at `docs/trace.html`.

## v0.2.0

- **Zero-config provider auto-detection:** automatically selects endpoint and wire format when `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, or `GEMINI_API_KEY` is exported alongside `NIB_MODEL`.
- **Native Anthropic Messages API:** speaks `/v1/messages` (`x-api-key` + `anthropic-version: 2023-06-01`) out of the box, including tool calls, parallel `tool_result` merging, `max_tokens` continuation, and system prompt extraction.
- **Test suite:** added unit and mock-HTTP integration tests covering config resolution, Anthropic/OpenAI loops, retries, inbox delivery, transcript editing, and scaffold preservation.
- **Distribution:** added `install.sh`, cross-platform GitHub Release binaries (Linux/macOS x86_64 & arm64) with `SHA256SUMS.txt`, reproducible `bench/footprint.sh`, examples, and documentation site.

## v0.1.0

- Initial minimal Rust agent loop with single `bash` tool, editable `transcript.json`, live meter, editable `.nib/bin/` multi-agent scaffold, output-limit continuation, text tool-call recovery, and 429/empty-reply resilience.
