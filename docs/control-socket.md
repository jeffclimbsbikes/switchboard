# Control socket

How the menu bar app and the `switchboard` command talk to a running `serve`. Local only: a Unix socket, HTTP/1.1
and JSON. The fixtures in `test/fixtures/control/` are examples of every body and are read by the tests on both sides.

- Path: `<state_dir>/control.sock`, mode 0600, in a directory only its owner can enter. A leftover socket file is
  replaced (the `serve.lock` claim already rules out a second server). `switchboard paths --json` prints where it is.
- Served by `serve` always, also with `[http] enabled = false`. Not by `stdio`.
- Every body has unknown-field tolerance on both sides: fields are only ever added. `api` goes up only for a break.
- Errors: a 4xx or 5xx status and `{"error": "<code>", "message": "<sentence>"}`.
- No session content crosses it: titles, states and what a session is waiting for, never transcripts.

## GET /v1/status

The body is `status.json`.

| Field | Meaning |
|---|---|
| `api` | 1 |
| `version`, `pid`, `startedAt` | of the engine |
| `service` | `true` when `serve` runs with `SWITCHBOARD_SERVICE=1`, else `false`: how the app tells its own engine from one started by hand |
| `state` | `running`, or `finishing` while it drains for a restart or stop |
| `dashboardUrl` | where to open the dashboard: `public_url` when set, else the listen address; `null` when the web listener is off |
| `counts` | `working` (also `starting`), `needsYou` (`waiting`), `idle`; over all sessions, own and those of the peers that are answering |
| `sessions` | the active ones only (starting, working, waiting), the ones that need you first, then the longest running first: `name`, `title`, `agent`, `state`, `since` (when it entered that state), `host` (peer id, only for a peer's), `question` (one line, only when waiting). Sessions of a peer that is not answering are stale and left out; `peers` says why |
| `peers` | `id`, `reachable`, `reason` (only when not reachable) |

## GET /v1/events

`text/event-stream`. One `status` event at once and one after every change, each carrying the whole status body, at
most four a second (the start of a drain is sent at once). A change that no event reports shows within 5 s. A comment line every 15 s keeps it alive. The stream ends when the engine exits.

## GET /v1/checks

The body is `checks.json`. Run on request, answered within 10 s; what cannot be told in time is `null`.

| Field | Meaning |
|---|---|
| `config` | `path` and `warnings` (sentences) |
| `agents` | `id`, `driver`, `executable` (as resolved, `null` if not found), `signedIn` (`true`, `false`, or `null` when the agent has no way to tell, or the login has expired but Claude Code can usually renew it by itself) |
| `workspaces` | `id`, `path`, `state`: `ok`, `missing` or `unreadable` |
| `fullDiskAccess` | `granted`, `missing`, or `null` where it does not apply (Linux) or cannot be told. The engine tries to open a protected file itself and reads nothing from it |

Agents and workspaces on another host or run as another user are listed with `null` or `unreadable` rather than failing.

## POST /v1/restart

Answers 202 `{"state": "finishing"}`, then drains exactly like SIGTERM and exits 0. The service manager starts it
again. Asking again while it drains answers 202 and changes nothing. A SIGTERM during this drain joins it; only
a second signal exits at once.

## Commands beside it

| Command | Does |
|---|---|
| `switchboard paths --json` | `{"config", "configExists", "stateDir", "socket"}`, absolute, without needing a config or a running engine |
| `switchboard status [--json]` | the status body, or a short readable form; exits 3 when no engine is running |
| `switchboard init --workspace <dir>... [--json]` | writes the first config, and only when there is none (exits 1 otherwise). It looks for Claude Code and OpenCode on the `PATH` described below (always, as it is run from Finder's bare environment), writes their absolute paths, listens on 127.0.0.1, turns nothing else on, and prints what it wrote. Without any agent found it writes nothing and says so |

`init --json` prints the body in `init.json`: `config` (its path), `agents` (`id`, `driver`, `executable`) and
`workspaces` (`id`, `path`). On failure `init` exits 1, writes one plain sentence to stderr and nothing to stdout.

`init` is the only thing that writes the config, so its format is known in one place.

`serve` exits 4, not 1, when another engine holds the state directory.

## Running as a service

launchd and systemd start programs with a bare `PATH`, and agents need git, node and the like. With
`SWITCHBOARD_SERVICE=1` in its environment, `serve` asks the user's login shell for its `PATH` once at start (3 s at
most) and adds the usual places (`~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`) if they are missing.
`init` looks up `PATH` the same way, with or without the variable. Agents do not get `SWITCHBOARD_SERVICE` in
their environment.
A packaged engine carries no Claude Code. An agent without `executable` uses the library's own copy where it is
installed, else `claude` from `PATH`; `check` and `/v1/checks` say so when there is neither.
