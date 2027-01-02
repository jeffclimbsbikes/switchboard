# Switchboard as an installable app: spec

Single source of truth for `index.html` and every diagram in `diagrams/`. As of 2026-12-31.
Status: build steps 1 to 8 are done. The released 0.1.0 is step 5; steps 6 to 8 come with the next release. Generic on purpose: no names, hosts or details of any one deployment.

## Goal

One command installs switchboard. On a Mac it is a signed app that shows up under its own name in Privacy &
Security. On Linux it is a background service. It starts at login, comes back after a crash and stays small.

## Decided

1. Order: see Build order. The Rust engine comes before pairing, terminal setup and the native dashboard.
2. The engine is a separate program from the menu bar app. Swapping its language must not change the app.
3. The config file `~/.config/switchboard/config.toml` stays the one place for settings. Setup writes it when
   there is none. After that people (or their provisioning tools) edit it.
4. Signing happens on GitHub-hosted macOS runners. No self-hosted runner on a public repo.
5. After a reboot a Mac with FileVault on waits for its owner to log in. That is accepted; disk encryption stays on.
6. Linux installs that run from a clone keep working until they move to the package. Building needs Rust.

## Components (use these exact names)

| Name | Role | What it is |
|---|---|---|
| **Menu bar app** | strong | Swift, SwiftUI. `Switchboard.app` itself. Shows state, runs first-run setup, registers the engine. No Dock icon. Quitting it does not stop the engine. |
| **Engine** | strong | The switchboard server: sessions, MCP, dashboard, machines. Registered as a background item with `SMAppService`, run by launchd. |
| **Launcher** | soft | Only in the released 0.1.0: a tiny signed program that starts the bundled Node. Now the engine is one program, `Contents/Helpers/switchboard`, signed under the same identifier. |
| **Control socket** | soft | `~/.local/state/switchboard/control.sock`, mode 0600, HTTP + JSON. How the menu bar app and the `switchboard` command talk to the engine. Works even where the web listener is off. |
| **launchd** | mid | macOS service manager. Starts the engine at login and restarts it after a crash (at most once per 10 s). |
| **Agents** | mid | Claude Code, OpenCode: the copies already installed on the machine. Never bundled. |
| **Clients** | quiet | Claude on phone, desktop or voice, any MCP client; a main switchboard on another machine. |
| **State** | plain | SQLite in `~/.local/state/switchboard/`. |
| **Config** | plain | `~/.config/switchboard/config.toml`. |

Bundle id `io.github.jeffclimbsbikes.switchboard`, engine label `io.github.jeffclimbsbikes.switchboard.engine`.
Both are fixed before the first release: macOS ties permissions to them.
Mac: Apple silicon, macOS 14 or later. Linux: arm64 and x86_64.

## Control socket messages

| Call | Returns / does |
|---|---|
| `GET /v1/status` | version, uptime, state, session counts, sessions that need an answer, peers, dashboard URL if the web listener is on |
| `GET /v1/events` | stream of the same, on change |
| `GET /v1/checks` | each agent found and signed in, each workspace present, Full Disk Access granted or missing (tested by the engine itself) |
| `POST /v1/restart` | finish running turns, then exit; launchd starts it again |

## Diagram 01-overview: the whole system on a Mac (D2)

Question: what are the parts and how do they connect?
- Lane "Clients" (quiet): "Claude" (phone, desktop, voice), "Main switchboard" (optional, another machine).
- Lane-strong "Switchboard.app (signed, one name in Privacy & Security)": Menu bar app (strong), Engine (strong).
- Lane "macOS": launchd (mid).
- Lane "Already on the machine": Claude Code (mid), OpenCode (mid).
- Lane "Your files": Config (plain), State (plain), "Workspaces" (plain), "Messages, Mail" (plain, support text "only with Full Disk Access").
- Edges: Claude -> Engine "MCP"; Main switchboard <-> Engine "stays connected"; Menu bar app -> Engine "control socket";
  Menu bar app -> launchd "registers"; launchd -> Engine "starts, restarts"; Engine -> Claude Code "starts"; Engine -> OpenCode "starts";
  Engine -> Config "reads"; Engine -> State "reads, writes"; Claude Code -> Workspaces "edits"; Claude Code -> Messages, Mail "reads".

## Diagram 02-full-disk-access: who gets the permission (D2)

Question: whose name gets Full Disk Access, before and with the app? Two mirrored rows on the same grid.
- Lane "Before": launchd (mid) -> "node" (plain, "a bare copy of Node") -> Claude Code (mid) -> Messages (plain).
  Note card: "The switch in System Settings says node".
- Lane-strong "With the app": launchd (mid) -> Engine (strong, "signed as Switchboard") -> Claude Code (mid) -> Messages (plain).
  Note card: "The switch says Switchboard".
- The last hop in "With the app", Claude Code -> Messages, is a plain edge labeled "works", as in "Before" (tested, see Honest limits).

## Figures 3 to 6: the screens

Real screenshots with sample data in `screens/`, from `Switchboard --snapshot` (see `macos/README.md`), the light ones:
`menu.png` (`menu-running`), `setup.png` (`setup-4-turn-on`), `settings.png` (`settings-on`), `setup-ready.png`
(`setup-8-ready`), `code.png` (`control-2-code`), `allow.png` (`control-4-request`), `dashboard.png` (`dashboard-question`).
Take them again when a screen changes. The terminal panels in figures 4 and 5 are mockups written in `index.html`.

## Diagram 04-staying-up: engine states (D2)

Question: what keeps it running, and when does it stop? States: "Off" (quiet, start state, "nobody logged in"),
"Starting" (soft), "Running" (strong), "Finishing up" (soft, "turns finish, new messages queue"), "Waiting for approval" (plain, "Login Items switch is off").
- Off -> Starting "you log in"; Starting -> Running "ready, cut-off sessions carry on"; Running -> Starting "crash: launchd restarts it";
  Running -> Finishing up "restart, upgrade or logout"; Finishing up -> Starting "restart, upgrade"; Finishing up -> Off "logout, shutdown";
  Starting -> Waiting for approval "not allowed yet"; Waiting for approval -> Starting "you allow it".
- Locking the screen changes nothing (caption, not a state).

## Diagram 05-upgrade: what happens on brew upgrade (D2 sequence)

Question: what happens to running work? Lifelines: You, Homebrew, Menu bar app, launchd, Engine, Agents.
1. You -> Homebrew: brew upgrade
2. Homebrew -> Menu bar app: quit
3. Homebrew -> launchd: stop the engine
4. launchd -> Engine: SIGTERM, up to 60 s
5. Engine -> Agents: let turns finish
6. Engine -> Engine: mark cut-off turns "carry on"
7. Homebrew -> Homebrew: replace Switchboard.app
8. Homebrew -> Menu bar app: open the new version
9. Menu bar app -> launchd: register the engine again
10. launchd -> Engine: start
11. Engine -> Agents: resume cut-off sessions
Tested on a Mac with a signed build on 2026-12-31.

## Diagram 06-release: from a tag to brew install (D2)

Question: how does a release get to people?
- "Tag v1.2.3" (quiet) -> lane-strong "GitHub Actions": "Preflight" (soft, "tag matches the version, secrets are set") -> two parallel paths:
  "Build Switchboard.app" (strong, "macOS runner, Swift tests") -> "Sign, notarize, staple" (strong, "Developer ID, protected environment") -> "Black-box tests" (soft, "against the signed app"); and "Build Linux package" (soft, "tests, arm64, x86_64") -> "Smoke test" (soft, "old and new distros").
- Both -> "GitHub Release" (mid, "DMG and tarballs") -> "Homebrew tap" (mid, "cask and formula, updated by the workflow").
- Homebrew tap -> lane "Mac": "brew install --cask" (quiet, "menu bar app + engine"); -> lane "Linux": "brew install" (quiet, "engine as a systemd user service").

## Diagram 07-tests: how it is tested (D2)

Question: how do we know it works?
- "Black-box tests" (strong, "start the real program, act like a client") -> "Engine under test" lane with "Engine" (strong, "the built program or a package").
- Tests reach it only by lane "Outside surfaces": "MCP over HTTP with sign-in", "Machine link, mutual TLS, pinned keys", "Control socket", "Command line" (all soft).
- Engine -> "Stand-in agents" (mid, "most tests, no model"), "Real Claude Code" (mid, "a separate group, on a cheap real model") and "State on disk" (plain, "SQLite, reopened after every kill").
- Note card listing what they do: "kill -9 mid-turn, stop twice, full disk, many clients, a machine that drops and returns, a state directory written by 0.1.0".

## Black-box tests: what is covered

Kill at points of a turn and of queue delivery, then reopen the same database: nothing lost, nothing delivered twice.
Graceful stop and second signal. OAuth end to end. Many clients on one session. A connected machine down and back. Disk full.
Tool schemas and results compared as data (`crates/blackbox/contract.json`). The Rust engine passed the suite the TypeScript
engine passed. Most of the suite uses stand-in agents; the tests in `tests/agents` run a real Claude Code on a cheap real model.
Several machines and accounts run in Docker (`test/network/README.md`), which also opens a state directory written by 0.1.0.
The suite takes the program to test as a parameter (`SWITCHBOARD_BIN`), runs in Docker Compose on Linux and natively on a Mac.

## Agents that give way (option, off by default)

On a machine that also runs something more important, such as a local AI model, agents and everything they start
(builds, tests) can run at a lower priority. The engine itself stays at normal priority, so it answers quickly.
Nothing is paused or stopped. It is one key of an agent in the config, `background = true`, applied by the engine each time it
starts that agent, resumed sessions included.

On a Mac it means macOS background mode (what `taskpolicy -b` sets), not a nice number. Measured on an M6 Mac mini on
2026-12-30 with a 9B model: it writes 23 to 24 tokens a second alone; 9 next to twelve memory-heavy processes, and nice 20 changes
nothing; 18 when those run in background mode. The cost: a build took about 5 times as long in background mode (one rough run),
and macOS slows disk and network access too. An ordinary build at normal priority slowed the model by about 12%.

On Linux it is nice 19, which also lowers the disk priority where the I/O scheduler has one. Nice only weighs against processes
in the same control group, so next to another systemd service it may change little: give the more important service a higher
`CPUWeight`. The effect on Linux is not measured, and neither is how a Claude Code session feels in background mode.

## Setup, in a terminal or a window

- `switchboard setup` asks for folders, agents, an email, whether to run in the background and whether another switchboard
  should control this one. The Mac window does the same through the command line and the control socket. Running it again
  changes nothing that is already right.
- It is interactive only when stdin and stdout are a terminal. Otherwise every answer comes from an option and a missing one is an
  error. `NO_COLOR` and a dumb terminal get plain text. The code is asked for or read from stdin, not passed as an argument.
- Homebrew does not let a cask open its app after an install (its `postflight_steps` run without that right), so the install line in
  the README ends with `open /Applications/Switchboard.app`, and the cask says so too. By path: macOS does not know a
  new app by name at once. The first run shows setup.

## Connecting machines

- Every switchboard is the same program and works alone. The **main** one is upstream: it can run agents on the machines below it.
  Control goes down only. Progress, questions and answers go up on the same connection. Screens always say who controls whom,
  never just "connect". A machine has at most one main one. Machines can be chained to any depth: see "Any depth".
- **The main one dials.** It has to reach the downstream machines; they never need to reach it. There is no second way around.
- The downstream machine shows its addresses, only ones that lead to it, and a code: 12 characters, 60 random bits, one use, 10 minutes. Wrong tries are slowed down, and 1000 end it.
  It listens from then on. On the main one, "Control another machine" in the Mac app or the web dashboard, or
  `switchboard add` in a terminal, asks for both.
- Then the downstream machine shows who is asking and which switchboard, and nothing happens until someone there allows it. So a
  main one can never add a machine by itself.
- Each side makes a long-term key once. Both prove they know the code with an HMAC over both public keys and the certificate
  actually seen, the dialing side first, so the code never travels and a relay in the middle fails. After that both sides pin the
  other's key and accept nothing else. No certificate authority, nothing expires.
- The main one keeps the connection open and dials again with growing pauses when it drops. Both sides keep working meanwhile.
  The downstream address should be a name that stays the same, such as its `.local` name. When it did change, adding the machine again
  at the new one is enough: its key says that it is the same.
- Pairing that is cut short, by a lost connection or a restart on either side, leaves both sides paired or clean. See `docs/link.md`.
- An agent is `machine/agent` on the main one (`mini/claude`) and just `claude` on its own machine. `/` is not allowed in ids today,
  so the names cannot clash. Two machines cannot have the same name.
- Before connecting, setup says plainly who will be able to run agents on this machine, and that nobody else can.
- A connected machine learns the names of the others and whether they are online, and nothing more.
- `switchboard machines` lists them, `switchboard machines remove <name>` forgets one. Either side can do it.
- This replaces `[[peers]]`, `[peer_server]` and hand-made certificates.

## Any depth

Status: built and tested 2027-01-01.

Question: laptop controls homeserver, homeserver controls workstation, workstation controls studio. How does the laptop run an agent on
studio, which it cannot reach and has no key for?

**The rule: a switchboard offers the one above it everything it can use itself**, its own agents and those of the machines below
it. Nothing else is new. Each link is the same link, so a chain of four works like a chain of two.

- **Names are paths.** Studio's `claude` is `studio/claude` on workstation, `workstation/studio/claude` on homeserver and
  `homeserver/workstation/studio/claude` on the laptop. Each machine takes its own part off the front and passes the rest on. The same
  goes for workspaces, accounts and sessions. Nobody needs a map of the whole.
- **Keys stay between neighbours.** The laptop has homeserver's key and no other. Every machine checks only who is directly above it.
- **A yes covers the whole chain above.** Allowing homeserver also allows whoever controls homeserver, now or later. The question says so,
  and names them. There is no switch to forbid it, because it would not hold: whoever controls homeserver can run any command as that
  account there, and so use homeserver's own link. A switch that looks safe and is not would be worse than none.
- **Every machine shows who is above it, all the way up**, kept current over the same connection. Someone new at the top is announced on
  every machine below. `control leave` on any machine cuts off everything above it at once.
- **No loops.** The list of who is above carries each switchboard's key hash. One that finds itself in it refuses that pairing, and
  offers nothing from a link that closes a ring, in case two were made at the same moment. Each machine has one main one, so there is never
  a second way to the same machine.
- **Each person has their own chain**, from their account to their account. Nothing crosses to another person at any depth.
- **A cut in the middle** marks everything beyond it as away on the machines above and names the link that is down. Below the cut
  work goes on. When it is back, what happened meanwhile arrives once,
  unless a switchboard on the way restarted while the one above it was away: then the notice is gone, the session still shows.
- **Nothing runs twice.** A machine in the middle passes a request on once and never repeats it by itself. If the answer is lost, the one who asked is
  told that it may have happened, as with one link.
- **Time shrinks on the way down.** A request says how long its sender will still wait, and each machine passes on a little less.
  So an inner machine never starts something after the outer one gave up.
- **No fixed depth.** What ends it is the length of a name, 1 KB for a whole path, and that each link adds a little delay. Limits on how much
  one link may list count everything beyond it.
- **Programs** (`[machine_clients]`) may use agents at any depth, by full name, if they are listed for them. A program from above sees only
  the sessions it started, on every machine on the way.

What a machine in the middle can do: read and change everything that passes through it, and speak for the machines beyond it. It is the same trust as
controlling them directly, which it does. Put the machine you trust most at the top of what matters most.

**How it is tested**, in the Docker network, on four networks where each machine can reach only its neighbour:

1. `laptop -> homeserver -> workstation -> studio`. From the laptop: run an agent on studio, answer its question, send it a file, stop it, find it in history.
   Studio never sees a connection from anyone but workstation.
2. Use homeserver and workstation directly at the same time. Each sees itself and what is below it, and nothing above it but names.
3. Cut, pause and kill the middle during a turn on studio. Nothing is lost, nothing runs twice, and the laptop says which link is down.
4. Close the ring (studio controls laptop): refused. Both halves at the same moment: no loop.
5. Sam has a chain over the same four computers. Neither sees the other's at any depth.
6. Studio leaves: the laptop loses studio at once and keeps the rest.
7. A chain of eight, to measure the delay and the memory each link adds: about 8 ms and nothing worth counting (an engine stays at 12 MB).

## People and access

Question: several people share the main machine and the others. Who may reach what?

- **One switchboard per person per computer**, always in that person's own operating system account, on Linux and Mac alike. The
  program is installed once. An engine only ever acts as the account it runs in, so `run_as` goes away.
- **Front door.** One public address (MCP, OAuth, web dashboard). It signs a person in, looks up their email in a list only an
  administrator can write (email to account on this computer), and passes the request to that account's engine over a local Unix
  socket. It runs as its own unprivileged account and holds no agents, files or keys to other machines. Unknown email: refused.
  Today an email that is not listed may use everything; that ends.
- The two ends of that socket check each other by operating system account: the engine accepts only its own account and the front
  door's, the front door accepts only a socket owned by the account it looked up.
- One person only: no separate front door, the engine signs its owner in itself.
- **Upstream and downstream are per person.** Alex's engine on the main machine is paired with Alex's engines elsewhere and holds
  those keys. Sam's engine has no key that opens them. A chain is one person's from end to end.
- `switchboard add` in a terminal acts for the account it runs in. Its owner's email is asked once in setup, so the downstream
  machine can show who will control it.
- Programs that connect without a person (`[machine_clients]`) belong to one account and reach only that account's engine.
- Names resolve inside a person's own switchboard, so everyone can have `mini/claude`.
- Two engines on one computer must not fight over a port: setup picks a free one, and the address it shows includes the port when
  it is not the usual one.
- A Mac engine runs while its person is logged in, also in the background.
- After an app update every engine on that computer notices that its program was replaced and restarts once its turns are done,
  not only the one of the person who updated. It waits until the new program is complete, runs and accepts the config.
- **Limits, stated on the page:** an administrator of a computer can enter every account on it, and whoever controls the front
  door can act as anyone it knows.
- Front door setup on a Mac is only tested against a simulated computer.
- Tests, with two real accounts: each person starts and sees only their own; asking for the other's agent, session, history or
  attachment by exact name fails like one that does not exist; the front door cannot read either account's files; an engine
  refuses a local connection from the other account; removing a person or a machine ends access at once.

## Diagram 08-machines: the machines (D2)

Left: each person's laptop and phone, with their own Claude account. Middle: homeserver, the main one. Right: workstation (Linux)
and mini (Mac). Every computer shows an account for each person.

## Diagram 09-accounts: the walls between people (D2)

Rows are people, columns are computers. Outer box: a computer. Colored box: one person's account with that person's switchboard,
Claude login, files, and on the main one the keys to their other machines. A dashed line between accounts: the operating system.
Lines keep a person's color from their device to their last machine and never cross.

## Diagram 10-test-network: the machines the tests use (D2)

For the README and `test/network/README.md`. homeserver and workstation, each with alex's and sam's switchboard; the main ones control
the ones on workstation. An intruder attacks. A real Mac joins as `mini` with `MAC=1`.

## Diagram 11-any-depth: how a name travels (D2)

laptop, homeserver, workstation, studio in a row, each controlling the next. Each box shows what that machine calls studio's agent.

## Diagram 12-link-cut: a cut in the middle (D2)

The same four. The link between homeserver and workstation is down: everything beyond it shows as away on the laptop and goes on working.

## Mac windows

- The dashboard is a native SwiftUI window fed by the control socket: sessions, their conversations,
  answering, sending, and the machines. No web view. The web dashboard stays on the main switchboard, for phones.
  On Linux `switchboard status` shows the same in the terminal.
- The menu bar menu closes when it opens a window and shows no shortcuts. The windows have the usual ones.

## The Rust engine

It passed the suite the TypeScript engine passed, opens its database and idles at about 10 MB of memory (the TypeScript engine: 83 to
130 MB). Not carried over: agents over SSH (`host`), hand-made peer certificates
and `peers import`. Connected machines are updated together, so it does not talk to older peers.
The Mac app itself stays in Swift: it is small, and the menu bar, login item and windows are Apple's own interfaces.
It talks to the engine only through the control socket and the command line.

## Honest limits

- Full Disk Access through the app is proven with a small signed test app (Apple silicon, macOS 27.3, 2026-12-30): one
  "Switchboard" switch let the engine's Node, its shell, and new and resumed Claude Code sessions read Messages, and a
  changed build kept it. Not tested: a reboot, reading Messages with the released app, and whether
  the permission given to 0.1.0 still holds for the Rust engine.
- An engine whose app was replaced and deleted keeps running until nothing is running, but macOS can no longer check its signature.
  Whether its agents keep Full Disk Access until then is not tested, nor is this restart with a signed app under launchd.
- macOS gives a background item at most 60 s to stop; Linux waits up to 10 minutes. Longer turns are cut and carry on after the restart.
- Nothing runs before login, because Claude Code's sign-in lives in the login keychain.
- Sign-in happens in Claude Code itself. Anthropic does not let other apps offer claude.ai login.
- Moving from an older setup means granting Full Disk Access once more, to Switchboard. Later updates keep it.
- Linux: `switchboard setup` makes it a systemd user service; a machine nobody logs in to needs lingering turned on once.

## Build order

| Step | What works at the end |
|---|---|
| 1. Permission proof (done) | A tiny signed app starts Claude Code, new and resumed, and it can read Messages. |
| 2. Black-box tests (done) | The real program is started, killed and restarted by tests, and the TypeScript engine passes. Fixed: tasks lost in a crash, two servers on one state, leftover agents. |
| 3. App version 1 (done) | Menu bar, first run, automatic signed releases. |
| 4. Rust: Claude Code driver (done) | Approvals, questions, interrupt and resume work from Rust against a real Claude Code. |
| 5. 0.1.0 (done) | One brew command installs it on a Mac or Linux. |
| 6. Rust engine (done) | Same suite passes; the engine is swapped inside the app and the Linux package. No Node anywhere. |
| 7. Setup and pairing (done) | `switchboard setup` and `switchboard add` work over SSH, and the Mac window does the same. |
| 8. Native windows (done) | Dashboard with the map of machines, and the menu fixes from the first real install. |
| 9. Any depth (next) | The laptop runs an agent on a machine three links away, and the Docker network proves it. |
| 10. Move over | The main machine first, then the ones that connect to it. The version stays 0.1.0 until others use it. |

Later: in-app updates, a full settings editor, Intel Macs.

## Sources

- switchboard `main` at 4fe885b, read and measured 2026-12-30 (653 tests, 90% of lines; 588 MB to 1.1 GB installed; 100 to 130 MB of memory)
- https://developer.apple.com/documentation/servicemanagement/smappservice
- https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements
- https://support.apple.com/en-us/102316 (automatic login and FileVault)
- https://github.com/anthropics/claude-code/issues/112781 (resumed session loses Full Disk Access)
- https://code.claude.com/docs/en/agent-sdk/overview and https://code.claude.com/docs/en/legal-and-compliance
- https://docs.github.com/en/actions/reference/security/secure-use
- https://docs.brew.sh/Cask-Cookbook
- Secretarybird's cask and release script: https://github.com/jacobcbeaudin/secretarybird
