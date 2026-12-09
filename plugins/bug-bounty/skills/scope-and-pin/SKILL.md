---
name: scope-and-pin
description: Before auditing any target, confirm authorized scope, pin the official released commit, and record normal-use assumptions and private output paths.
---
# Scope and pin

1. Read the program policy, in-scope assets, and explicit exclusions first; never touch out-of-scope domains, third-party hosts, or live user data.
2. Verify the official current release tag and matching source commit in git (`git tag`, `git rev-parse HEAD`, release manifest); never trust a UI "Latest" badge alone or substitute an unverified branch.
3. Record default/normal-use assumptions (production flags, default permissions, non-privileged roles) and the exact local commit under `.nib/scope.md`.
4. Ensure git status is clean (`git status --short`) so local test/PoC scratch lives in `.nib/scratch/` and never alters the pinned source tree under review.
