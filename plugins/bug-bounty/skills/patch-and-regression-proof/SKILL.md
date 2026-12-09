---
name: patch-and-regression-proof
description: Prove a fix works by verifying the exploit PoC fails on the patched code while the full test suite and honest controls pass.
---
# Patch and regression proof

Every bug report is stronger with a verified minimal fix and regression test.

1. Write the smallest fix addressing the root cause at the trust boundary rather than masking symptoms downstream.
2. Run the reproducing exploit test against the patched code and confirm the vulnerable end state is blocked (exact guard/error verified).
3. Run the existing test suite plus an honest-input control to confirm zero regressions.
4. Check sibling entry points and callers for the same pattern before closing the patch.
5. Keep the regression test self-contained so CI catches future reintroductions.
