# The engine

One Rust program, `switchboard` (`crates/engine`). One engine runs per person per computer, as that person's account.
Why: `docs/design/app/architecture.md`, "People and access" and "The Rust engine". Until it is done, `src/*.ts` is the
reference for behaviour and wording: same tools, same JSON, same sentences, same database.

## Parts

| Module | What it does | TypeScript it replaces |
|---|---|---|
| `types`, `api`, `drivers/mod`, `config`, `link/mod` | the contracts between the parts | `types.ts`, `core/api.ts`, `drivers/driver.ts` |
| `config/parse` | reads and checks the config | `config.ts` |
| `core/sessions`, `store`, `answers`, `activity`, `names`, `leftovers`, `notifier` | sessions, their log and recovery | same names |
| `core/attachments`, `archive`, `history` | files for agents, summaries of old work | same names |
| `core/usage`, `pricing`, `rankings`, `terminal_bench`, `catalog`, `accounts` | plan usage, prices, model rankings, Claude login | same names; `catalog` is `agentModels` and friends from `config.ts` |
| `drivers/*` | Claude Code (the `claude-driver` crate, in this process), ACP, OpenCode's subagents, the test agent | `drivers/*` |
| `mcp/` | the MCP tools | `mcp/server.ts` |
| `http/` | MCP over HTTP, OAuth, the web dashboard | `http/*` |
| `control/` | the control socket, status, checks, first config | `control/*` |
| `link/` | pairing, the connection between two switchboards, the fleet | `peer/*`, with a new protocol: `docs/link.md` |
| `door/` | the front door for several people on one computer | new: `docs/door.md` |
| `cli/` | the commands, `serve`, terminal setup | `cli.ts`, `serve.ts` |

`Core` (`api.rs`) is the main seam. `SessionManager` implements it for this machine; `Fleet` wraps one and adds the machines
below. MCP, dashboard, control socket and link server only ever see a `Core`.

## Changed on purpose

- Agents and workspaces of another machine are `machine/id` (`mini/claude`, `mini/dev`). `/` is not allowed in an id. Session
  names stay plain; one that exists twice is shown as `machine/name`.
- The engine belongs to one person. There are no per-person rules in it. A `[machine_clients.<name>]` entry has
  `token_file`, `agents` and `workspaces`, and sees only the sessions it started.
- New config: `owner` (an email), `[door]` (`socket`, `user`), `[link]` (`name`, `listen`, `address`).
- **Refused with a sentence saying what to do instead**, never ignored, because ignoring them would run an agent as the
  wrong person or in the wrong place: `run_as` and `host` on agents, `host` on workspaces, `[users]`, `[[peers]]`,
  `[peer_server]`, `user` on a machine client.
- `peers import` is gone. `http.enabled = false` is always allowed.
- A state directory open to others is closed (0700). A config that others can change, or a token file they can read
  or change, is refused; both must belong to the engine's account or root.
- `login = "dev"` needs a loopback `public_url`, if it has one. Without a login, no other site's page is accepted.
- A refresh token is good for another 30 days each time it is used; there is no final end. Removing someone in
  Cloudflare does not end their tokens; taking them out of `allow` (or the door's `[people]`) does, for good.

## Rules for the code

- Small and plain. A comment only where the code cannot say why.
- No `unsafe`, no `unwrap` or `expect` on anything that can come from outside.
- Never hold a lock across an await. State changes that must be seen together happen under one lock.
- Untrusted input becomes a typed value once, at the edge.
- An idle engine stays under 30 MB of memory: no thread pools per feature, no polling faster than a few seconds.
- Secrets never go into logs, arguments, errors or events.
- Tests check behaviour from the outside of a module and never sleep for a fixed time where they can wait for something.
