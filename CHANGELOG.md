# Changelog

## [Unreleased]

## v0.3.26 (2026-12-25)

- **Security: a project's own settings count only after you have said yes once.** A cloned or unpacked project can bring settings that start programs or name the server and key of a conversation; every version before this one used them without asking. nib now shows them and asks, each setting once. Without a terminal it stops and names `nib trust FOLDER` (`--yes` in a script); wakes wait for the answer, and so do messages to agents this version has made here (a message to an older agent is refused and has to be sent again). **Changed behaviour:** containers and services that bring their own `config.json` set `NIB_TRUST_PROJECT=1`. See [docs/CLI.md](docs/CLI.md#nib-trust-settings-a-project-brings-with-it).
- **A conversation goes only to a server you have named for its agent.** nib used to work out the server anew at every start. When `NIB_API_BASE`, a provider key or a line in `config.json` was missing, the whole conversation of an agent on a local or other server went to api.openai.com or to the provider whose key was in the shell. Now each agent keeps its server in `server.json`; only `api_base=URL`, the very config file it came from or, for the unnamed agent, `NIB_API_BASE` moves it, never a key, a model name or `-m`. **Changed behaviour:** an agent of an older nib whose server nobody names is not started; nib says where the conversation would have gone and how to name the right server (agents on Sail go on as before).
- **Every other refusal keeps the message** of an agent with a conversation, also "no model set" and for the unnamed agent, and says in one line to copy what settles it. A `config.json` that cannot be read stops the agent, with file and line; before, nib went on without its server and limits. `nib wake -n NAME --start` shows where the next start of an agent leads, without sending or changing anything (#26).
- **A model without its key names the key** (`claude-sonnet-5-5` needs `ANTHROPIC_API_KEY`) instead of asking api.openai.com or the provider whose key happens to be set (#24).
- **Keys and redirects:** the `NIB_API_KEY` beside `NIB_API_BASE` goes to that server only, `SAIL_API_KEY` goes to Sail only, redirects of a model server are not followed, a server named in `config.json` is no longer passed over because a provider key is set, a model of a server in `~/.agents/providers.txt` goes there also without its key, and what an agent starts works with the server from its command line.
- **A full context window no longer drops the order an agent is working on.** Unanswered messages, earlier orders and the last step stay; the full transcript is saved first, and the note tells the agent where. Before, an agent whose window filled up in the middle of an order lost it and could carry out a finished one again (11 of 36 test chats, now 0). An agent whose model has a smaller window than nib assumes shortens its memory instead of failing at every message (#14).
- **Saved transcripts no longer grow without end:** nib keeps the newest five copies per agent (`transcript.pre_cold_<ms>.jsonl`) and deletes older ones. **Changed behaviour:** `memory_copies` sets the number, `0` keeps all; a value that is no whole number, or a `config.json` nib cannot read, deletes nothing (#16).
- **The line about unanswered messages fits exactly one message** when several begin alike: it quotes words that stand in none of the others, or how the message ends.
- **The first hour with nib:** a one-shot run shows that it waits for the model and says when it tries again and why (#21). Ctrl+C during a model call says at once that it was heard (#22). nib says when it uses `~/.nib` for a project below the home folder, because its commands then run in the home folder (#23). The note about the stop rule (`[wake] last stop had neither ...`) is only given to agents with `require_wake_decision`; it used to follow a person's second task (#20).

## v0.3.24 (not released)

- **A message that arrives during a step stands after it:** it used to be filed in front of the step, and the model often took it as dealt with (six messages at once, first step a tool call: 100 of 144 unanswered in 0.3.22, now 0 of 144). One line per batch names the first message still unanswered; a finished order whose answer was cut out of the memory does not count as open. A call is no longer written down twice when a message comes while its command runs, and doubled calls in older transcripts are sent once (#12).
- **Updating nib no longer loses the waiting wakes of agents started by nib 0.3.22 or older** (Linux). While such an old program runs, a link `nib (deleted)` may stand beside `nib`; nib removes it when the last one has ended (#10).

## v0.3.23 (2026-12-23)

- **A waiting agent without a launcher of its own is woken through the start script nib was called by** (`exec -a`), so the script can give it its tokens. Before, the wake started the program file directly (#13).
- **One agent, one home, one model, one turn (2026-12-22 incidents):** a message is only delivered; the shell it comes from no longer decides where a named agent lives, which model it runs on, or that a second one starts.
  - *Home.* `nib -n NAME` finds an agent of `~/.nib` from every folder. Sent from a git worktree with a checked-in `.nib/bin` it used to make a second agent there. A new name goes to `~/.nib` too when that is in use and the folder's own `.nib` never held an agent. An explicit `NIB_STATE_DIR` or `NIB_ROOT` still means a separate set of agents.
  - *Model.* `agents/NAME/start.json` keeps the project, launcher and model settings the agent was created with. Later messages, wakes and the reaper start it with those; without a launcher of its own a wake uses this nib, not the launcher of the process that fires it. **Changed behaviour:** `NIB_MODEL` and the other model variables no longer change an existing named agent; `-m MODEL` (or `/model`) does, and stays. The unnamed agent `main` follows the shell as before.
  - `-m` is recorded with the model's first answer, so a typing error does not stay. It is not used for an agent that is running (nib says so).
  - A config file that does not parse stops the start of an agent whose model comes from config files; the message is kept. Before, the file was left out and another model could answer.
  - The sender's `NIB_API_KEY` is not used for an agent that works with another server.
  - *Agents of an older nib* have no `start.json`. They take the setup, their project's or the sender's, that gives the model they last ran on. When neither does, only a model whose name says where it runs (Sail, OpenCode) is called. For any other the message is kept, a due wake is set again for 45 minutes later, no model is called and nib exits with 1, until their own launcher or `-m` starts them.
  - *Turn.* When nib was killed, its `model_cmd` program went on working beside the next turn. The next start, or the reaper, now ends it first (Linux), and only when the nib that started it is dead.
- **The memory cut after a long rest keeps what others wrote to the agent:** in 42 real memories it lost 84% of the messages an agent had been sent, among them rules still in force; now 11%. The messages stay in shortened form (the newest up to 8,000 characters), also through a second cut, and a line says where to find older ones. nib now cuts above 80,000 tokens instead of 40,000 and keeps about 60,000 instead of 20,000; a screenshot counts as 1,500 tokens, not as its text. `cold_wake_min_tokens` and `cold_wake_compact: false` work as before.
- **A wake is only gone when the agent has really started:** the timer and the reaper used to delete a due wake first and then run the start program. When that failed, refused the name or lost the message, the agent slept on with no wake. A due wake is now tried again after 5, 15 and 45 minutes; then `wake_failed` is recorded (#177).
- **Agents no longer wake themselves every 45 minutes unless asked:** `require_wake_decision` is off by default. **Changed behaviour:** whoever wants the reminder and the 45-minute wake sets `NIB_REQUIRE_WAKE_DECISION=1`. When on, the wake is shown on the screen and not repeated after one that led to no work (#177).
- **An update keeps waiting wakes:** a timer whose nib file was replaced starts the new file. Timers started by 0.3.22 or older still lose their wake at this update (#177).
- **The end of a sender no longer ends the agent's turn:** `timeout`, Ctrl-C, a tool's time limit or a closed terminal ended the turn of the agent a message had just started (711 of 3,565 such runs in our logs). The turn now has a process of its own; the sender still shows its output and waits. `nib -p` is unchanged. **Changed behaviour:** Ctrl-C on `nib -n NAME ...` only ends the waiting; stop the agent with `kill -INT` and its pid from the registry (#187).
- **Limits hold:** a named agent that reaches a `max_turns` that somebody set, `max_cost_usd` or `max_minutes` ends until a message starts it; before, nib started it again after two minutes without the limits. A message that arrives at that moment is answered. The built-in 200 turns are no limit of yours: there the agent pauses and goes on, as before (#186).
- **An agent whose model does not answer tries less often:** after a model error nib started the agent again every two minutes without end (47 restarts and 188 requests in two hours). The pause now doubles up to 30 minutes until the model answers, and the wake stands in the transcript once. A message is tried at once (#188).
- **An agent hears what became of a command that was cut off:** when nib was killed during a bash command, the command went on and the resumed agent started it a second time. The next turn now says whether it still runs (with its pid) and where its output is (#185).
- **An old timer number no longer ends another program:** a message, a new wake or `--fresh` ended the process whose number stood in `wake.json`, also when that number belonged to another program after a restart of the box. Timers end by themselves (#184).
- **`.nib/.gitignore` is written** on first use, as README and SECRETS.md promise: transcripts, settings and the registry stay out of git (#186).
- **An unedited `.nib/AGENTS.md` from an earlier version is renewed,** so upgraded projects no longer give the model old and new rules together. Edited files stay as they are; nib says so once (#189).
- **Setting `agent_code` (off by default, `NIB_AGENT_CODE=1`):** on Sail, an agent gets a fixed code of its own in its first line and cache key, so that agents with the same folder and name in many containers do not all share one server. Meant for comparing versions; it does not make replies faster on average (#181, #190).
- **Documents:** 22 statements in README and `docs/` that were not true are corrected, each checked against the program.
- **Two false statements in the texts for agents:** the memory warning comes at 67%, not 80%, and the price list no longer names the claude, codex and agy backends that were removed in v0.3.6.
- **A message may begin like a setting, an option or a file:** `RESULT=ok, merged`, `- item one` and `@name please look` were taken for a setting, an unknown option or a file, and the message was lost. Settings are written in small letters; one with spaces in it counts only when nib knows its name.
- **A helper left behind by the model program no longer holds nib:** when the program (`model_cmd`) had ended or timed out but something it started kept its output open, nib waited without limit and answered no message. It now goes on when nothing has come for five seconds and logs `model_cmd_left_over`.
- **Long Sail replies are not paid for several times:** a reply that was `in_progress` for 600 seconds was given up and sent again, up to eight times, while the old ones went on and were billed. nib now waits as long as `max_output_tokens` takes at 27 tokens a second (at least 600 seconds; `sail_in_progress_timeout_s` still wins). A stuck or failed reply is sent again once at most (`sail_max_generations`, default 2 in all); the cost line then says `retries 1`, and a stuck one is noted as `sail_abandoned` in `events.jsonl`. Tries before a reply exists stay free and keep the same key. The limit for the queue (`sail_queue_timeout_s`) no longer ends a reply that has started (#182).
- **An emptied `transcript.jsonl` is not a new agent** when `transcript.last_good.jsonl` has messages: it is repaired from there. `--fresh`, `/clear` and removing the file start anew as before (#183).
- **`kill -INT <pid>` and Ctrl-C stop an agent for good:** it saves its state and rests until the next message. Before, it counted as crashed and was resumed a minute later; a plain `kill` still does that. A nib started with `&` in a script now stops on Ctrl-C at that terminal too (#183).
- **A wake that could not be stored is stored later:** a small process tries every ten seconds for up to a day, unless the agent has decided anew (#183).
- **`install.ps1`** tries the new binary before it replaces the old one (#183).
- **Unreachable code removed:** the claude/agy/codex command-line backends were refused since 2026-12-20 and could no longer be reached; their code and tests are gone. No change in behaviour: the model ids are refused with the same message.
- **First start offers only models that work:** the model picker still listed signed-in Claude Code, Antigravity and Codex models first, although nib refuses them since v0.3.6. Pressing Enter saved such a model and every later run failed. They are no longer offered.

## v0.3.22 (2026-12-23)

- **Restart loop:** a message to a stopped or crashed agent whose launcher does not name itself in `NIB_WAKE_BIN` started that launcher again and again (hundreds of processes in seconds) and was never delivered. It is now handed over once (#153). The sender gets the reply and the exit code again, and `--fresh`, `-m`, `-p` and `key=value` reach the agent; before, they were dropped (#159). A launcher that still starts nib 0.3.18 to 0.3.21 can loop: replace every nib binary.
- **Every message is answered once:** a message that arrives while the model writes its last reply is answered in the same run instead of never (#160). Messages that reach a stopped agent at the same moment start one process, not several; it holds `run.lock` in the agent's folder (#163). The agent stops only after a last look at its transcript under `transcript.lock`, and senders check under the same lock.
- **Where these meet:** when a message arrives during the reply to a stop or `before_close` reminder, the answer given before the reminder is delivered with that reply. A message during the last allowed turn (`max_turns`) is answered too, with a new count of turns. A start that takes longer than ten seconds (slow MCP servers) no longer lets a second process in; after five minutes the sender gets an error (#176).
- **Crashed agents come back:** the reaper also resumes an agent whose crash another agent saw first, up to one hour after the crash (#161). On Linux a dead agent no longer counts as running because another program got its process id (#162).
- **Shorter memory without losses:** shortening the transcript keeps messages and edits that arrive during the cut and doubles none (#156). A waiting message survives several failed starts after a late wake; one cut and one saved copy per absence (#157).
- **Rule changes:** a changed system prompt is told again when the message about it left the conversation, `--fresh` starts with the current rules, and alternating versions are named instead of repeated in full (#155).
- **Message text stays out of the process list:** `nib -n NAME --message-file PATH`, `--message-stdin` and `nib wake --reason-file PATH`. nib's own wakes pass a file in the agent's `inbox` (#133, #154). Wrappers and routers that read nib's arguments must know the new options before agents use them.
- **`before_close` reminder:** the answer given before the reminder is delivered, also in the last allowed turn, and a full disk no longer repeats the reminder at every reply (#158).
- **`install.sh`** tries the new binary beside the old one and keeps the old one when the new one cannot run (#152). `docs/TROUBLESHOOTING.md` has steps for upgrade and rollback (#141).
- **Damaged files no longer cost an agent its memory:** one byte that is not UTF-8, or half a last line, in `transcript.jsonl` used to look like an empty transcript. nib now goes on with the readable messages, or with the last good copy when that has more, and keeps the damaged file as `transcript.corrupt-<ms>.jsonl` (#167). The same byte no longer wipes `agents.jsonl`, `meta.json`, the goal, the wake or `config.json` (#170).
- **HTTP 400 keeps new messages:** going back to the last accepted transcript keeps the last reply and every message sent since, also one sent during the refused request (#168).
- **Finish check for one-shot runs (`finish_check`, `NIB_FINISH_CHECK`; `0` = off, the default):** when a one-shot run that used tools wants to end, nib sends the model back this many times. The message repeats the task text and asks for a command per requirement that would show it if the requirement were not met, with the expected outcome taken from the task instead of from the model's own work. It is skipped when less than 5% of `deadline_s` (at least 60 s) is left. Events: `finish_check` (seconds left), and `finish_check` in the `stop` event (turns and seconds used after it). Tests: `finish_check_sends_a_one_shot_run_back_once_with_the_task`, `finish_check_stays_out_of_the_way`.
- **A full disk no longer ends a run:** when a transcript write stopped halfway, nib kept half a line in `transcript.jsonl`, read it back as a broken edit and stopped with "transcript.jsonl does not parse", or went back to an older copy. The half line is now cut off again, the new messages wait, and the next save writes them. Test: `tests/full_disk_transcript.rs`.

## v0.3.21 (2026-12-22)

- **Shorter memory before a late wake:** an agent that comes back after more than an hour used to pay for its whole memory again, because the prompt cache had ended. nib now shortens it before the first paid read, from 40,000 tokens up: the task, the agent's newest notes file and about the last 20,000 tokens stay, and the full transcript is saved first as `transcript.pre_cold_<ms>.jsonl` in the agent folder. The agent is told how long it was away and where the full transcript is. Agents that wake within an hour, one-shot runs and agents with a `model_cmd` are not touched. Settings: `cold_wake_compact` (false turns it off), `cold_wake_min_tokens`.
- **Frozen system message:** the system message is kept per agent in `system_prompt.json`. A rule or skill edit no longer changes the front of the prompt, which made the whole memory be read uncached. The new text is appended once at the end (`system_prompt_changed` names the files) and moves to the front at the next compaction (`system_prompt_adopted`). `freeze_system_prompt: false` turns it off.

## v0.3.20 (2026-12-22)

- **Advisor reminder stays on one line with a long plan (#147):** the `[advise] condition met: ...` reminder line is no longer truncated into its plan (a long plan used to split the reminder over three lines via the cut marker); the plan is flattened and shortened to keep one line.
- **Advisor re-call reminders and the 45-minute stop rule (#146):** `advise.json` conditions written by `advise plan` are kept with the agent and each fires once as a single `[advise] condition met: ...` reminder line prepended to the next turn (never a block, never fails the turn); a stop that had neither a wake line (<=45 min) nor notes gets one `[wake]` line at the next wake. Harness/help text states the stop rule: at every stop choose one — still needed -> next wake-up at most 45 minutes away; not needed -> write short notes and rest without a wake.
- **Self-chosen memory cuts, 1-hour prompt cache, and memory/late-wake cost in the turn cost line (2026-12-23):** The system prompt and `nib --help` / `.nib/AGENTS.md` now say: "You decide when to shorten your memory. Do not cut in the middle of work. Cut once, down to notes and what is still needed: when you rest for more than an hour, when the work changes to something new, or when more than about 300,000 tokens make you slow or forgetful. The prompt cache lasts 1 hour: memory read again within an hour is free, however long it is; every cut makes the rest be read as new once." The context warning now reads as a signal instead of "compact now". The per-turn cost line ends with `memory N tokens; wake within 1h ~ free; after 1h ~ $X (N x input price)`, where `N` is the prompt tokens of the last call and the price is the model's input rate (unknown price -> `$?`). Tests: `test_compact_memory_rule_and_one_hour_cache_text`, `test_cost_line_shows_memory_and_late_wake_cost`, updated `test_turn_cost_record_split_and_cache_verdict`.
- **A crashed agent is never left `running`; a message or due wake restarts it (P0, 2026-12-22):** `kill(pid, 0)`/`/proc` liveness now decides status. A `.nib/agents.jsonl` line (and `meta.json`) with `status: running` whose pid is not alive becomes `status: crashed` (distinct from `running`, `stopped`, `errored`) on every status read — persisted to disk plus one `crashed` event — and the reaper treats a dead pid as crashed even while a `__wake-wait` timer is alive. `nib -n NAME "msg"` for a dead-pid agent starts it instead of queueing into the void; a due/overdue wake fires through the launcher recorded when the agent last ran (`NIB_WAKE_BIN`/`root`/`state_dir` saved in the registry line), so a `model_cmd` agent such as `nib-opus-advisor` restarts via its own wrapper, never plain `nib`. `nib __reap --json` now also reports `crashed`. Tests: `test_crashed_status_on_read_and_page_data_is_distinct`, `test_dead_pid_message_starts_agent`, `test_dead_pid_armed_wake_restarts_via_recorded_launcher`.
- Tests: `advise_condition_first_read_fires_once_and_custom_never`, `advise_no_progress_fires_at_n_and_resets_on_progress`, `advise_progress_ignores_shared_root_and_nib_state`, `advise_before_close_is_not_spent_on_a_nap`, `advise_real_lead_fires_for_each_marker_line`, `advise_plan_rewrite_rearms_conditions`, `wake_rule_soft_check_45m_boundary_and_reminder`, `prompt_carries_wake_rule_and_advise_line`.

## v0.3.18 (2026-12-22)

- **Never create state inside a `.nib` folder; always export `NIB_STATE_DIR` (2026-12-22, shadow-agent incident):** `nib` no longer resolves a project root or state dir inside another `.nib` (`X/.nib/.nib` collapses to `X/.nib`; a cwd or `NIB_ROOT`/`AGENTS_ROOT` under `X/.nib/...` resolves root `X`). Every agent shell and child command now receives `NIB_STATE_DIR` set to the resolved state dir (even the default), so `nib -n` sent from an agent's shell inherits it instead of creating a hidden second set. Tests: `nested_nib_folders_are_never_used_as_root_or_state_dir`, `agent_env_always_exports_state_dir`.
- Tests: `nested_nib_folders_are_never_used_as_root_or_state_dir`, `agent_env_always_exports_state_dir` (ubuntu-latest + windows-latest CI pass on PR #142; 162 unit tests pass).

## v0.3.17 (2026-12-22)

- **Per-turn task heartbeat is a local file write, not a `nib-task` subprocess (#139):** after every agent turn `nib` writes `.nib/agents/<name>/heartbeat` (one line of JSON: `agent`, `turn`, `ts_ms`, `task_id`, `text`) and nothing else — no `nib-task heartbeat --from-harness` child process and no HTTP request to the hub on every step. `task_heartbeat=false` / `NIB_TASK_HEARTBEAT=0` still disables it; `task_heartbeat_bin` is ignored.
- Tests: `task_heartbeat_turn_writes_local_file_without_running_helper`, `task_heartbeat_turn_with_missing_dir_is_a_noop`, `task_heartbeat_turn_can_be_disabled` (ubuntu-latest + windows-latest CI pass on the PR; 160 unit tests pass).

## v0.3.16 (2026-12-22)

- **Sail 1017 / LoRA support:** `flex` default model handling and LoRA adapter fields wired through Sail (#137).
- **Orphan tool-pair repair:** the message sanitizer drops or repairs orphaned `tool_call` / `tool_result` pairs before the model call instead of failing the step (#137).
- Release assets (published 2026-12-22, Release workflow 51157308018): `nib-v0.3.16-x86_64-unknown-linux-gnu.tar.gz`, `nib-v0.3.16-aarch64-unknown-linux-gnu.tar.gz`, `nib-v0.3.16-x86_64-pc-windows-msvc.zip`, `nib-v0.3.16-aarch64-pc-windows-msvc.zip`, `SHA256SUMS.txt`. macOS build (`macos-15-intel` runner) was still queued behind the runner backlog; no macOS asset or Homebrew bottle yet.


- **Control tokens are defused and no longer reported as "context too long":** before a request is sent, text that came from tool output, a user message, an assistant history entry (content, reasoning, tool arguments) or a pasted page is scanned for model control tokens (`<|...|>`, DeepSeek's `<｜...｜>`/`<｜...▁...｜>` forms). Any hit gets a zero-width space (`U+200B`) after the `<`, so the text stays readable but the tokenizer cannot see a control token; text without them is unchanged. Sail errors that mention a control/special token are classified as `invalid_control_token` (not `context_overflow`), are not retried (a retry can never succeed), and carry a one-line `[nib]` hint telling the reader this is not a context-length problem. Tests: `control_tokens_are_defused_before_send`, `sail_request_carries_no_control_tokens`, `control_token_error_is_not_called_context_overflow`.
- **Sail flex supports DeepSeek-V4.1-Flash-1017 and LoRA adapters natively:** `deepseek-ai/DeepSeek-V4.1-Flash-1017` (or `deepseek-1017`, any case) routes to Sail's flex endpoint by default like 1214. LoRA adapters are model ids of the form `<lora>@<base>`, `sail/<lora>@<base>` or `sail/<lora>` (default 1214 base), e.g. `sail/nib-ds1017-i001@deepseek-ai/DeepSeek-V4.1-Flash-1017`; nib sends the base model on `/responses` with `metadata.lora` set to the adapter name or uuid. A LoRA on a non-Sail base stays with its own provider unless prefixed `sail/`. No local proxy needed. Tests: `sail_routes_1017_and_lora_adapters`, `sail_request_sets_lora_metadata_and_1017_model`.
- **Orphan tool call/result pairs are sanitized before every request:** `sanitize_orphan_tool_pairs` drops `tool` results whose call is gone, closes calls with no result, and also cleans Anthropic-style `tool_use`/`tool_result` blocks left in a transcript by an outside editor; a valid history is returned byte-for-byte unchanged so the prompt-cache prefix is untouched. It runs in `request_messages` before canonicalization and on the compacted transcript in `auto_handoff` before it is written to `transcript.jsonl`, so a hand-edited or handoff-cut transcript self-heals instead of needing a manual fix. Tests: `orphan_tool_pairs_are_sanitized_without_touching_valid_history`, `request_messages_drops_orphan_tool_results`.

## v0.3.15

- **Cross-box `nib -n NAME` delivers to the home box instead of refusing, and the override is gone (2026-12-22):** when the owners map (`NIB_OWNERS_FILE`, default `/var/lib/nibtree/owners.json`; also reads the global index's `agents: {name: {box}}` shape) says NAME lives on another box — or a local dir's `meta.json` was stamped by another box — `nib -n NAME <message>` queues one ops-relay request (`op=ping` to the resolved home box in `.nib/ops/outbox`; the relay guard re-checks the global name index) and reports the home box it routed to. It never creates or wakes a local copy. `NIB_ALLOW_CROSS_BOX` is removed (agents used it to make 78 stray duplicates); `NIB_CROSS_BOX_WAIT_S` (default 25s) bounds the wait for the relay result. `nib -i -n NAME` and `nib wake -n NAME` still refuse with a message naming the home box. Integration tests `tests/cli_foreign_owner.rs` (8 pass) + unit tests `cross_box_messages_carry_no_override_env`, `relay_ping_request_writes_ops_outbox_and_wait_relay_result_matches_the_file`.


## v0.3.14

- **Turn cost line (#132):** after every model call the harness appends one line to the last tool result (what the agent sees) and prints it at turn/wake end (`nib: cost $…` in the run log): `cost $0.0062 (0.0017 in, 0.0045 out, 92% cached, history still free: yes)`. Built from the same numbers as the `assistant` event (`in`, `cached`, `out`, `cost_usd`) and written to a new `meta.json` `last_turn` object (`line`, `cost_usd`, `in_usd`, `out_usd`, `in`, `cached`, `cache_write`, `out`, `cache_pct`, `history_free`, `cost_basis`). `history still free: yes` when the prompt cache supplied part of the call's prompt (`cached > 0`), `no` on a first call or cache miss. Input/output dollar split prices output at the model's list output rate (builtin or `model_prices`) and puts the rest of the turn total in input.
- **DeepSeek-V4.1-Flash pricing fixed:** `deepseek-v4.1-flash-*` (1017 and 1214) now uses Sail's flex price list, $0.05 in / $0 cached / $0.15 out per M (was 0.15 / 0.003 / 0.60). Test asserts the price of a known token event for both names.
- **Reaper verified for `running` agents on 0.3.13:** the v0.3.10/v0.3.11 reaper runs on every `nib -n NAME` start, every `nib wake`, and on demand via `nib __reap`; a registry `running` entry with a dead pid and no live `__wake-wait` timer is reaped to `stopped`/`reaped` and a short resume wake is armed (#119, #122; unit tests `test_reaper_reaps_dead_running_agent_and_delivers_overdue_wake`, `test_reaper_resumes_dead_running_turn_with_short_wake`, `test_cmd_task_on_start_reaps_stale_agent_and_delivers_message`, `test_cmd_wake_reaps_stale_agent_on_every_wake_and_cmd_reap_cli`).

## v0.3.13

- **Meter passthrough (#126, #129):** when the session has a meter, `nib` runs `nib-meter` next to `eta`/`scaffold` (`Some("meter") => cmd_external("nib-meter")`), with help lines and unit + integration tests (`meter_passthrough` 3 pass, 149 unit pass).

## v0.3.12

- **Auto-handoff keeps the first user message (task) verbatim (#127):** when a run with no `goal.md` hits the context window, the first user message is no longer dropped; it is kept (capped at `keep_chars/2`, head-only truncation with a pointer) and the full original task is stashed in `handoff.md`. Tails and budgets are sized so the post-handoff transcript stays within `keep_chars`; integration test covers a 14K task on Windows' 32K command-line limit.
- **Docs honesty wording (#124):** "pre-registration" / "Pre-Agreed" renamed to the fixed task list in README, index and BENCHMARKS.

## v0.3.11

- **Reaper resumes dead running turns:** a registry `running` entry with a dead pid and no live `__wake-wait` timer is still reaped to `stopped` / `reason: reaped`, but the reaper now also arms a 60s resume wake (`reason: "reaper: resumed dead running turn"`, `source: reap`) so an agent whose turn died mid-flight continues instead of sitting stopped with no wake. It skips the wake when the caller is starting that agent (`nib -n NAME ...`) or already has a queued `wake.json` (handled by pass 2). `nib __reap --json` adds `resumed`.

## v0.3.10

- **Missed-wake reaper:** a box sleep/crash or kill can leave an agent's registry line and `meta.json` at `status: running` with a dead pid while its `__wake-wait` timer is gone, so wakes are never delivered and the agent shows busy forever. `nib` now reaps these on start (`nib -n NAME ...`) and on every wake call (`nib wake ...`), logging `nib: reaped NAME (...)`: a `running` entry whose pid is dead (zombies count as dead) and that has no live `nib __wake-wait` process for the agent becomes `status: stopped` (nib's idle), `reason: reaped`, `pid: null` in `.nib/agents.jsonl` and `meta.json`, with a `reaped` event in `events.jsonl`. Its queued wake is then delivered: an overdue `wake.json` (`wake_at_ms <= now`) whose timer died is cleared, logged as `wake_fire` (`source: reap`), and fired now as `[self-wake] <reason>`; a future `wake.json` gets a fresh `__wake-wait` timer. `nib __reap [--json]` (alias `nib reap`) runs the same pass on demand (boot / watchdog).

## v0.3.9

- **Built-in AGENTS.md is generic again:** removed the internal org rule sections from `docs/default-agents.md` (the embedded `NIB_AGENTS_MD` prompt). It now contains only the public docs (Primitives, Concepts, API Costs & Prompt Caching), guarded by `test_nib_agents_md_public_safe`.
- **Upgrading from an earlier version:** nib keeps an existing `.nib/AGENTS.md` in your project and does not overwrite it, so delete `.nib/AGENTS.md` once in projects you ran before v0.3.9 and nib regenerates the clean generic one.

## v0.3.8

- **H1: soft `deadline_s`:** config `deadline_s` (also `NIB_DEADLINE_S`; `0` = off default) counts down from process start. The meter line appends `| <N>s left`; `bash` clamps `timeout_s` to the time left minus a reserve (20s after the nudge, else `max(20s, 10% of deadline)`), with a 10s floor, and says the run deadline limited it; at 75% of the deadline one user wrap-up message is delivered: `<N> s left: write deliverables to the required paths now, then verify` (logged as `deadline_wrap_up`). Runner side (nib-orchestration) passes `deadline_s=wall-45` and `max_minutes=0`; `NIB_AUTO_REARM=0` stays the default.

## v0.3.7

- **Docs: Quick start and first-run docs match v0.3.6 (#101, #102):** README, docs/index.html, TROUBLESHOOTING, SECRETS and context-and-swarms now use the working backends (OpenCode Go `opencode-go/deepseek-v4.1-flash`, Sail flex via `SAIL_API_KEY`, API-key providers, local `NIB_API_BASE`) and state that subscription prefixes are refused.
- **First-run message fixed (#103, #104):** the "no model set" error no longer suggests the removed `claude/*`, `agy/*`, `codex/*` prefixes; it lists OpenCode Go and Sail flex first.

## v0.3.6

- **Per-turn task heartbeat primitive (#95):** after every agent turn, `nib` calls `nib-task heartbeat --from-harness` (fire-and-forget, non-blocking) with the agent, chat and latest user-turn text. The helper stamps `last_update_heartbeat` + `last_update = now` on the task the agent is working on (explicit `task_id` in the turn or `NIB_TASK_ID`, else the chat's single in-progress task) and is a no-op when the agent touched no task. Disable with `task_heartbeat=false` / `NIB_TASK_HEARTBEAT=0`.
- **Harness: subscription backends removed (#98):** `claude/*`, `agy/*` and `codex/*` subscription backends are gone from the harness; advisor chats run as their own CLI sessions instead. Model selection now uses the Sail backends (`NIB_SAIL_TIER` etc.).
- **Test stability (#99):** fixed the cross-test `NIB_WAKE_BIN` flake and restored a lost `#[test]` (main CI had been red after #95).

## v0.3.5

- **Slow foreground bash hint:** a `bash` tool call that blocks the turn for 45s or more now appends a `[hint]` line to its result suggesting `background=true` (or a shorter timeout plus a self-wake) for waits/polls. Advisory only. Measured on the box: 64% of tool time is calls >=30s and ~29h of tool time across agents is foreground poll loops (`sleep`/`for i`/`until`/`gh pr checks`).

## v0.3.4

- **Owners-map guard follow-ups (#90):** `nib -i -n NAME` and `nib wake -n NAME` now apply the same cross-box guard as `nib -n NAME`; a local agent dir whose `meta.json` records another box (`box` / `sailbox_id` / `sailbox`) is refused as a copied/stray dir even without an owners map. `meta.json` and `.nib/agents.jsonl` now carry a `box` field stamping the owning box (#92). `NIB_OWNERS_GS` fetches the owners map from a `gs://` URL when the local file is missing (3s timeout, cached to `NIB_OWNERS_FILE`, silent on failure); the map also accepts a top-level `{"owners": {...}}` wrapper and per-entry `{"box": "sb_..."}` / `{"sailbox": "sb_..."}` objects. Under `cargo test` the guard ignores ambient `SAILBOX_ID` / owners-map env so tests stay isolated.

## v0.3.3

- **Cross-box guard for `nib -n NAME` (#86, #87, #85):** `nib -n NAME` no longer silently creates or wakes a stray local copy of an agent owned by another box. It consults the owners map (`NIB_OWNERS_FILE`, default `/var/lib/nibtree/owners.json`) against `SAILBOX_ID`, exits 1 naming the owner box, and creates/delivers nothing; `NIB_ALLOW_CROSS_BOX=1` overrides and no map means the guard is off. Documented in [docs/CLI.md](docs/CLI.md).
- **Sail flex queue waits are visible (#88):** when a model call waits more than 60s in the Sail flex queue, the next turn starts with a `[nib queue]` notice explaining it was a provider-side stall (not a tool or context problem) and that retrying is unnecessary. The meter now carries `queue_wait_s` (most recent single wait over the threshold this run) and `queued_s` (total queued time this run), and each wait is logged as a `queue_wait` event.
- **Default agents follow the box rule:** `.nib` default agent prompts describe one box per CEO plus one autoscaled box per swarm (the owner, Dec 20) instead of one box per agent (#83).
- **Docs:** linked the previously orphaned `AGENTS.md` and `docs/ACTIVATION_REPLAY.md` and added `ops/` to the repo map (#84).

## v0.3.2

- **`nib eta` and `nib scaffold` subcommands:** hand off to the `nib-eta` / `nib-scaffold` helper on `PATH` (exit code passed through; exit `127` with a clear message when the helper is missing), and `nib` preserves the `eta` field in `meta.json` when it rewrites the meter. Documented in [docs/CLI.md](docs/CLI.md).
- **Auto-rearm a wake after an abnormal stop:** a run that ends from `max_turns`, `max_cost_usd`, `max_minutes`, a `model_error` or `context_overflow` with no wake armed now arms one automatically (`auto_rearm_delay_s=120`, `auto_rearm_overflow_s=1800` after `context_overflow`, logged as an `auto_rearm` event) so the agent does not go silent. `auto_rearm=false` / `NIB_AUTO_REARM=0` disables it. Documented in the README settings table and [docs/CLI.md](docs/CLI.md).
- **Spawn retries briefly on `ETXTBSY`:** on Unix, `spawn_grouped` retries up to 5 times (10-50ms backoff) when `exec` fails with "Text file busy", which fixes the flaky `advisor_logs_through_advisor_learn_and_honors_audit_skip` CI test; a new test covers the retry.

## v0.3.1

- **CLI output no longer panics on a closed pipe:** `nib --help | head -3`, `nib --version | head -0`, `nib goal | head`, `nib wake | head` and `nib -p "..." | head` used to print `failed printing to stdout: Broken pipe (os error 32)` and exit 101 when the reader closed early. Help, version, `goal`, `wake` and the final `-p` answer now ignore a closed stdout (new Unix test `tests/cli_closed_stdout.rs`).

## v0.3.0

- **Paired benchmark, same model, dev split (`nib-dev-split-8`, n=8, `DeepSeek-V4.1-Flash-1214` via Sail flex):** `nib 0.3.0` solved **8/8 (score 1.0)** at **$0.0173/task** (480s cap) and **8/8** at **$0.0183/task** (300s cap), vs official `opencode 1.17.12` at **4/8 (score 0.5)** and **$0.0272/task** (300s cap) — same tasks, same model, same verifier. Previous `nib 0.2.14`: 8/8 at $0.0201. Passes and cost were recomputed from the per-task result JSONs by an independent QC pass (KG: `kg/nib/bench/events`). This is a small dev split, not a headline cohort; full Harbor cohorts are in [BENCHMARKS.md](BENCHMARKS.md). **Taken back on 2026-12-23:** the comparison with OpenCode was not fair, see [BENCHMARKS.md](BENCHMARKS.md).
- **Fully safe Rust (`#![forbid(unsafe_code)]`):** removed every `unsafe` block and raw `libc`/`kernel32` call from `src/`. Ctrl-C now uses `ctrlc` (SIGINT on Unix, console `CTRL_C_EVENT` on Windows); pid checks, signals, process-group kills, `fstat` and output `dup2` use `rustix` on Unix; transcript/registry locks use `fs4` (flock / `LockFileEx`); Windows process groups and Job Objects use `command-group`; Windows liveness checks use `process_alive`; wake-timer termination on Windows uses `taskkill`. Behaviour is unchanged (Ctrl-C cancels the active turn, Windows child-process Job Object cleanup and timeout/cancel kills, FIFO output redirect, wake timer cancellation). CI fails on any `unsafe` token in `src/` and the compiler enforces `forbid(unsafe_code)`.
- **Public face & release packaging:** README leads with the demo GIF and one link row (website, walkthrough, docs, CLI reference, benchmarks, verified results, knowledge graph, changelog); landing page fixes stale "ten primitives" copy and links the walkthrough and trace pages; trace/walkthrough links to removed examples point to the `v0.2.1` tag. Linux release binaries are built on Ubuntu 22.04 (glibc 2.35+, runs on Debian 12) instead of Ubuntu 24.04; Windows arm64 (`aarch64-pc-windows-msvc`) binaries are published and `install.ps1` picks x86_64 or arm64 from `PROCESSOR_ARCHITECTURE`; `install.sh` fails clearly when a downloaded binary cannot run on the host.
- **Examples:** `examples/kg/watch.py` maps new git commits to components (plus transitive `depends_on` dependents) and writes idempotent `run` events; `examples/skills/bug-hunting/SKILL.md` drives the five-stage target → detect → validate → reproduce → patch loop with `examples/kg/kg.py`.
- **Goal-met detection:** when a chat has an active goal and its final reply has `<!-- GOAL_COMPLETE -->` on a line of its own, nib marks the goal `done`; `<!-- GOAL_CANCELLED -->` clears it. A goal file with the line `<!-- nib:ongoing -->` (an ongoing north star) is never closed by a marker. Paused or done goals are left alone. The system prompt tells the agent about both markers, and each change is logged as a `goal_marker` event.

## v0.2.15

- **Prune: Codex WebSocket transport removed** (`src/ws.rs`, `codex_ws` / `NIB_CODEX_WS`). `codex/*` uses the HTTP SSE path it already fell back to. Extra-CA support (`NIB_CA_FILE` / `SSL_CERT_FILE`) moved to `src/tls.rs`. Harness code (non-test lines) goes from 16,616 to 15,330 (all source incl. tests: 26,721 to 24,810).
- **Meter timing:** `meta.json` gains `time_active_ms`, `time_model_ms`, `time_queue_ms` (Sail flex queue), `time_tool_ms` and `turns_n`, cumulative across runs, so readers stop parsing `events.jsonl`.
- **Registry: a peer ping no longer reparents a stopped agent.** A reloaded agent keeps the `parent` recorded in its `meta.json`; edit that field to reparent it.
- **Docs:** `docs/PRIMITIVES.md` (the minimal primitives, status, code location, prune queue, meter timing gap), `docs/CONCEPTS.md` (every concept mapped to primitives, including autoresearch, knowledge base, nightly dream, floors, lanes), `docs/README.md` index and a root `AGENTS.md` that links them.
- **`advisor` tool:** a driver asks a configured advisor seat (Claude/Codex/Antigravity/GLM/OpenCode Go bridge) about a decision after writing its own proposal. It runs within a per-chat budget, is metered at the API-equivalent price, and logs through `advisor_learn.py ask` with adaptive audit sampling.

## v0.2.14

- **Sail:** tool-call arguments in old transcripts that are not valid JSON are wrapped as `{"raw_arguments": ...}`, so Sail stops rejecting them with HTTP 400. Requests also keep only the newest 6 images (`sail_max_images`); older ones become a short text note. Both were found resuming the migrated CEO chats.

## v0.2.13

- **Native Sail Research flex provider:** `deepseek-ai/DeepSeek-V4.1-Flash-1214` (and any `sail/<model>`) now calls Sail directly: background `/v1/responses` on `service_tier: "flex"`, polled with backoff, tool calls and DeepSeek reasoning replayed as Responses items in stable prefix order with a per-chat `prompt_cache_key`, cached tokens reported, exact cost from Sail `/v1/models` flex prices written to the chat meter (`cost_basis: "sail_flex"`), and Sail-only retries with idempotency keys. No router needed.

## v0.2.8

- **Model-neutral transcript routing & per-model cost logging:**
  - Added canonical edge sanitization (`canonicalize_transcript`, OpenAI/Anthropic provider-field stripping, deterministic tool-call ID normalization, and Windows separator awareness) so copied `.nib/agents/<name>/transcript.json` histories resume seamlessly across different models and providers without new subcommands.
  - Added automatic `parent_chat` lineage tracking in `meta.json` when resuming a transcript copied from another agent folder, plus dynamic per-model token and USD cost breakdowns (`by_model`, `usage.cost_usd` accumulation across model switches).
  - Added interactive CLI parity tests covering in-session `/model` switching, copy-chat cost rollups, `/msg`, `/goal`, `/clear`, and `/ls`/`/skills`.
- **Tool-boundary & CI reliability:**
  - Isolated `agy/*` subscription CLI subprocess calls via an ephemeral toolless relay agent and `--settings` deny rules so host-native tools cannot bypass `nib`'s single `bash` tool boundary.
  - Aligned GitHub Actions macOS CI (`macos-15-intel`) with the release workflow and refreshed `v0.2.8` footprint metrics (`5,607` core LOC / `7,805` total LOC, `2.69 MB`, `2.43 ms`, `39/39` tests).

## v0.2.7

- **Built-in CLI subscriptions, `nib setup`, &amp; `nib models`:**
  - Added signed-in CLI routing for `claude/*` (Claude Code), `agy/*` (Antigravity stream-json), and `codex/*` (OpenAI Codex) while stripping paid API keys (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `OPENAI_API_KEY`, etc.) so subscriptions never fall back to pay-per-token API charges.
  - Added `nib setup [--non-interactive] [--local|--global] [MODEL]`, `nib models [--json]`, first-run auto-detection on unconfigured interactive terminals, two-keystroke `/model` quick-switching, model-aware multi-key provider routing, and Dec 2026 frontier model defaults (`claude-opus-5-5`, `claude-sonnet-5-5`, `gpt-6.2-astra`, `gpt-6.2-sol`, `gemini-4-carbon`, `gemini-4-neon`, `glm-5.4`).
- **Agent Client Protocol (`nib acp`):** implemented JSON-RPC 2.0 stdio server (`initialize`, `authenticate`, `session/new`, `session/load`, `session/set_model`, `session/set_config_option`, `session/prompt`, `session/cancel`) with per-session `Agent.work_dir` isolation for **bb**, **Conductor**, **Zed**, and **JetBrains**, keeping `bash` as the sole model tool.
- **Per-agent model selection, locked concurrent `transcript.json` editing, and `--no-tools` / `nib say`:**
  - Verified detached `nib run -d -n NAME -m MODEL` overrides only the named worker's model without mutating `.nib/config.json` or the parent agent's model.
  - Added cross-platform advisory locking (`transcript.lock` via `flock` on Unix and `LockFileEx` on Windows), concurrent external-edit reconciliation inside `Agent::save()` so in-flight model turns never clobber concurrent peer edits, and atomic `nib edit <NAME> <show|@file|-|--cmd CMD|append ROLE TEXT|compact [KEEP]>` subcommands.
  - Added `--no-tools` / `no_tools=true` (omits `"tools"` on OpenAI and Anthropic wire requests, skips `bash`, defaults `max_turns=1`, runs ephemerally without touching `main/transcript.json` when `-n` is omitted) and shipped `.nib/bin/say` + `recipes/say/` for non-agentic plain-text updates.
- **Global config preservation across `nib init`, SSE reasoning progress, &amp; Obsidian docs:** customized keys in `~/.config/nib/config.json` are no longer overwritten by untouched `nib init` blank keys; `ThinkingIndicator` surfaces live SSE reasoning progress; refreshed `README.md`, `docs/`, and brand assets (`5,201` core LOC / `7,017` total LOC, `2.63 MB`, `2.24 ms`).

## v0.2.6

- **`nib init` workspace isolation:** `nib init` now targets the current working directory unless `NIB_ROOT` is set, preventing ancestor `.nib/` directories from hijacking initialization in nested folders or temp containers.
- **Bug-bounty & security-skills parity:** synced `critical-hunt-fork-poc`, `differential-fuzz-and-invariants`, and `patch-and-regression-proof` into `plugins/bug-bounty/` (`15` skills installed cleanly alongside `skills/`), matching `getnib/security-skills`, and updated `v0.2.6` footprint & benchmark metrics.

## v0.2.5

- **Standalone `/goal` autonomy (`nib goal` & `/goal`):** persisted state in `.nib/agents/<name>/goal.json` with `status`, `pause`, `resume`, `clear`, `--max-tokens <N>` budget caps (`budgetLimited`), `goal_max_passes` (default `20`), and multi-pass continuation until `<!-- GOAL_COMPLETE -->` or `<!-- GOAL_CANCELLED -->` (with `Ctrl+C` cleanly saving `"paused"`).
- **CLI & REPL ergonomics:** added `-m`/`--model`, `--fresh`, `-` / `@-` (and piped `nib -p`) stdin goal support, fixed `key=value` override parsing before positional goals, added `-p`/`--print`, `!<cmd>` shell escapes, `\` multiline continuation, interactive session resume banner, and interactive retry-backoff notices.
- **Default `bash` timeout visibility & config precedence:** surfaced default `timeout_s` (`120s`, max `3600s`) in both the system prompt and OpenAI/Anthropic `bash` tool schemas, and fixed `load_config_env` so `NIB_*` environment variables and `~/.config/nib/config.json` are not wiped by empty `.nib/config.json` fields from `nib init`.
- **Bug-bounty skills & CI reliability:** added `bounty-packet-and-demo-video` plus anti-stub / authentic caller validation rules in `prove-before-claim` and `critical-hunt-fork-poc`, updated `ci.yml` macOS builds to `macos-15-intel` with `Swatinem/rust-cache@v2`, and refreshed `v0.2.5` footprint/benchmark tables.

## v0.2.4

- **Interactive CLI (`nib` / `nib -i`):** enters a persistent multi-turn REPL in a TTY (or with `-i` / `--interactive`), live-streams assistant text over OpenAI & Anthropic SSE, previews compact `bash` output (`│ ...`), renders a live status bar (`model · turn · ctx · tok · $cost`), handles `Ctrl+C` (`SIGINT` / Windows `SetConsoleCtrlHandler`) to abort the active turn without exiting the session, and supports `/help`, `/skills`, `/ls`, `/diff`, `/compact`, `/cost`, `/model`, `/msg`, `/clear`, and `/exit`. Replaced `assets/demo.gif` & `docs/demo.gif` with a real live interactive CLI capture.
- **Provider & adapter ergonomics (`model_cmd`, caching, Z.AI):** added `model_cmd` / `$NIB_MODEL_CMD` stdio pipe adapters (`recipes/cli-adapter/`), Anthropic prompt-caching breakpoints (`prompt_cache=true`) + cached-token billing (`tok_cached`), `ZAI_API_KEY` + `NIB_API_FORMAT`, `reasoning_effort` forwarding, `200k` context / `16k` max output defaults, `max_turns=0` unlimited mode, `Retry-After` handling on 429s, empty-`tool_calls` cleanup in `repair_pairs`, `(ok, no output)` clarity on empty `bash` stdout/stderr, and counter restoration on session resume.
- **Bug-bounty swarm plugin (`plugins/bug-bounty/`):** added 11 bash-only security & verification skills with `plugins/bug-bounty/install.sh` and updated [README](README.md) & [website](docs/index.html) benchmarks.
- **Skills:** `.nib/skills/NAME/SKILL.md` (then `~/.config/nib/skills/`). One line per skill in the first message; the agent reads the file itself. `nib skills` lists them, `skills=off` disables. Starter skills in `skills/`. Cross-platform `USERPROFILE` home lookup and slash-normalized skill tests verified on Linux, macOS, and Windows.

## v0.2.3

- **Native Windows support (`#2`, `#5`):** zero extra crates via raw `kernel32` Job Objects (`AssignProcessToJobObject`, `TerminateJobObject`), `OpenProcess`/`GetExitCodeProcess`/`TerminateProcess`, `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`, `bash -c` -> `cmd /D /S /C` + `.raw_arg` quoting fallback, `.exe`/`.cmd`/`.bat` `.nib/bin/` dispatch, `USERPROFILE` config fallback, and 3-OS CI matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`).
- **Windows distribution:** added `x86_64-pc-windows-msvc.zip` + checksum to `.github/workflows/release.yml`, SHA256-verified `install.ps1` PowerShell installer, `getnib/scoop-bucket`, and refreshed `README.md` + `docs/index.html`.
- **Context auto-elision & compaction benchmark (`#4`):** built-in 75%-window stale tool output elision (`elide_old`) plus reproducible `bench/compaction.py` (`baseline` vs `auto-elide-75pct` `-19.4%` vs `model-edited` `-72.6%` tokens across 3 tasks in `$0` `--mode mock` + `--mode live`).
- **Live swarm monitor (`#3`):** added zero-dependency `recipes/watch/` Python 3 live terminal monitor (`watch.py`).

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
