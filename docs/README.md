# nib docs

- [TROUBLESHOOTING.md](TROUBLESHOOTING.md): the messages nib prints for common first-run problems and how to fix each.
- [CLI.md](CLI.md): every command, flag, REPL input, environment variable and state file.
- [PRIMITIVES.md](PRIMITIVES.md): the minimal harness primitives, their interface, status and code location, plus the prune queue.
- [CONCEPTS.md](CONCEPTS.md): every concept (swarms, lanes, floors, knowledge base, nightly dream, autoresearch, ...) and the primitives it is built from.
- [default-agents.md](default-agents.md): the built-in intro every agent sees.
- [context-and-swarms.md](context-and-swarms.md): transcript editing, compaction and swarms.
- [pricing-and-caching.md](pricing-and-caching.md): prices, prompt caching and meters.
- [usage-meter.md](usage-meter.md): verified meter numbers: live Sail flex prices, a same-prefix cache-hit proof (99.6% cheaper), a real agent's lifetime meter (96.7% saved) and invoice vs estimate.
- [SECRETS.md](SECRETS.md): secret handling, on-disk state, egress/sandbox boundaries and the per-lane age key quickstart.
- [knowledge-graph.md](knowledge-graph.md): append-only knowledge graph for agent work: event shape, five-stage evidence, fold/snapshot, and a stdlib reference writer in examples/kg.
- [LAUNCH.md](LAUNCH.md): short launch note (HN title + 7 bullets, X post) for approval before posting.
- [ACTIVATION_REPLAY.md](ACTIVATION_REPLAY.md): research note — cheap activation replay of stored trajectories for steering and LoRA iterations (`ops/replay/replay_activations.py`).
- [PROOF.md](PROOF.md): the verified results, how each one is checked (paired runs, five-stage evidence, append-only knowledge graph, fail-closed regression gate) and what is not claimed yet.
