# Bug Bounty Skill Plugin for `nib`

Swarm-driven vulnerability research and proof-gated bug bounty reporting for [`nib`](../../README.md).

`nib` keeps a strict **single-tool (`bash`)** design: there is no dedicated `skill` tool. On turn 1, `nib` injects only each `SKILL.md`'s one-line name and description; the coordinator and worker agents inspect skill files, pin clean commits, launch backgrounded search swarms, and run failing PoC tests using standard shell commands.

## Install

Into the current project's `.nib/skills/` (installs the 10 bug-bounty/verification skills below plus the 5 core proof-gate skills from [`../../skills/`](../../skills/), `15` skills total):

```sh
./plugins/bug-bounty/install.sh
```

Or install together with the [`plugins/swarm/`](../swarm/README.md) cheap-model context curator and personalized For-You feed plugin (`17` skills + `.nib/bin/swarm`):

```sh
./plugins/swarm/install.sh --with-bug-bounty
```

Or globally for all `nib` runs on your machine (`~/.config/nib/skills/`):

```sh
./plugins/bug-bounty/install.sh --global
```

Verify discovery without spending tokens:

```sh
nib skills
```

## Included Skills

### Hunting & Triage (`plugins/bug-bounty/skills/`)

| Skill | Role | Purpose |
| --- | --- | --- |
| [`scope-and-pin`](skills/scope-and-pin/SKILL.md) | Setup | Verify authorized scope, official release commit pin, defaults, and private output dirs |
| [`map-attack-surface`](skills/map-attack-surface/SKILL.md) | Recon | Enumerate entry points, trust boundaries, auth checks, and dangerous sinks into `.nib/surface.md` |
| [`hunt-with-swarm`](skills/hunt-with-swarm/SKILL.md) | Coordinator | Dispatch parallel `nib run -d` or `.nib/bin/swarm` workers with For-You feeds, refutations, and context curation |
| [`investigate-source-slice`](skills/investigate-source-slice/SKILL.md) | Worker | Trace one `input -> caller -> guard -> effect -> impact` chain with exact file:line citations |
| [`adversarial-challenge`](skills/adversarial-challenge/SKILL.md) | Refuter | Attack reachability, preconditions, config defaults, and existing mitigations before writing a PoC |
| [`write-bounty-report`](skills/write-bounty-report/SKILL.md) | Reporter | Write a clean advisory only after every proof, caller, history, and log gate passes |
| [`bounty-packet-and-demo-video`](skills/bounty-packet-and-demo-video/SKILL.md) | Packet | Build submit-ready packets, clear live terminal demo videos, individual clean PoC files, and ToS/leak checks |
| [`differential-fuzz-and-invariants`](skills/differential-fuzz-and-invariants/SKILL.md) | Fuzz | Build stateful invariant and differential tests to uncover multi-step rounding, ordering, and state bugs |
| [`critical-hunt-fork-poc`](skills/critical-hunt-fork-poc/SKILL.md) | Fork PoC | Verify critical findings on live-state forks against deployed source and real entry points with an honest control |
| [`patch-and-regression-proof`](skills/patch-and-regression-proof/SKILL.md) | Patch | Prove fixes fail the exploit PoC while keeping honest behavior and full tests green |

### Proof & Verification Gates (`skills/`, installed automatically)

- [`check-design-history`](../../skills/check-design-history/SKILL.md) — confirm behaviour is not documented, tested, or intentional before chasing a PoC
- [`trace-impact-through-callers`](../../skills/trace-impact-through-callers/SKILL.md) — follow every real caller to prove realistic attacker control and impact
- [`prove-before-claim`](../../skills/prove-before-claim/SKILL.md) — require a real failing test/PoC plus an honest control run
- [`read-the-run-not-the-gate`](../../skills/read-the-run-not-the-gate/SKILL.md) — inspect raw test output and logs rather than trusting exit code 0
- [`claim-validation-gate`](../../skills/claim-validation-gate/SKILL.md) — final 4-check gate before any claim leaves local scratch

## Quickstart

```sh
./plugins/bug-bounty/install.sh
nib init
nib "Audit ./target using bug-bounty skills. Spawn parallel nib workers for distinct boundaries, challenge every lead adversarially, prove surviving bugs with a failing test and honest control, and write verified reports under .nib/reports/."
```

## Safety

Run dynamic PoCs and untrusted target builds inside an isolated VM or container (see [`examples/docker-sandbox/`](../../examples/docker-sandbox/README.md) and [`SECURITY.md`](../../SECURITY.md)). Never test live third-party services without explicit authorization.
