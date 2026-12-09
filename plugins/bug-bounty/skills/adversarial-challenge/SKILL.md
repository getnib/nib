---
name: adversarial-challenge
description: Independently try to refute a candidate vulnerability across reachability, caller arguments, config defaults, and existing mitigations before writing a PoC.
---
# Adversarial challenge

Assume a candidate finding is a false positive until you fail to break it.

1. Re-verify every cited `file:line` against the pinned commit in `.nib/scope.md`. Drop any claim built on misread helpers or dead code.
2. Check reachability from an actual unprivileged or low-privilege entry point (pair with `trace-impact-through-callers`). Confirm attacker-controlled arguments are not constrained earlier.
3. Check whether exploitation depends on disabled-by-default flags, admin-only secrets, broken test mocks, or already-documented/intended behaviour (`check-design-history`).
4. Check downstream mitigations (bounds checks, transaction rollbacks, OS sandboxing, canonicalization, post-handlers) that blunt real impact.
5. Output `CONFIRMED_FOR_POC` only if every challenge fails; otherwise mark `REFUTED` with the exact breaking line and stop wasting PoC cycles.
