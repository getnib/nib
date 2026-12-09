# Live Terminal Swarm Monitor (`recipes/watch/`)

Zero-dependency Python 3 watcher for `.nib/agents/*/meta.json` and `events.jsonl`.

## Standalone live monitor

```sh
./recipes/watch/watch -i 1.0
./recipes/watch/watch --once
```

## Drop-in `.nib/bin/ls` replacement

```sh
nib init
cp recipes/watch/watch .nib/bin/ls
chmod +x .nib/bin/ls
nib ls           # prints one snapshot (defaults to --once when invoked as ls)
nib ls --follow  # streams continuously
```

## Sample output

```text
nib watch [00:40:10] dead=1 done=1 running=1 | total=$0.1167 | root=/tmp/nib-watch-test
NAME           STATUS   TURN         CTX      COST    TIME  LATEST
alpha          running     3    18k(14%) $  0.0615   1m14s  tool: cargo test --locked
beta           dead        2      5k(4%) $  0.0110     12s  model_error: timeout
main           done        4      9k(7%) $  0.0442     19s  stop: done
```

Checks `os.kill(pid, 0)` to mark crashed `running` processes as `dead`, and computes context utilization against `.nib/config.json` `context_window` (default `128000`).
