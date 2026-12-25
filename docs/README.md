# nib docs

- [TROUBLESHOOTING.md](TROUBLESHOOTING.md): the messages nib prints for common first-run problems and how to fix each.
- [CLI.md](CLI.md): every command, flag, REPL input, environment variable and state file.
- [PRIMITIVES.md](PRIMITIVES.md): the minimal harness primitives, their interface, status and code location, plus the prune queue.
- [CONCEPTS.md](CONCEPTS.md): every concept (swarms, lanes, floors, knowledge base, nightly dream, autoresearch, ...) and the primitives it is built from.
- [default-agents.md](default-agents.md): the built-in intro every agent sees.
- [context-and-swarms.md](context-and-swarms.md): transcript editing, compaction and swarms.
- [pricing-and-caching.md](pricing-and-caching.md): prices, prompt caching and meters.
- [usage-meter.md](usage-meter.md): the meter's numbers and how to recompute them: Sail flex prices, the same prompt twice with a cache hit, a real agent's lifetime meter, and bill against estimate.
- [SECRETS.md](SECRETS.md): secret handling, on-disk state, egress/sandbox boundaries and the per-lane age key quickstart.
- [knowledge-graph.md](knowledge-graph.md): append-only knowledge graph for agent work: event shape, five-stage evidence, fold/snapshot, and a stdlib reference writer in examples/kg.
- [ACTIVATION_REPLAY.md](ACTIVATION_REPLAY.md): research note — cheap activation replay of stored trajectories for steering and LoRA iterations (`ops/replay/replay_activations.py`).
- [PROOF.md](PROOF.md): how a benchmark result is checked before it is published, and what is not claimed.
