# The network tests

A main machine `homeserver` and a `workstation`, both with the accounts alex and sam, on Docker networks of their own; for the chains
also a `laptop` above them and a `studio` below.
Every scenario gets its own machines, so they all run at once. The scenarios are in `crates/network-tests`; they drive
the engines with `docker exec`, their command lines, their control sockets and a real MCP client. They use the `fake`
agent and need no model. Docker is all you need.

![The machines](../../docs/design/app/diagrams/10-test-network.svg)

    make network-test                      # everything
    ONLY=pairing,door make network-test    # some of it
    MAC=1 make network-test                # this Mac joins as `mini`, natively (needs Rust)
    BLACKBOX_MODEL_URL=http://host.docker.internal:11434 BLACKBOX_MODEL=… make network-test-model

| Scenario                                 | Promise                                                                                                                             |
| ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `rig`                                    | the machines themselves: two accounts, names, pause, disconnect, a relay in the middle                                              |
| `setup`                                  | from nothing over a terminal without a person                                                                                       |
| `pairing`                                | two people pair at once and see only their own                                                                                      |
| `found`                                  | the address is right as printed: two people on one computer, no settings; with a `.local` name service too                          |
| `pair-cut`                               | the connection breaks, and goes silent, during the wait for the yes: the yes still arrives                                          |
| `pair-kill`                              | either side killed while pairing: both clean, and the next try works                                                                |
| `moved`                                  | a machine gets another address and a stranger its old one: added again by its key, without a code                                   |
| `door`                                   | the front door: real OAuth, forged headers, the unlisted, removal                                                                   |
| `walls`                                  | the other account reads nothing and cannot connect                                                                                  |
| `attack`                                 | a relay, wrong codes and a stranger                                                                                                 |
| `life-pause`, `life-cut`, `life-kill`    | paused, cut off, killed mid-turn: nothing lost or twice                                                                             |
| `upgrade`                                | a state directory written by the released 0.1.0 (`fixtures/`)                                                                       |
| `chain`                                  | `laptop` → `homeserver` → `workstation` → `studio`: the top does everything on the last, all four used at once, the last one leaves |
| `chain-cut`, `chain-pause`, `chain-kill` | a fault in the middle: the top names the link, work below goes on and arrives once; killed with a message on its way                |
| `chain-ring`                             | a ring closed from both sides at once passes nothing on and opens again; the last one may not control the first                     |
| `chain-people`                           | two people with a chain each over the same four machines                                                                            |
| `chain-long`                             | eight in a row: the delay per link and the memory of each                                                                           |
| `memory`                                 | under 30 MB idle, after start and after 50 sessions                                                                                 |

In `chain` and the three with a fault, each link is an `internal` network of its own with two machines on it, so the laptop cannot
open a connection to workstation or studio at all; `chain` tries every address from every machine before anything else. All four pair
from the top down. Workstation has no `[archive]`, because history has to come through a machine that keeps none. The fake agent counts
its own turns, which shows that nothing ran twice, and a notify command on the laptop writes down each thing its person was told.

Builds get two CPUs and each machine half of one (`RIG_BUILD_CPUS`, `RIG_MACHINE_CPUS`, `RIG_RUNNER_CPUS`).

Images are built once; cargo keeps its downloads in `switchboard-cargo-registry` and its build in
`switchboard-rig-target` (`SWITCHBOARD_RIG_TARGET` to change; `RIG_PROJECT` and `RIG_IMAGE` name the projects and images, to keep two checkouts apart). Everything else is removed after each run.

`fixtures/` was written by the released 0.1.0, the TypeScript engine; it does not change any more. `compose.yaml` is written out in full; a
new scenario needs its machines there.
