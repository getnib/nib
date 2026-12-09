---
name: claim-validation-gate
description: The four checks every finding must pass before it is reported. Read before you write up or hand off any claim.
---
# Claim validation gate

A claim that fails any one of these is worth nothing. Check all four and write the evidence for each.

1. **Working proof.** A test or exploit you ran that reproduces the bug on the real code at a real commit. Quote the command and the output. (See prove-before-claim.)
2. **No mocks.** The proof uses the real contracts, binaries and dependencies. No stubbed callers, no re-implemented target, no invented state the real system cannot reach.
3. **Not a function in isolation.** Follow the faulty function through its real callers and show what an attacker reaches from an entry point they can actually call. (See trace-impact-through-callers.)
4. **Git history checked.** Commits, tests, docs and audits read to confirm the behaviour is not the intended design or a known issue. (See check-design-history.)

Write one line per check: PASS or FAIL, with the file, command or commit that shows it.
