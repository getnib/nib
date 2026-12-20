# Secrets and security model

`nib` is a small harness, not a sandbox. It runs model-issued shell commands with
your user permissions, keeps state in plain files, and asks for no confirmation.
This page describes what that means for secrets, what `nib` writes to disk, and
a small per-lane key pattern for giving agents least-privilege credentials.

## Threat model

- **The model has your shell.** Every `bash` call runs as your user with the same
  filesystem, network and process access you have. A prompt injection, a
  compromised dependency or a bad skill can do anything your shell can do.
- **No approval prompt.** `nib` does not pause before running a command. Use
  `max_turns`, `max_cost_usd`, `max_minutes` and a container/VM boundary when a
  task is unattended or works on untrusted code.
- **Child agents share the machine.** Spawned agents (`nib -n ...`) run under the
  same account; they can read and write `.nib/` and every file you can.
- **Plain files are readable.** Anything the model sees can end up in
  `transcript.jsonl`, `events.jsonl`, `out/` logs or `meta.json`. Treat `.nib/`
  as sensitive as the most sensitive text you paste into a session.

`nib` does not implement an operating-system sandbox, an approval gate or a
secret vault. Those are provided by the environment you run it in.

## What `nib` stores on disk

Default location: `$NIB_STATE_DIR` or `<root>/.nib/`.

| Path | Contents |
| --- | --- |
| `agents/<name>/transcript.jsonl` | Full conversation: prompts, replies, tool calls and tool output |
| `agents/<name>/events.jsonl` | Meter, tool and transcript-edit events |
| `agents/<name>/meta.json` | Status, tokens, context use, cost, goal and wake fields |
| `agents/<name>/out/` | Full output of commands truncated in the transcript |
| `agents/<name>/inbox/` | Plain folder other agents can read and write |
| `agents.jsonl` | Registry: one line per agent |
| `config.json` | Settings (model, provider, budgets, etc.) |

Practical rules:

1. Keep `.nib/` out of git. `.nib/.gitignore` already ignores `agents/`,
   `agents.jsonl`, `config.json`, `prompt.md` and `*.log`, but the directory itself
   is still plain text on disk.
2. Run `nib` as an unprivileged user and `chmod 700 .nib` when other accounts use
   the machine.
3. Do not put secrets in `AGENTS.md`, skills, prompts, commit messages or shell
   command arguments. They get copied into transcripts and process listings.
4. Check `git status` before committing; add `.nib/` to your own `.gitignore` if
   the generated one is not in use.

## Model credentials

`nib` reads model credentials from the signed-in provider CLI or from the
environment. It does not write model API keys into the `.nib/` state files.

- OpenCode Go (`opencode-go/*`) uses the signed-in `opencode` store
  (`~/.local/share/opencode/opencode.db` / `auth.json`) or `OPENCODE_API_KEY`.
  When you pick it, `nib` strips the conflicting API-key environment variables
  so an exported key does not silently switch you to paid API billing.
  (Claude Code, Codex and Antigravity subscription prefixes `claude/*`,
  `agy/*`, `codex/*` were removed in v0.3.6 and are refused; those CLIs run
  as their own sessions, outside `nib`'s model loop.)
- API providers read the named environment variable (`ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `GEMINI_API_KEY`,
  `ZAI_API_KEY`, `SAIL_API_KEY`, or `api_key_env` in settings). `api_key_env`
  stores the *name* of the variable, not the key itself.
- Prefer a secret manager or your shell's private environment over putting a key
  directly in `.nib/config.json`. If you must use config, keep it mode `600`,
  never commit it, and rotate after sharing a machine.
- A custom `model_cmd` / `NIB_MODEL_CMD` receives the request on stdin; it is a
  local bridge, not a place to pass keys on the command line.

## Per-lane keys quickstart

A **lane** is one long-running line of work with its own agent and meter (see
[CONCEPTS.md](CONCEPTS.md)). A useful convention is one age key per lane, with
only that lane's encrypted records present in its workspace. `nib` does not
require this; it is ordinary files and the `bash` tool.

[`age`](https://age-encryption.org) is a small file-encryption tool. Install it
with your package manager (`apt install age`, `brew install age`, ...). The
example reader is in [`examples/lane-keys/secret-get`](../examples/lane-keys/secret-get).

### 1. Create one lane key

```sh
mkdir -p ~/.config/lane-secrets/records
chmod 700 ~/.config/lane-secrets
age-keygen -o ~/.config/lane-secrets/lane.key
chmod 600 ~/.config/lane-secrets/lane.key
recipient="$(age-keygen -y ~/.config/lane-secrets/lane.key)"   # public recipient
```

Give each lane its own key and its own encrypted record directory. Store the
private `lane.key` in your password manager or secret server, not in the repo.
The public recipient is safe to share.

### 2. Add a record

Encrypt from a pipe or a secret manager so the value never appears in shell
history or `ps`:

```sh
# Replace with your secret source; the value is read from stdin.
your-secret-source |
  age -r "$recipient" -o ~/.config/lane-secrets/records/github-token.age
```

Commit only `*.age` files:

```sh
git add records/github-token.age
git commit -m "Add encrypted github-token for lane payments"
```

Record names are names only: `github-token`, `hf-token`, `model-api-key`. Never
commit a plaintext value or a private key.

### 3. Read through a pipe only

The example reader refuses to print to a terminal and checks the key file mode:

```sh
chmod 700 examples/lane-keys/secret-get       # or copy it onto PATH
export LANE_KEY="$HOME/.config/lane-secrets/lane.key"
export LANE_SECRETS="$HOME/.config/lane-secrets/records"

examples/lane-keys/secret-get github-token | wc -c     # smoke test: >0 bytes, no value shown
examples/lane-keys/secret-get github-token | gh auth login --with-token
```

For an agent, put only the pipe command in its lane instructions (for example a
skill or `AGENTS.md`), never the plaintext. A lane that should not have a record
does not get its `.age` file, a recipient and a separate records directory.

### 4. Rotate and revoke

- **Rotate:** encrypt the new value with the same recipient and replace the
  `.age` file in a new commit.
- **Revoke a lane:** delete that lane's key and tell the lane to stop; re-encrypt
  any records it could read for the remaining recipients. Age has no per-file
  revocation list, so a leaked key must be treated as able to read old ciphertext.
- **Least privilege:** when a provider supports scoped tokens (fine-grained
  tokens, per-project keys, per-agent service accounts), issue one per lane
  instead of sharing one broad token.

The reader buffers the decrypted value until `age` has authenticated the final
chunk and only writes it to a pipe. It is an example: review it before relying on
it, and never log its stdout.

## Network egress and TLS

`nib` itself only talks to the model endpoint you configure. The `bash` tool can
make arbitrary network requests unless your environment limits it. For untrusted
prompts or repositories:

- Run the whole `nib` process in a container or VM, or wrap every command with
  the `shell` setting (for example `["docker", "exec", "-i", "sandbox", ...]`).
- Apply your container/network policy at that boundary. An allow-list of model
  and package hosts is a reasonable default; do not treat an allow-list as a
  secret boundary if the box holds plaintext keys.
- A TLS-terminating credential proxy can inject model credentials on the way
  out. When `SAIL_API_KEY` is unset, `nib` sends no `Authorization` header for
  Sail Research, which lets a credential-injecting proxy or egress rule supply
  it. Point `NIB_CA_FILE` (or `SSL_CERT_FILE`) at the proxy's CA bundle when the
  proxy re-signs TLS certificates.

## Security checklist

- [ ] `nib` runs as an unprivileged user; `.nib/` is mode `700`.
- [ ] `.nib/` is not committed and transcripts are treated as sensitive.
- [ ] Model keys come from the environment/provider CLI or a secret manager,
      never from prompts, `AGENTS.md` or shell arguments.
- [ ] Per-lane keys are separate; records are ciphertext at rest and read via a
      pipe as the trusted consumer.
- [ ] Untrusted work runs in a container/VM with network and filesystem limits.
- [ ] Budgets (`max_turns`, `max_cost_usd`, `max_minutes`) are set for unattended
      runs.

## Reporting a vulnerability

Follow [SECURITY.md](../SECURITY.md): open a private GitHub security advisory
instead of a public issue.
