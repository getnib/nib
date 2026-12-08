# Docker Sandbox

`nib` executes `bash` commands directly on your host with no confirmation prompt. For untrusted repositories or long autonomous runs, point `"shell"` in `.nib/config.json` at `docker exec`:

1. Start an isolated container with the workspace mounted:

```sh
docker run -d --name nib-sandbox \
  --network none \
  -v "$PWD:/work" -w /work \
  ubuntu:24.04 sleep infinity
```

2. Copy `examples/docker-sandbox/config.json` to `.nib/config.json` (make sure `.nib/config.json` is ignored by git — `.nib/.gitignore` already ignores it):

```sh
nib init
cp examples/docker-sandbox/config.json .nib/config.json
```

3. Run `nib`:

```sh
nib "run the unit tests and fix any failures"
```

When `"shell"` is configured, `nib` omits the host working-directory path from the initial prompt so commands inside the container stay clean, while keeping `.nib/` state and API credentials outside the container.
