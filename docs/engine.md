# The engine

One Rust program, `switchboard` (`crates/engine`). One engine runs per person per computer, as that person's account.
Why: `docs/NOTES.md` and `docs/design/app/architecture.md`, "People and access". It opens the database of the
TypeScript engine 0.1.0, which it replaced.

## Parts

| Module | What it does |
|---|---|
| `types`, `api`, `drivers/mod`, `config`, `link/mod` | the contracts between the parts |
| `config/parse` | reads and checks the config |
| `core/sessions`, `store`, `answers`, `activity`, `names`, `leftovers`, `notifier` | sessions, their log and recovery |
| `core/attachments`, `archive`, `history` | files for agents, summaries of old work |
| `core/usage`, `pricing`, `rankings`, `terminal_bench`, `catalog`, `accounts` | plan usage, prices, model rankings, Claude login |
| `drivers/*` | Claude Code (the `claude-driver` crate, in this process), ACP, OpenCode's subagents, the test agent |
| `mcp/` | the MCP tools |
| `http/` | MCP over HTTP, OAuth, the web dashboard |
| `control/` | the control socket, status, checks, first config |
| `link/` | pairing, the connection between two switchboards, the fleet (`docs/link.md`) |
| `door/` | the front door for several people on one computer (`docs/door.md`) |
| `cli/` | the commands, `serve`, noticing that the program was replaced, terminal setup |

`Core` (`api.rs`) is the main seam. `SessionManager` implements it for this machine; `Fleet` wraps one and adds the machines
below, at any depth. MCP, dashboard, control socket and link server only ever see a `Core`; the link server's is the fleet as
the switchboard above is to see it (`Fleet::offered`).

## Changed from the TypeScript engine, on purpose

- Agents and workspaces of another machine are `machine/id` (`mini/claude`, `mini/dev`), and of one further down a longer path
  (`mini/studio/claude`). `/` is not allowed in an id of one's own. Session names of one's own machines stay plain; one that
  exists twice, or is further down, is shown by its path.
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
- No `unsafe` (one exception: the priority of a child process, in `claude-driver`), no `unwrap` or `expect` on anything that can come from outside.
- Never hold a lock across an await. State changes that must be seen together happen under one lock.
- Untrusted input becomes a typed value once, at the edge.
- An idle engine stays under 30 MB of memory: no thread pools per feature, no polling faster than a few seconds.
- Secrets never go into logs, arguments, errors or events.
- Tests check behaviour from the outside of a module and never sleep for a fixed time where they can wait for something.
