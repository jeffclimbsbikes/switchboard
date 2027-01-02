# Control socket

How the menu bar app and the `switchboard` command talk to a running `serve`. Local only: a Unix socket, HTTP/1.1
and JSON. The fixtures in `test/fixtures/control/` are examples of every body and are read by the tests on both sides.

- Path: `<state_dir>/control.sock`, mode 0600, in a directory only its owner can enter. A leftover socket file is
  replaced (the `serve.lock` claim already rules out a second server). `switchboard paths --json` prints where it is.
- Served by `serve` always, also with `[http] enabled = false`. Not by `stdio`.
- Every body has unknown-field tolerance on both sides: fields are only ever added. `api` goes up only for a break.
- Errors: a 4xx or 5xx status and `{"error": "<code>", "message": "<sentence>"}`.
- `/v1/status` and `/v1/events` carry no session content: titles, states and what a session is waiting for. The Mac
  app's dashboard reads conversations with the requests under "Dashboard". The socket is the account's own, so whoever
  can open it could read the database too.

## GET /v1/status

The body is `status.json`.

| Field | Meaning |
|---|---|
| `api` | 1 |
| `version`, `pid`, `startedAt` | of the engine |
| `service` | `true` when `serve` runs with `SWITCHBOARD_SERVICE=1`, else `false`: how the app tells its own engine from one started by hand |
| `state` | `running`, or `finishing` while it drains for a restart or stop |
| `dashboardUrl` | where to open the dashboard: `public_url` when set, else the listen address; `null` when the web listener is off |
| `counts` | `working` (also `starting`), `needsYou` (`waiting`), `idle`; over all sessions, own and those of the machines that are answering |
| `sessions` | the active ones only (starting, working, waiting), the ones that need you first, then the longest running first: `name`, `title`, `agent`, `state`, `since` (when it entered that state), `host` (the machine, only for another one's), `question` (one line, only when waiting). Sessions of a machine that is not answering are stale and left out; `machines` says why |
| `machines` | the machines this one controls: `name`, `reachable`, `reason` (only when not reachable) |
| `upstream` | `name`, `owner`, `connected` of the switchboard that controls this one; absent when there is none. `others` are the other machines it controls, `name` and `online` each; absent while that is not known: it is not connected, or has not said |
| `request` | the `ControlRequest` waiting for a yes here; absent when there is none |
| `problems` | sentences about parts that do not work while the rest does (the link to other machines, the front door), each with what to do; absent when there are none |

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

Only this computer's own agents and workspaces are checked; a workspace the account cannot read is `unreadable`.

## POST /v1/mcp

The body is one JSON-RPC message of MCP (a batch is accepted too), acted on as the owner: the same tools and results
as over HTTP, without the web listener. 200 with the response, 202 with nothing for a notification, 400 with a
JSON-RPC error for what is not a message. A `wait` holds the request for up to `max_wait`.

`switchboard stdio` uses this when an engine is running, so that local MCP clients share it and need no open port.
Each message has its own connection, so a restart of the engine goes unnoticed between messages; a call that is cut
off, or made while no engine runs, is answered with a JSON-RPC error. With no engine running when it starts, `stdio`
runs one of its own.

## POST /v1/restart

Answers 202 `{"state": "finishing"}`, then drains exactly like SIGTERM and exits 0. The service manager starts it
again. Asking again while it drains answers 202 and changes nothing. A SIGTERM during this drain joins it; only
a second signal exits at once.

## Dashboard

The JSON is that of `crates/engine/src/types.rs`, the same as the web dashboard's. A session name is one percent-encoded
path segment (`mini%2Fheron`).

| Request | Answer |
|---|---|
| `GET /v1/dashboard` | `DashboardSnapshot`: agents, model catalog, workspaces, sessions, usage |
| `GET /v1/sessions/<s>?since=<seq>&limit=<n>` | `SessionDetail` |
| `POST /v1/sessions` | `StartInput` to `SessionView` |
| `POST /v1/sessions/<s>/send` | `{"message", "now"?}` to `SendResult` |
| `POST /v1/sessions/<s>/respond` | `{"requestId", "answer"}` to `SessionView` |
| `POST /v1/sessions/<s>/stop` | `{"mode": "interrupt", "close" or "clear_queue"}` to `SessionView` |
| `GET /v1/history?query&session&limit` | `HistoryResult` |

Besides `status`, `/v1/events` sends `session` events (`SessionChange`) as they happen, so a window knows what to read
again. An app that does not know them ignores them.

## Machines

The JSON is that of `crates/engine/src/link/mod.rs`; what it means is in `docs/link.md`.

| Request | Answer |
|---|---|
| `GET /v1/machines` | `Machine[]` this one controls |
| `POST /v1/machines` | `{"address", "code"?, "replace"?}` to `Added`. Without a code: `connected` with `known: true` when that machine was here already and has this address now, else `code_needed`. 409 `name_taken` when a machine of that name is here and does not answer: ask, then send it again with `replace: true` |
| `GET /v1/machines/added/<id>` | `Added`, after a change or 20 s. `waiting_for_approval` has a `reason` while the machine cannot be asked |
| `DELETE /v1/machines/<name>` | 204 |
| `GET /v1/upstream` | `UpstreamState`: who controls this one and its `others` (as in `status`), the open code, who is asking, and `problem`: why no main one can reach this machine, and what to do |
| `POST /v1/upstream/invitation` | a new `Invitation`: `code`, `address`, `also` (other addresses that work, absent when there are none), `expiresAt` |
| `DELETE /v1/upstream/invitation` | 204 |
| `POST /v1/upstream/answer` | `{"id", "allow": true or false}` to `UpstreamState` |
| `DELETE /v1/upstream` | 204: stop being controlled. This does not undo what the other one did until then; say so where a person ends it |

## Commands beside it

| Command | Does |
|---|---|
| `switchboard paths --json` | `{"config", "configExists", "stateDir", "socket"}`, absolute, without needing a config or a running engine |
| `switchboard status [--json]` | the status body, or a short readable form; exits 3 when no engine is running |
| `switchboard setup` | asks for folders, agents, running in the background and who may control this machine, then does it. With options instead of questions when it is not a terminal |
| `switchboard machines [--json]`, `machines remove <name>` | the machines this one controls |
| `switchboard add [address] [--replace]` | control another machine; asks for the code, or reads it from stdin. None is needed for a machine that is here already and has a new address. `--replace` lets it take the place of one with the same name that does not answer; on a terminal it asks |
| `switchboard control [--json]`, `control open`, `control allow`, `control deny`, `control leave` | who controls this one, and the names of its other machines; show a code; answer a request; stop being controlled (which does not undo what the other one did until then, and says so) |
| `switchboard init --workspace <dir>... [--json]` | writes the first config, and only when there is none (exits 1 otherwise). It looks for Claude Code and OpenCode on the `PATH` described below (always, as it is run from Finder's bare environment), writes their absolute paths, turns the web listener off (`[http] enabled = false`: no sign-in is set up, and a port is open to every account on the computer), turns nothing else on, and prints what it wrote. Without any agent found it writes nothing and says so |

`init --json` prints the body in `init.json`: `config` (its path), `agents` (`id`, `driver`, `executable`) and
`workspaces` (`id`, `path`). On failure `init` exits 1, writes one plain sentence to stderr and nothing to stdout.

`init` is the only thing that writes the config, so its format is known in one place.

`serve` exits 4, not 1, when another engine holds the state directory.

## Running as a service

launchd and systemd start programs with a bare `PATH`, and agents need git, node and the like. With
`SWITCHBOARD_SERVICE=1` in its environment, `serve` asks the user's login shell for its `PATH` once at start (3 s at
most) and adds the usual places (`~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`) if they are missing.
It also restarts by itself, like `/v1/restart`, after its program was replaced, once nothing is running (`docs/NOTES.md`,
"An update restarts every engine"). The log says when it noticed and when it restarts.
`init` looks up `PATH` the same way, with or without the variable. Agents do not get `SWITCHBOARD_SERVICE` in
their environment.
The engine carries no Claude Code. An agent without `executable` runs `claude` from `PATH`; `check` and
`/v1/checks` say so when there is none.
