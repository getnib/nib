---
name: bounty-packet-and-demo-video
description: Package a verified finding into a submit-ready bounty packet with a live, plain-English terminal demo video, individual clean PoC files, and ToS/leak checks.
---
# Bounty packet and live terminal demo video

Build a submit-ready disclosure packet and clear terminal video only after a finding passes `claim-validation-gate` (`check-design-history`, `trace-impact-through-callers`, `prove-before-claim`, `read-the-run-not-the-gate`) with zero mocks and authentic external callers.

## 1. Program Scope, ToS, and Exact Severity Wording
1. Fetch and read the program's live bounty policy, scope list, disclosure rules, and submission API/form schema immediately before drafting.
2. Confirm zero prohibited testing occurred (local forks or isolated sandboxes only; never touch live user funds, send live exploit transactions, or run DoS load).
3. When requesting a severity tier, quote the program's published severity table wording verbatim, note that the final rating is the program's decision, and state exact impact boundaries honestly (never claim unproven fund theft or wider impact than demonstrated).

## 2. Plain-English Runtime Logging in the PoC
1. Raw test-runner lines such as `[PASS] test_bug()` look ambiguous to human reviewers. Instrument the real PoC test to print actual runtime values returned by the target (for example via `forge test -vv` / `console.log` or standard test stdout):
   - Target chain/environment and deployed contract or component identifier.
   - Attacker input summary and key parameters.
   - Actual return value or state diff proving the unpatched target accepts/triggers the bug.
   - Actual decoded revert/error reason proving the patched target blocks the exploit.
   - Positive control proving an honest real input still succeeds after the fix.
2. Never simulate, hardcode, or replay output with `echo`, `printf`, `sleep`, or `cat` of pre-written logs.

## 3. Live Terminal Demo Video (`demo.cast` -> `demo.mp4`)
1. Record a real interactive shell inside `tmux` with `asciinema rec --stdin --quiet --overwrite --cols 145 --rows 36` using a clean temporary `HOME` and short prompt (`PS1='\W$ '`) so frame 1 shows only the bare prompt with no banners or title cards.
2. Paste each real command cleanly in a single burst (`<50ms`), pause `2-3s` before pressing Enter so reviewers can read the command, wait for execution to finish, and hold key outputs `6-9s` (target `60-120s` total runtime).
3. Render a high-contrast monochrome MP4 (`agg --idle-time-limit 10` -> `ffmpeg -movflags +faststart -pix_fmt yuv420p -c:v libx264`) and write `DEMO_MANIFEST.json` binding SHA-256 hashes of `demo.cast` and `demo.mp4`.
4. Gate the recording before attaching: verify frame 1 is prompt-only, every shown command matches typed stdin, zero prepared-text/replay commands (`echo`, `printf`, `sleep`, `cat *.log`), zero personal/internal path leaks in `demo.cast`, and MP4 duration matches the cast.

## 4. Clean Individual PoC Files, Hygiene, and Confidential Sharing
1. Prepare every form or API field verbatim (e.g., exact JSON payload matching the program's OpenAPI/form schema) alongside **individual readable PoC files** (`demo.mp4`, `FINDING.md`, minimal unified `.diff`, standalone PoC tests, config/fixtures) — never opaque `.zip` or `.tar.gz` bundles unless the platform explicitly requires an archive.
2. Grep every text file and `demo.cast` for home directory paths, tokens, credentials, personal names, and internal workspace identifiers; require zero matches.
3. Respect coordinated disclosure: if the submission endpoint accepts text only, host `demo.mp4` and individual PoC files in an unlisted link-only share under the researcher's dedicated account (never public repositories or public video hosts). Verify every link anonymously (no cookies/login) for HTTP 200 and zero personal/internal identity leaks before attaching.
4. Draft reports and follow-up replies for explicit human approval before submitting unless specifically pre-approved; upon submission, capture HTTP status, headers, and returned tracking reference ID.
