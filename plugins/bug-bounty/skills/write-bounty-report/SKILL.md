---
name: write-bounty-report
description: Write a final vulnerability report only after all proof, caller-impact, design-history, and raw-log gates pass; bind every claim to reproduced output.
---
# Write the bounty report

Never draft or submit a report until the finding passes `check-design-history`, `trace-impact-through-callers`, `prove-before-claim`, `read-the-run-not-the-gate`, and `claim-validation-gate`.

1. **Title & Severity:** State exact bug class, affected component, realistic precondition, and caller-proven impact (never theoretical worst-case impact).
2. **Pinned Target:** Name the repository/package, exact version tag, and commit SHA verified under `.nib/scope.md`.
3. **Root Cause:** Cite the exact vulnerable `file:line` spans and trace `untrusted input -> missing/broken guard -> effect`.
4. **Reproducible PoC & Control:** Include the exact failing command/test against the unmodified real code and its quoted raw output, alongside the honest-input control run showing normal behaviour. Zero mocks, zero skipped assertions.
5. **Remediation:** Provide the minimal concrete fix and re-run the failing test against it to confirm remediation without breaking honest behavior.
6. **Submission Packet & Live Demo Video:** Use `bounty-packet-and-demo-video` to instrument plain-English runtime PoC output, record and verify a live terminal demo video, prepare individual clean PoC files (no zip/tar bundles), and run scope/ToS/leak checks before filing.
