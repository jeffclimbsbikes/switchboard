# AGENTS.md

Instructions for coding agents working in this repository. `CLAUDE.md` is a
symlink to this file.

## What this is

switchboard is an MCP server that lets a chat client (claude.ai, Claude Desktop,
voice) start, steer, answer and resume real coding-agent sessions (Claude Code,
OpenCode or any ACP agent) on computers you control. It is one Rust program,
with a Swift menu bar app for the Mac. What and why: `README.md`. Parts and code
rules: `docs/engine.md`. Decisions: `docs/NOTES.md`. Design of the app, machines
and people: `docs/design/app/`.

This repository is **public and generic**. Never add personal names, emails,
domains, hostnames, IPs, account IDs or details of anyone's own deployment to
code, tests, docs or examples; history keeps them. Use alex, sam, example.com,
mini, homeserver. Deployment-specific config belongs in the deployer's own repo.

## Layout

- `crates/engine/`: the program `switchboard`. `src/` by part is in
  `docs/engine.md`; `examples/` are stand-ins for Claude Code and an ACP agent.
- `crates/claude-driver/`: a library that runs Claude Code
  (`docs/claude-driver.md`).
- `crates/blackbox/`: tests that drive the built program from outside, and
  `contract.json`, what a client sees.
- `crates/network-tests/`: several machines and accounts in Docker
  (`test/network/README.md`).
- `test/`: `door/` (front door with real accounts), `linux-setup/` (`setup` and the
  service under real systemd), `network/`, `fixtures/`
  (also read by the Swift tests).
- `macos/`: the menu bar app (`macos/README.md`). It talks to the engine only
  through the control socket (`docs/control-socket.md`) and the command line.
- `packaging/`: release builds, the Mac signing script, Homebrew, the Linux
  tarball and service.
- `switchboard.example.toml`: the reference for settings. A test parses it,
  as shipped and with every commented key on.

## Checks

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test                      # includes the black-box suite
docker compose -p <name> run --rm check && docker compose -p <name> down -v
make network-test               # ONLY=pairing,door for some of it
test/door/run.sh
test/linux-setup/run.sh
```

`check` runs format, clippy and tests on Linux, including the full-disk tests
that need a small mounted disk. Run the network and door tests when linking,
the front door, setup or recovery changes, and
the Linux setup test when `setup`, `stdio` or the unit do. Read the real exit code; don't pipe
test output through `tail` and trust it.

- **Black-box suite** alone: `cargo build -p switchboard && cargo test -p
  blackbox --test blackbox`. `SWITCHBOARD_BIN` tests another program (a
  package, the app's). After an intended change to the tools, schemas or MCP
  instructions, run it with `UPDATE_CONTRACT=1` and review the diff of
  `crates/blackbox/contract.json`.
- **Real model tests** (`cargo test -p blackbox --test agents`, Compose service
  `agents`): a real Claude Code on a model served by Ollama, never a scripted
  one. Skipped without `BLACKBOX_MODEL_URL` and `BLACKBOX_MODEL`. Model credit
  is scarce, so run them only when a change needs it. Assert on files, tool
  events and states, never on the model's words.
- **Swift:** `swift test --package-path macos`; add
  `SWITCHBOARD_BIN="$PWD/target/debug/switchboard"` to test against the real
  engine. `macos/.build/debug/Switchboard --snapshot <dir>` draws every screen
  to PNG without showing anything. `--windows` opens real windows and a menu bar
  item on the screen of whoever runs it, so only CI runs it.
- **Packaging:** `packaging/engine.sh <darwin-arm64|linux-x64|linux-arm64>
  <empty dir>` makes the program and its licences as a release does, and
  `packaging/smoke.sh <switchboard>` starts and stops it in a home of its own.
  CI also runs shellcheck and actionlint.

## Working rules

- Keep the tool surface small and the contracts between parts (`types.rs`,
  `api.rs`, `drivers/mod.rs`, `link/mod.rs`) stable.
- New behaviour comes with tests of the public surface, with the `fake` agent
  or the stand-ins rather than a model.
- Tests use real SQLite, sockets and processes. They listen only on 127.0.0.1
  (or inside their own Docker network) and keep their state in scratch
  directories, never in the person's own config.
- **Compose:** tests reach services by name and publish no ports; each run has
  its own project name (`docker compose -p`) and throwaway volumes, except the
  cargo caches, which all runs share. Stop only your own project.
- Docs change with the code: `README.md` for what a person sees,
  `switchboard.example.toml` for settings, the part's file in `docs/`, and
  `docs/NOTES.md` for a decision and its reason.
