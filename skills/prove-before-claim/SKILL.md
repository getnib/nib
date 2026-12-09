---
name: prove-before-claim
description: Before reporting any bug or security finding, write a test that runs against the real code and fails because of the bug. No test, no claim.
---
# Prove before you claim

A finding counts only when a test you ran shows it.

1. Write the test against the real code at the real commit (for deployed contracts: a fork of the live chain at a named block). Do not mock, stub or re-implement the code under test, and never use vacuous `require(true)` / `assertTrue(true)` stubs without real target calls and state diffs.
2. Invoke a real untrusted external entry point under authentic caller context: respect proxy, ERC-2771 forwarder (`_msgSender()`), and `FallbackManager` (`msg.sender == safe`) caller checks rather than spoofing a privileged caller directly.
3. Run it. Save the exact command and its full output next to the test.
4. Run a control: the same test with the honest input must behave correctly. A test that also "fails" on honest input proves nothing.
5. State the result as what the output shows, with the pass/fail line quoted. If the test did not run or did not show the bug, say so and report no finding.

Do not write "likely", "could" or "appears vulnerable" in place of a run.
