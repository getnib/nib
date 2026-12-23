# nib concepts

A **concept** is an idea built from [primitives](PRIMITIVES.md): a rule in
`AGENTS.md`, a goal, a prompt, a scheduled wake or a file. None of them is a
harness command, and none should become one. If a concept seems to need new
code, first try to express it with the primitives below; add a primitive only
when that fails ([CONTRIBUTING.md](../CONTRIBUTING.md)).

Primitive numbers: #1 nib (spawn), #2 ping, #3 registry, #4 meter, #5 editable
transcript, #6 AGENTS.md, #7 skills, #8 MCP, #9 bash + model config, #10 ACP,
#11 goal, #12 self-wake.

## Core concepts (from the original design)

| Concept | How it is expressed | Primitives |
|---|---|---|
| Spawn | `nib -n <name> "task" &`; the registry records the parent | #1, #3 |
| Inbox | `.nib/agents/<name>/inbox/`, a plain folder; ping to deliver now | files, #2 |
| Idle is stopped | an agent exits when its turn ends and costs nothing; a ping wakes it | #2 |
| Stop | `kill -INT <pid>`, pid from the registry | #3 |
| Compaction | the agent takes the lock and rewrites old turns when `ctx_pct` is high | #5, #4 |
| Fork and rewind | copy the agent folder or transcript | files, #5 |
| Roles | per-agent `AGENTS.md`, written by the spawner | #6 |
| Swarms | spawn workers, read their meters, ping them, kill by pid | #1, #2, #3, #4 |
| One-shot wakes, no cron | every timer is a single wake; recurring work re-arms its next wake | #12, #2 |
| Budgets and prompt caching | parents read child meters and stop them; compact before a long sleep | #4, #3, #5 |
| Plugins | a folder of skills, an `AGENTS.md` and MCP settings | #7, #6, #8 |

## Concepts added on top

| Concept | What it is | How it is expressed | Primitives |
|---|---|---|---|
| **Autoresearch** | How everything gets better. Pick clear metrics, verify they measure the real thing (held-out checks, no gaming), then loop: hypothesis, change, measure, keep if better or revert, log every trial. Optimize a Pareto front of quality, cost, latency and reliability, not one number. Examples: harness vs other scaffolds on the same model, a cheap judge vs an expensive one, a hunting funnel, ablations, calibration, and the nightly dream itself. | The thing being changed is a transcript, an `AGENTS.md`, a skill or config. The trial log is a file. Trials run as spawned workers; cost, tokens and time come from their meters; the loop continues on wakes. | #5, #6, #7, #1, #4, #11, #12, files |
| **Knowledge base** (knowledge graph / LLM wiki) | Shared, durable knowledge every agent reads before working and adds to after. Parallelizes better than long notes or chat memory. Storage layout is being chosen; it is files in shared storage either way. | A rule in `AGENTS.md`: "query the knowledge base before planning, add what you learned with evidence links after." Reads and writes are `bash` against the store. | #6, #9, files |
| **Nightly dream** | Each lead agent reviews its day (transcripts, meters, failures, advisor pairs, knowledge base), finds what was slow or costly, and rewrites its own process for tomorrow: goal notes, rules, skills, delegation, wake plan. Writes lessons to the knowledge base and reports one line to its parent. | A rule in the lead's `AGENTS.md`: at the end of any turn, if it is past 2 AM local time and today's dream marker file is missing, run the dream, write the marker, and arm a one-shot wake for the next 2 AM. The rule, not the wake, is what guarantees the dream, because any incoming message cancels a pending wake. Runs on the cheapest driver; an advisor only within budget. | #11, #12, #5, #4, #6, #2 |
| **North star** | The one outcome an effort exists for. | First line of the effort lead's `goal.md`; children's goals cite it. | #11 |
| **Floor** | A minimum on a key metric (output per day, verified results per hour). A floor is a minimum, not a target. | A rule in the lead's `AGENTS.md` plus a check on every wake; below floor means that metric is the next work. | #6, #12, #4 |
| **Lane** | One long-running line of work (one target, one component, one channel) with its own agent and meter. | A spawned agent with a role file and a goal; its meter is the lane's cost. | #1, #6, #11, #4 |
| **Lane Keeper** | An agent that keeps lanes alive: restarts errored ones, retires finished ones, keeps spend in budget. | An agent whose rules say "on each wake, read the registry and meters; ping, restart or stop lanes." | #3, #4, #2, #12, #6 |
| **Advisor pair** | A cheap driver writes its own proposal first, then asks a stronger advisor; agreement rates decide when the advisor can be skipped. | The advisor tool, or a one-shot `nib -p --no-tools -m <advisor>` call; outcomes logged to a file; cost in the meter. | advisor tool or #1, #4, files |
| **Effort hierarchy** | Org lead, then effort leads, then lanes and swarms, as one tree. | Parent links in the registry; each node has its own goal and meter; subtree spend is a `jq` sum. | #3, #1, #11, #4 |
| **Edit own chat** | An agent changes its own goal, prompt, notes and history. | Edit `goal.md`, its `AGENTS.md`, files in its folder, and its transcript under the lock. | #11, #6, #5 |
| **Reparent** | Move an agent under a new parent. | Edit `parent` in the stopped agent's `meta.json`. | #3, #4 |
| **Meter rollup** | Spend of a whole subtree (driver, advisor, sandbox). | Sum child meters along registry parent links; sandbox cost comes from the host. | #4, #3 |
| **Fork with cache** | Start a child from the parent's transcript so the shared prefix bills at the cache-read price. | Copy the parent's transcript into the child's folder, then ping the child. Not yet measured. | #5, #1, #2 |

## Rules that follow

- A new idea starts as a rule, goal, prompt or file. It becomes code only if
  the primitives cannot express it cheaply.
- Recurring work is a one-shot wake that re-arms itself, never a cron.
- Every concept reports cost, time and quality through the meter so
  autoresearch can compare versions.
