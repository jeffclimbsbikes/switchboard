# The network tests

A main machine `homeserver` and a `workstation`, both with the accounts alex and sam, on Docker networks of their own.
Every scenario gets its own machines, so they all run at once. The scenarios are in `crates/network-tests`; they drive
the engines with `docker exec`, their command lines, their control sockets and a real MCP client. They use the `fake`
agent and need no model. Docker is all you need.

    make network-test                      # everything
    ONLY=pairing,door make network-test    # some of it
    MAC=1 make network-test                # this Mac joins as `mini`, natively (needs Rust)
    ENGINE=ts make network-test            # the TypeScript engine, to check the rig; what it lacks fails
    BLACKBOX_MODEL_URL=http://host.docker.internal:11434 BLACKBOX_MODEL=… make network-test-model

| Scenario                              | Promise                                                                                |
| ------------------------------------- | -------------------------------------------------------------------------------------- |
| `rig`                                 | the machines themselves: two accounts, names, pause, disconnect, a relay in the middle |
| `setup`                               | from nothing over a terminal without a person                                          |
| `pairing`                             | two people pair at once and see only their own                                         |
| `door`                                | the front door: real OAuth, forged headers, the unlisted, removal                      |
| `walls`                               | the other account reads nothing and cannot connect                                     |
| `attack`                              | a relay, wrong codes and a stranger                                                    |
| `life-pause`, `life-cut`, `life-kill` | paused, cut off, killed mid-turn: nothing lost or twice                                |
| `upgrade`                             | a state directory of the TypeScript engine 0.1.0 (`fixtures/`)                         |
| `memory`                              | under 30 MB idle, after start and after 50 sessions                                    |

Builds get two CPUs and each machine half of one (`RIG_BUILD_CPUS`, `RIG_MACHINE_CPUS`, `RIG_RUNNER_CPUS`).

Images are built once; cargo keeps its downloads in `switchboard-cargo-registry` and its build in
`switchboard-rig-target` (`SWITCHBOARD_RIG_TARGET` to change). Everything else is removed after each run.

`FIXTURE=1 test/network/run.sh` wrote `fixtures/` with the TypeScript engine. `compose.yaml` is written out in full; a
new scenario needs its machines there.
