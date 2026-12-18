# Per-lane keys example

One age key per lane, ciphertext records committed to git, values read only
through a pipe into a trusted process.

```sh
mkdir -p ~/.config/lane-secrets/records && chmod 700 ~/.config/lane-secrets
age-keygen -o ~/.config/lane-secrets/lane.key && chmod 600 ~/.config/lane-secrets/lane.key
recipient="$(age-keygen -y ~/.config/lane-secrets/lane.key)"

# put a secret in from stdin; never pass it as an argument
your-secret-source | age -r "$recipient" -o ~/.config/lane-secrets/records/github-token.age

# read into a consumer (never to the terminal)
LANE_KEY=~/.config/lane-secrets/lane.key \
LANE_SECRETS=~/.config/lane-secrets/records \
  ./examples/lane-keys/secret-get github-token | gh auth login --with-token
```

See [docs/SECRETS.md](../../docs/SECRETS.md) for the security model, rotation and
the full checklist. Names only: never commit plaintext values or private keys.
