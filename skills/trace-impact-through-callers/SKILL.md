---
name: trace-impact-through-callers
description: After a function misbehaves in a test, follow every real caller to see what an attacker can actually gain before naming a severity.
---
# Trace impact through the callers

A function that accepts bad input is not yet a loss. Severity comes from what its callers let an attacker do.

1. List every caller of the faulty function in the deployed system (grep, then read each call site in full).
2. For each caller write down which arguments the attacker controls and which are fixed earlier (stored values, hashes checked against storage, amounts set by another party).
3. Count the bytes or conditions the attacker must match. If the forged data must equal values chosen by the victim, estimate the search cost; 2^80 or more means not feasible.
4. Try to extend the test to the end effect (funds moved, state frozen, access gained) through the real caller. If that test cannot be made to pass, the impact is the lower one you did prove.
5. Report both: what is proven, and the path you tried that did not work and why.
