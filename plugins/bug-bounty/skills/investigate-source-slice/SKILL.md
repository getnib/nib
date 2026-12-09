---
name: investigate-source-slice
description: Answer one assigned source-review question by tracing input, callers, guards, effects, and counterevidence into a private worker note.
---
# Investigate one source slice

Own one assigned question and one private note under `.nib/findings/<worker>.md`. Do not modify shared notes, other workers' notes, or the pinned source tree.

1. Confirm you are reading the pinned commit from `.nib/scope.md` and understand the component's normal-use assumptions.
2. Trace the full path from source in hand: `untrusted input -> caller(s) -> guard/validation -> state or sink -> concrete impact`. Cite exact `file:line` spans you actually read.
3. Search actively for counterevidence (upstream sanitizers, runtime assertions, capability checks, documented design choices, or non-default config preconditions).
4. Pivot to a concrete alternate entry point or close the lead cleanly if the path is blocked.
5. End your note with one disposition (`supported`, `refuted`, or `unresolved`), exact citations, the first breaking fact if refuted, or the smallest next check to validate impact.
