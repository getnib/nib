# Editable `.nib/bin/` Scaffold

When you run `nib init` (or the first time you customize `.nib/bin/`), `nib` exposes five subcommands through executable shell scripts in `.nib/bin/`:

- `.nib/bin/run`
- `.nib/bin/msg`
- `.nib/bin/ls`
- `.nib/bin/tail`
- `.nib/bin/stop`

Whenever `.nib/bin/<cmd>` is executable, `nib <cmd> ...` executes that script with `$NIB_BIN` pointing to the compiled binary and `$NIB_ROOT` pointing to the workspace root. The compiled loop itself stays untouched under `nib _run`, `nib _msg`, `nib _ls`, `nib _tail`, and `nib _stop`.

Because `.nib/bin/` sits inside the workspace, **an agent can read and rewrite its own orchestration layer** using `bash` — adding per-agent git worktrees, container wrappers, budget defaults, or spawn telemetry without recompiling Rust.

## Example: per-agent logging + budget guard in `.nib/bin/run`

Copy `examples/editable-scaffold/run` to `.nib/bin/run` and `chmod +x .nib/bin/run`:

```sh
nib init
cp examples/editable-scaffold/run .nib/bin/run
chmod +x .nib/bin/run
nib run -d -n audit "check Cargo.toml dependencies"
cat .nib/spawn.log
```

`nib init` never overwrites an existing script in `.nib/bin/`.
