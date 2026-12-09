---
name: check-design-history
description: Before calling behaviour a bug, read git history, docs, tests and audits to find out whether it is the intended design.
---
# Check the design history

1. `git log -S'<key identifier>' -- <file>` and `git log -p -- <file>`: read the commits that added or changed the code, and their messages.
2. Read the tests for that code: a test asserting the behaviour means it is intended.
3. Read the docs, the security policy, the scope and known-issues lists, and any audit reports in the repo.
4. If the behaviour is documented, tested for, or listed as known or out of scope, drop the claim and record why.
5. Otherwise quote the commit or document that shows what was intended, and how the code differs.
