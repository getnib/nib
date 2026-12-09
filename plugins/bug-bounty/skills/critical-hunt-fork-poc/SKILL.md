---
name: critical-hunt-fork-poc
description: Verify critical findings on live-state forks against deployed source and real entry points, with an honest-input control and zero mocks.
---
# Critical hunt fork PoC

Never claim a critical vulnerability from static reading alone or against simplified mocks. Prove it against real deployed state.

1. **Pin real targets:** Record the exact repository commit, deployed contract/service address, and recent block height (never query pruned ancient blocks; fetch fresh state on an archive or current RPC).
2. **Fork real state:** Write a test that forks live state or runs the exact compiled binary against real dependencies—zero stubbed contracts, zero mocked security gates, zero re-implemented logic. Never write vacuous `require(true)` / `assertTrue(true)` checks or stub PoCs that make zero real calls into the deployed target.
3. **Drive real entry points:** Execute the attack path exclusively through public entry points an untrusted caller can invoke, using realistic initial balances, permissions, and sequence steps. Respect real caller and forwarding checks (such as ERC-2771 `_msgSender()` or Safe `FallbackManager` `msg.sender == safe` guards): never prank a trusted forwarder, proxy, or Safe directly to simulate an external caller.
4. **Run an honest control:** Include a paired control test executing normal intended inputs against the exact same forked target; if the control also fails, the PoC proves nothing.
5. **Prove end-state impact:** Assert concrete state diffs from real target execution (balance drain, privilege escalation, unauthorized state write, or persistent denial of service—not tautological true assertions), and save the exact command plus full raw output.
