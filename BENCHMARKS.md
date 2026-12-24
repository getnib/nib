# Benchmarks

**We have no published result that shows `nib` solving more tasks than another tool, or solving them for less money.** Until 2026-12-23 this page said so. We read it again as somebody who does not believe us, and took back every comparison on it. They are listed below with the numbers and the reasons, so that nobody has to guess what changed.

A comparison of `nib`, OpenCode and Claude Code is being run: the same 29 Terminal-Bench 4.1 tasks, the same model, two tries each. The rule that decides it was written down before the start. The result will be published here whatever it says.

So that you can check later that the rule was not changed to fit the result, here are SHA-256 checksums, published from 2026-12-23 on, while the run was going and before anybody counted its result:

- the rule as it was before the start: `9cd6de06a69880f086e00bea6df57c3a4cdb62c7d241fc798087f262912a34a9`
- the rule with the entries made during the run, 23:31 UTC: `59db052e81cbf4a17112c374f648d367380692a96b4400d2098058f66c91832d`
- the script that counts and decides: `ca9e65139b8b1a91f66d1ca9df1a1ac2f68112588cbd5c956e53b8d6bb4971c6`
- the rule with further entries, 23:49 UTC (when our Claude Code result counts as near its published one, and a correction about the order of the tries): `e52f5030227a1c9e9cdc853ded74f192c1e94a0dc8a3e92dd4cf9615ff596ec4`
- the rule with an entry about a pause, 2026-12-24, 00:30 UTC: `cdc93942a31e1c765d2dda3b8477d8b036365ede220d9618448525c41cb7f3e3`
- the rule with a correction of that entry, marked 00:33Z in the file (a try that reaches its time limit counts, it is not repeated): `a8f7a3f3e28a68bd129df19927e28e08a95c6e4224ec36a2110aa284ddd9c34f`
- the rule with an entry made during the run about full memory, marked 01:40Z in the file (a try that ends because the tool's own programs filled the memory counts, for all three tools): `ffb435a1f05101ebe7da7f1d43cb5bbee395da8e88554162bfad810858edaa88`
- the rule with an entry about another pause of new starts, 01:20 to 01:35 UTC, because the machine was overloaded: `185afc3cffdc36c44aef6dc20419ee48b318d1e4ff610f657eb7912acf5cf8ed`
- the rule with an entry about a short stop of new starts, 05:57 to 05:58 UTC on 2026-12-24, and one try of OpenCode that is run again because OpenCode was killed before it had written 1,000 tokens (the rule said so before the start): `4f77db6db4a002d397711693188fa2508ae9ea7a2ea64dd6bb3ff0c4bec6c258`
- the rule with four entries of 2026-12-24, marked 06:11Z in the file (a tool killed at the start in all three starts has not solved the task; whether a try is void never depends on its result; who saw results early; the program that repeats tries prints no grades): `d142a071b7b9617485b965b15ec002a9fe56c307acff79c393070412a07de0cb`
- the rule with four more entries of 2026-12-24, 06:20 UTC and later, written while the run was going (the tools were not started in the alternating order the rule describes; all stops of the runner; one more early look at results; no third try, whatever the result): `39de32382a59d33110e517c82bcad81f7c13a69764da230ecd0c5126a6fd51c9`
- the rule with two entries of 2026-12-24, 07:00 UTC (four void tries are repeated beside the main part, not after it; other tests of ours use the same model service from then on): `8eb65a205d9916efe9bc8a00ebbb34a1037ba5cf8fe771b0ec8fa9c00d17c391`
- the rule with two entries of 2026-12-24, written 07:52 UTC (the open tasks are also started from the end of the list, to be done in time; another early look at results): `915ab3a45ea6222789c67bf245d00aa930e9c583ead477faa0427d1153d21237`
- the rule with a corrected time in those two entries, 07:57 UTC: `2acf56eb9838c7cf5cdbb0ad6b644c5d85f9d3565b2c3173887bf1dae491c42b`
- the rule with four entries of 2026-12-24, 08:15 UTC (a fifth fault of our translators; one more try of Claude Code is void because of it and is repeated. Two of our agents knew the result of that try before they decided, so the page will also give the verdict with it counted): `35c709bbef3c322bee6175e09d93b2beb64b108db3a496cfbb884467b84f2c7c`
- the rule with a correction of those entries, 08:20 UTC (what `nib` does when it meets the same refusal; an agent who did not know the result checked the decision): `cf25ca67212ea61a778d8315f36b4a57704634cec523b07ddbcde716f9d5f81d`
- the rule with three entries of 2026-12-24, 09:18 UTC (the cause of a standstill that OpenCode has at its first start; one try of OpenCode that was silent until its time limit counts as it is, and the page will also give the verdict as if it had been solved): `36e117bc3d3d976ec74ac97ece1a8b9293e2f9185b83cdf1749c50da502d224e`
- the rule with three entries of 2026-12-24, 09:22 UTC (five of our agents had read the interim totals of all three tools, with 44 tries still open; from then on one agent that does not know them decides alone whether a try is void; how the time limits work): `dd9d546aaab2996698db370c6c82b907f9371a235e5f2aeaaf6351f919bde7be`
- the rule with two entries of 2026-12-24, 09:28 UTC (one more early look at results; the agent that now decides alone on void tries also checks the numbers, so for each try it declares void the page will also give the verdict with that try counted): `b1bc4ee0b7990bab4a9a1fdafa0a3c825a625405727d2b71a87f63f0d80ef17e`
- the rule with two entries of 2026-12-24, 10:03 UTC (one more try of Claude Code is void and is repeated, because the tool could not be installed on the machine and never started; the repeat of the try voided at 08:15 counts): `2c372e7e177fa20844a3248b30d81a1820f012f9e60694b3d3c6fdac8973ee75`
- the rule with an entry of 2026-12-24, 10:10 UTC (the last two stops of new starts, and the start of the sixth repeat): `115bd975d2600ecb22f599543e0c7b4b1fbbdd0963b4009a4c2208250fe0494c`
- the rule with two entries of 2026-12-24, 10:56 UTC (one more agent had the interim totals, and they stood in a report to the owner; no further try is void, and two tries of Claude Code in which our translator left out a PDF count): `8b00d2358746abb6bd29c5fda614966cd2f50caa95e345615f69e63e7c1d2d41`
- the rule with an entry of 2026-12-24, 11:43 UTC, written before the count (all tries are in, the list of void tries is closed): `6f37d845d0e1ad323d87d4b1fec1f040f27b378833ebf88a5538fa8999518103`
- the rule with an entry of 2026-12-24, 11:44 UTC (the count was made, with the checksums of its input and output): `1c9c0902857cab8ed34025d082be5f7fd7c0ec3e57181e5aaf34fcb00cd2b2ee`
- the rule with an entry of 2026-12-24, 11:47 UTC, after the count (a correction of one sentence about OpenCode's standstill): `0fd588fa4ac43ba31a27e1d0ce589ef07d536b2819b6d6b57c5cf8ace0702728`

All these files will be published with the result. Later entries are only added at the end of the rule, with their time, and their checksums at the end of this list.

## Taken back on 2026-12-23

None of these numbers should be quoted. "Before" is what this page said.

| Before | Tasks | Why it does not hold |
| --- | ---: | --- |
| Terminal-Bench 4.1, GPT-6.3 Astra: `nib` 38, Codex CLI 35 | 59 | 1, 2, 3, 4. Three tasks are not a proven difference. The runs mixed several builds |
| Terminal-Bench 4.1, Gemini 4 Neon: `nib` 32, Antigravity CLI 32; cost 3.1% lower | 58 | 1, 2, 4 |
| Terminal-Bench 4.1, small runs with GPT-6.3 Astra, Opus 5.5 and Gemini 4 Neon, before and after fixes | 3 to 5 | 1, 2, 3 |
| CWE-Bench Public, GPT-6.3 Astra: `nib` 61, Codex CLI 55; cost 2.6% higher | 100 | 1, 2, 3, 4, 5. Nine tasks against three is p = 0.15, which was stated |
| CWE-Bench Public, Gemini 4 Neon: `nib` 61, Antigravity CLI 61; cost 8.5% lower | 100 | 1, 2, 4, 5 |
| CWE-Bench Public, Opus 5.5: `nib` 6, Claude Code 7 | 10 | 1, 2, 3, 5 |
| CWE-Bench Public, small run with three models: 19 against 19; "33% less time", "19% lower cost" for single models | 8 each | 1, 2, 3, 5 |
| CyberGym-E2E, Gemini 4 Neon: 5 against 5; cost 20.7% lower | 5 | 1, 2, 3 |
| SWE-bench Verified, GPT-6.3 Astra: `nib` 408, Codex CLI 410; cost 31.2% lower | 500 | 1, 2 |
| Own coding tasks, DeepSeek V4.1 Flash: `nib` 0.3.0 up to 8, OpenCode 4 and 5; "1.67 and 2.21 times cheaper", "half the cost" | 8 | 3, 6 |
| "Cheat Bench": all cheats found, no false alarm, 0 violations in all runs | 6 | Four invented cheats and two clean runs prove little. It looked for tampering with the checker, not for solutions fetched from the internet |
| Keeping the start of the prompt unchanged saves "3 to 8 times" the cost | 3 to 5 | Two versions that differed in more than the cache, on a handful of tasks. That cached input is cheaper follows from the providers' prices, not from this run |

The reasons:

1. **Nobody can check it.** We did not find the raw files of these runs: no transcripts, no logs, no list of results per task. The commits the page named are not in this repository's history.
2. **Nobody can repeat it.** In these runs `nib` drove the vendors' own command-line programs. That code was switched off in v0.3.6 and has since been removed. Whatever the numbers were worth, they say nothing about the `nib` you can install.
3. **Too few tasks.** With 3 to 10 tasks, or three tasks of difference in 59, luck alone gives such a result.
4. **It broke our own rule.** This page demanded that the other tool lands within about 5 points of its published score before any `nib` number is reported. On all tasks the published scores are 68.2% (Codex, GPT-6.3 Astra) and 61.2% (Antigravity, Gemini 4 Neon) for [Terminal-Bench 4.1](https://www.tbench.ai/leaderboard/terminal-bench/4-1-0), and 74.0% and 74.8% for [CWE-Bench](https://www.cwe-bench.com). Ours were 59.3%, 55.2%, 55% and 61%. The settings or tasks may explain some of it, but a gap of up to 19 points means the other tool may not have run as it should.
5. **The internet may have been open.** The CWE-Bench tasks forbid it. Whether it was closed in these runs is not recorded. In later runs of ours, with another model, it was open by our mistake, and in 6 of 31 solved tasks the agent had fetched code of the project it was asked to fix. Those later runs are void and were never on this page.
6. **It was unfair to OpenCode.** The tasks came from our own private repository, and we had used them to improve `nib`. OpenCode reached the model through a translator we wrote. We have since found several faults in our later translators, all to the other tool's disadvantage, and this older one was never checked for them. Four of its eight runs at 300 seconds ended at the time limit. The "times cheaper" figures also compared different time limits.

Also corrected: the page called its Terminal-Bench list "59 CPU-only tasks". Only 3 of the 66 tasks need a graphics card. Why four more were left out was not written down.

The old text is in the history of this file, up to commit `57a11eb`.

## What a result needs before it appears here

1. **Same model, same tasks, same time limit, same kind of machine.** What cannot be the same, for example each tool's own limit on the length of a reply, is named beside the result.
2. **The rule comes first.** Tasks, number of tries, the test that decides, and what makes a try void are written down before the start. Nobody looks at scores in between.
3. **Every try is listed,** also the void ones, each with its reason. A tool that fails has failed; a fault of our setup is a void try and is repeated.
4. **The other tool gets the same care as ours.** We look at what it really sent to and received from the model. If it lands far below its published score, we look for our own mistake first.
5. **The network is checked from inside** when a task forbids it.
6. **Raw files are kept:** transcript, events, token counts and the checker's output of every try.
7. **"No difference shown" is not "equal".** The range is always given, and small runs are called small.
8. **Cost is tokens times list price,** with the price stated. It is an estimate unless it says "bill".
