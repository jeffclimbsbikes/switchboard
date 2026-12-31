# AGENTS.md

Instructions for coding agents working in this repository. `CLAUDE.md` is a
symlink to this file.

## What this is

switchboard is an MCP server that lets a chat client (claude.ai, Claude Desktop,
voice) start, steer, answer and resume real coding-agent sessions (Claude Code
through `switchboard-claude`, OpenCode or any ACP agent) on a machine you control.
What and why: `README.md`. Design, diagrams and decisions:
`docs/design/site/index.html` and `docs/NOTES.md`.

This repository is **public and generic**. Never add personal names, emails,
domains, hostnames, IPs, account IDs or details of anyone's own deployment to
code, tests, docs or examples. Deployment-specific config belongs in the
deployer's own repo, not here.

## Layout

- `src/core/`: session manager, store (node:sqlite), answers/requests broker,
  policy (per-user access), usage, archive and history, notifier.
- `src/drivers/`: the `Driver` contract (`driver.ts`) and its implementations:
  Claude Code (`claude.ts`, which runs the Rust program in `crates/claude-driver`; contract and
  wire protocol in `docs/claude-driver.md`), ACP (`acp.ts`), `fake.ts` for tests,
  `run-as.ts` for running an agent as another Unix user.
- `crates/claude-driver/`: `switchboard-claude`, the first piece of the Rust engine.
- `src/mcp/server.ts`: the MCP tool surface and the instructions sent to clients.
- `src/http/`: Streamable HTTP transport, OAuth 2.1 authorization server
  (`auth/`), dashboard (`dashboard/`).
- `src/control/`: the control socket (`docs/control-socket.md`) and the commands beside it (`status`, `init`,
  `paths`), the checks `check` shares, and the service `PATH`.
- `src/cli.ts`: `serve`, `stdio`, `check`, `status`, `init`, `paths`, `grants`, `archive`.
- `test/`: vitest suites plus fixtures (fake Claude, fake ACP agent, fake sudo,
  fake Claude login). Live tests are skipped unless explicitly enabled.

## Working rules

- Keep the tool surface small and the contracts in `src/types.ts`,
  `src/drivers/driver.ts` and `src/core/api.ts` stable; changes are additive.
- New behaviour comes with tests against the public surface (MCP tools,
  `SessionManagerApi`, driver contract), using the fakes rather than real agents.
- Record notable design decisions in `docs/NOTES.md`; update `README.md` when the
  tool surface or configuration changes, and the design site if it lists them.
- Before declaring work done, run `npm run check` (biome lint, `tsc --noEmit`,
  vitest) and read the real exit code; don't pipe test output through `tail`.
- `npm run build` compiles to `dist/`.
- `test/blackbox/` drives the built program from outside (command line, config,
  HTTP, peer API, signals) and imports nothing from `src/`, so another engine
  can be held to it: `npm run build && npm run test:blackbox`, with
  `SWITCHBOARD_BIN` to test a different program. It needs no model. The disk-full
  tests only run in Compose: `docker compose -p <name> run --rm blackbox` (or
  `check`), then `docker compose -p <name> down -v`. After an intended change to
  the tools, schemas or instructions, update `crates/blackbox/contract.json` with
  `npm run test:blackbox:contract` and review its diff.
- `crates/blackbox/` is the same suite in Rust, which stays when Node goes: `cargo build -p switchboard &&
  cargo test -p blackbox --test blackbox` (`SWITCHBOARD_BIN` for another program, `UPDATE_CONTRACT=1` to rewrite
  `contract.json`); with the disk-full tests on Linux, `docker compose -p <name> run --rm blackbox-rs`. Its
  `agents` target (Compose service `agents-rs`) is the real-model half.
- `test/blackbox/agents/` is the other half: a real Claude Code on a real model
  served by Ollama, never a scripted or recorded one. Run
  `npm run build && npm run test:blackbox:agents` with `BLACKBOX_MODEL_URL` and
  `BLACKBOX_MODEL` set (without them it is skipped), or the Compose service
  `agents`. Assert on files, tool events and states, never on the model's words.
