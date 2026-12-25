# How a result is checked

This page used to list "verified results". They have been taken back; [BENCHMARKS.md](../BENCHMARKS.md) names each one and why. What stays is how we check now, and what you can check yourself.

## Benchmarks

The conditions are in [BENCHMARKS.md](../BENCHMARKS.md#what-a-result-needs-before-it-appears-here): same model and tasks, the rule written before the start, every try listed, raw files kept.

## Cost and tokens

The meter's arithmetic can be repeated by hand from [usage-meter.md](usage-meter.md): token counts as the provider reported them, times the listed price. `examples/usage-meter/verify.py` does it for the DeepSeek rows of a `meta.json`.

`nib`'s transcript, meter and edit history are plain files under `.nib/agents/<name>/`, so you can check cost, cache hits and every change to the conversation of your own runs ([pricing-and-caching.md](pricing-and-caching.md), [context-and-swarms.md](context-and-swarms.md)).

## Program

Every change runs `cargo clippy` with warnings as errors and the tests on Linux, macOS and Windows ([ci.yml](../.github/workflows/ci.yml)). The tests use scripted model replies; they show that the program does what it says, not that a model solves more tasks with it.

`bench/compare.sh` measures how fast the program starts, beside `sh`, `python3` and `node`. That is start time only and says nothing about solving tasks.

## What we do not claim

- That `nib` solves more tasks than other tools, or costs less for the same result.
- That a saving measured with one provider's prices holds for another. The 99.6% in [usage-meter.md](usage-meter.md) comes from a provider that charges nothing for cached input.
