# Per-Agent Docker Sandbox (`.nib/bin/run`)

Spins up an ephemeral `--network none` container for each spawned worker and injects `"shell": ["docker", "exec", "-i", "<container>", "bash", "-c"]` automatically.

## Setup

```sh
nib init
cp recipes/docker-per-agent/run .nib/bin/run
chmod +x .nib/bin/run
```

## Environment variables

- `NIB_DOCKER_IMAGE` (default: `ubuntu:24.04`)
- `NIB_DOCKER_NET` (default: `none`)
- `NIB_DOCKER_TTL` (default: `3600` seconds before container auto-exits)
