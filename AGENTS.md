# Working on nib

Read these before changing the harness or building on it:

- [docs/PRIMITIVES.md](docs/PRIMITIVES.md): what the harness provides. Keep this set minimal.
- [docs/CONCEPTS.md](docs/CONCEPTS.md): how ideas are built from the primitives. A new idea is a rule, goal, prompt or file first; code only if the primitives cannot express it.
- [CONTRIBUTING.md](CONTRIBUTING.md): the rules for adding or removing a primitive.

When a primitive changes, update README.md, docs/PRIMITIVES.md, docs/index.html and `NIB_AGENTS_MD` in `src/main.rs` together. CI runs `cargo clippy --all-targets -- -D warnings` and tests on Linux, macOS and Windows.
