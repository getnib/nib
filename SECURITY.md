# Security Policy

`nib` executes shell commands issued by the model with your user permissions and **does not ask for confirmation** before running `bash`.

## Using nib Safely

- Run untrusted repositories or unreviewed prompts inside a container or isolated VM using `"shell"` in `.nib/config.json` (see `examples/docker-sandbox/`).
- Set budget caps (`max_turns`, `max_cost_usd`, `max_minutes`) in `.nib/config.json` or on the command line when running autonomous agents.
- Never commit `.nib/agents/` or `.nib/config.json` with API keys (`.nib/.gitignore` ignores them by default).

## Reporting a Vulnerability

Please open a private security advisory on GitHub (`Security` -> `Advisories` -> `New draft security advisory`) rather than a public issue so we can coordinate a fix before disclosure.
