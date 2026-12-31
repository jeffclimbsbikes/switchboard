# switchboard — working notes

Goal: an MCP server that is the control plane for coding-agent sessions
(Claude Code first, any agent like OpenCode next): start, list, prompt,
resume, answer questions, stop. Remote connector for claude.ai (voice too),
self-hosted on your own server behind Cloudflare. Simple to add; configure where the
agent executable is.

## Requirements (from the owner, 2026-11-14)
- Voice Claude delegates to Claude Code, real back-and-forth: Claude Code can
  ask questions; voice answers from context or asks the owner in real time.
- "Fully fledged, legit" connector auth from claude.ai.
- Tell the owner when a job is done.
- Agent-agnostic (Claude Code, OpenCode, ...). Build our own; take ideas from
  claude-code-rc-mcp, claude-sessions-mcp, Spotify's thing ("XIRP"?).
- Tests + CI with no secrets.
- Design doc: draw.io diagrams, one whole-system diagram, few words.

## Log
- 14:20 research 01 (prior art) + 02 (protocols) in. Spotify's thing = **Xirp**
  (macOS app, worktree per task, vendor-neutral; not a protocol). Honk = Agent
  SDK in their own harness. Existing MCPs scrape tmux/TUI or use undocumented
  RC bridge API; neither can answer questions/approvals. Key primitive:
  Agent SDK `canUseTool` (approvals + AskUserQuestion, can stay pending).
- Decision: two drivers behind one interface — `claude` (Agent SDK direct,
  `pathToClaudeCodeExecutable` = "where is claude") and `acp` (any ACP agent
  by command: `opencode acp`, codex-acp, gemini). Normalized events modeled on
  ACP shapes (permission options with kinds; question as form; stopReason).
- Decision: every MCP call returns within max_wait (default 25s); "blocked"
  is a first-class state returned early; cursor-based `wait` long-poll.
- Decision: Node 22+/TypeScript, node:sqlite (no native deps), reuse
  @modelcontextprotocol/sdk auth router for the OAuth AS.
- 14:35 research 03 (auth) in. claude.ai: Streamable HTTP; 401 + resource_metadata;
  PRM + AS metadata; PKCE S256; CIMD+DCR; callback claude.ai/api/mcp/auth_callback;
  egress 160.79.104.0/21; 240s per tool call (reports of 30-60s) → cap waits ~25s;
  no elicitation/Tasks/standing GET stream → own poll pattern; Tunnel 524 after
  100s silence. Access Managed OAuth fails with claude.ai (#410) → avoid.
- Decision: switchboard = own OAuth 2.1 AS + resource server. Exact-host Access app
  switchboard.example.com = bypass (we check bearer); path app /authorize = owner only +
  WARP (the owner authorizes from their own WARP device); verify Cf-Access-Jwt-Assertion.
  WAF skip for 160.79.104.0/21. Verify precedence after apply. Voice + custom
  connectors: unconfirmed (open bug) → test day one; Telegram covers "done".
- 14:50 research 04 (CLI probe) in. claude 2.1.325: stream-json in/out multi-turn
  on one process; `--permission-prompt-tool stdio` → control_request can_use_tool
  (also AskUserQuestion) answered with control_response; interrupt keeps process
  usable; --session-id/--resume/--fork-session work. That's what the Agent SDK
  speaks → use the SDK (pathToClaudeCodeExecutable) and keep raw protocol as the
  fallback. ACP: current pkg @agentclientprotocol/claude-agent-acp 0.107.0
  (initialize advertises load/resume/fork/list). OpenCode 2.1.4: `opencode acp`,
  `opencode serve` (Basic auth, /api SSE). OpenCode events/questions unprobed →
  build-time spike.
- Diagram 1 (system) done.
- 15:30 diagrams 1-7 done (design/diagrams/d*_*.py → drawio CLI → svg with
  embedded source, png previews). Page: design/site/index.html.
  Rebuild: `cd docs/design/diagrams && for f in d*_*.py; do python3 $f; done`, copy
  svg+drawio into site/diagrams.

## Next (build order)
1. core + tools + FakeDriver over stdio   2. ClaudeDriver (+ fake-claude)
3. HTTP + OAuth (+ test JWKS)              4. server: systemd, Terraform, Telegram; voice test
5. AcpDriver (OpenCode spike first)        6. worktrees, per-tool rules, app link
Day-one spike: stub connector on switchboard.example.com to test voice + timeouts.

## Refresh (restart an agent, keep the conversation)
- Decision: a new small tool `refresh` (optional `session`), not a mode on `stop`.
  `stop` is marked destructive and means "end"; refresh is non-destructive and
  needs its own description so clients reach for it when instructions, skills or
  MCP servers changed. Omitting `session` is the bulk form.
- Decision: no `force`. A working or waiting session is refused (`busy`); the
  caller composes `stop` interrupt + `refresh`. Killing a turn or dropping a
  pending approval is a decision for the user, not a flag.
- Mechanics: idle live session = mark `starting` (so a racing `send` gets
  `busy`), retire the process, `resume` with the stored agent conversation id
  and `priorCostUsd`, then settle on `idle` and re-arm the park timer. No turn
  starts, so cost/turn totals are untouched. Parked = resume now. Failed, closed
  or id-less sessions error clearly.
- Bulk only restarts live idle sessions: parked ones have no process and already
  load fresh config on resume, and resuming them all would churn the live slots.
- The dashboard stays read-only; it lists the tool contract automatically.

## Subagent tracking and an execution-first dashboard
- Question: "how many agents are actually executing?" Agents spawn subagents
  (Claude Code `Agent`/`Task`, OpenCode `task`) and the old Claude driver dropped
  every message with `parent_tool_use_id`, so none were visible.
- Decision: one additive driver event, `{type: "subagent", id, status, description?,
  agentType?, model?}`. `running` starts (or refreshes details of) one; any other
  status (`completed`/`failed`/`stopped`) ends it. It is not stored in the event
  log, so transcripts and `wait` output are unchanged; the session manager keeps
  it in a `subagents` table instead.
- Claude: a top-level `Agent`/`Task` tool_use starts one and its tool_result ends
  a foreground one. A background one (`run_in_background`) gets a "launched"
  tool_result at once, so whenever the CLI sends the SDK's `task_started` /
  `task_updated` / `task_notification` system messages they decide the lifetime
  (`task_started` for local_agent tasks only, not shells or monitors; ambient
  tasks ignored; `task_progress` starts one we missed). Without them (older CLI)
  the tool result ends only non-background ones. Nested subagents surface through
  `task_started`. Subagent messages stay out of the transcript.
- ACP/OpenCode: a tool call whose raw input has `subagent_type`, or whose title
  is `task`, is a subagent; pending/in_progress = running, completed/failed end it.
  OpenCode's real titles were not probed here: unknown shapes are simply not
  counted, never miscounted as tools.
- Ending: a cancelled turn, close, park, fatal agent error, refresh and server
  startup all mark running rows `stopped`. A normal turn end does not: background
  subagents outlive turns. So an idle session with subagents running counts as
  executing, is not parked by the idle timer, and cannot be refreshed (`busy`).
- Table `subagents` (read by other programs; keep the names): `id` (session name
  + ":" + driver id), `session_id`, `description`, `agent_type`, `model`,
  `status`, `started_at`, `ended_at` (NULL while running). Times are ISO-8601 UTC
  text like every other table. `CREATE TABLE IF NOT EXISTS`, so existing
  databases migrate in place.
- API: `sessions` output gains `subagents: {running, total}` and one short phrase
  ("2 subagents running") only when something runs; the dashboard snapshot adds
  `counts.executing` and `counts.subagentsRunning`, each session has the counts,
  and session detail lists subagents (running first, then the latest 20 finished).
- Dashboard: leads with an "executing now" panel (sessions working, subagents
  running, waiting on you, then each busy session), then the session board
  (running work first within groups), then agents and usage. Same polling.

## OpenCode subagents: real lifetime from its own record
- Problem: OpenCode 2.x runs subagents in the background. Its `task` tool call
  completes at launch, so the tool-call lifecycle recorded them as done within a
  fraction of a second while they kept working. ACP never says when they finish.
- Source: OpenCode's SQLite database (`opencode/opencode.db` under
  `XDG_DATA_HOME`, else `~/.local/share`, of the Unix user the agent runs as),
  table `session_v2`. A subagent is a child session (`parent_id` = the ACP
  session id, recursively for nested ones) with `time_busy`, `time_idle` and
  `idle_outcome`. Read-only, opened per poll, `busy_timeout` set. Chosen over
  OpenCode's HTTP API because `opencode serve` is a different process from the
  `opencode acp` that runs our session and its busy state is per process, while the
  database is the one record every process writes. Database reads need the same
  Unix user (or a readable file); `run_as` to another user usually falls back.
- Semantics: running = `time_busy` set, not archived, and `time_idle` unset or
  older than `time_busy`. Finished: `succeeded` (also `success`, `completed`) is
  `completed`, anything else `failed`, archived without outcome `stopped`. Only
  children created after the ACP process started are considered (a crashed
  process leaves stale "busy" rows). The row id is the child session id; the
  description is its title, type its `agent`, model the id in its `model` JSON.
- No double counting: while the watcher is available, the launch tool call's
  subagent events are held, not emitted. A child session appearing under the
  session releases (drops) the oldest held call. If none appears within 15 s, or
  the watcher gives up, the held events are emitted, so the old behaviour is the
  fallback. A launch call that failed never expects a child (it is emitted as the old
  path would, so it cannot steal the next launch's child). Polling (2.5 s) runs only while a launch is awaited or a child runs.
- Guards: detection by ACP `agentInfo.name` containing "opencode" or the command
  being `opencode`. The `session_v2` columns used are checked up front and on every
  read; a mismatch (or 10 failed reads in a row) logs once, marks running children
  `stopped` and falls back. An unreadable or missing database falls back silently.
  Nothing is thrown into the session. Interrupting a turn marks tracked children
  stopped (via the manager) and they are never revived.
- Tuning (`AcpDriverOptions.openCode`: `dbPath`, `pollMs`, `graceMs`) exists for
  tests only; there is no config knob.

## Message queue, send now, and restarts that keep the work
- Owner's ask: queue messages to a busy agent, force one through like an
  interrupt (everything queued goes with it, as Claude Code does), and restarting
  switchboard must not end agents' work.
- Queue: table `queued_messages (id, session, text, at)`, `CREATE TABLE IF NOT
  EXISTS`. `send` queues when the session is working, starting, waiting, or idle
  with subagents running, or while draining. It returns `delivery: "queued"` and
  `position`; `SessionView.queued` is the count (omitted at 0).
- Delivery: on a turn that ends normally, with no subagents still running, the
  whole queue is taken in one step and sent as one turn (rows are deleted before
  the prompt and restored if it fails, so nothing is lost or sent twice). A
  cancelled turn does not flush: `stop` interrupt keeps the queue until the next
  send, which carries it. Joining: one message as is; several as `N messages
  arrived while you were busy, in order:` and the messages separated by blank
  lines. The prompt event in the log holds the joined text.
- `send` with `now: true`: enqueue, interrupt, wait (up to 10 s) for the cancelled
  turn_end, then deliver the queue. If the turn happened to end by itself, the
  normal flush already delivered it. On an idle session (even one with background
  subagents) it is a plain send. No separate `interrupt_and_send` tool: one flag
  keeps the surface small. `stop` gained `clear_queue` for the same reason.
- Idle sessions with running subagents queue because the owner defined them as
  executing; the queue goes out when the last subagent ends. A subagent row that
  never ends would hold it (use `now`); that risk already existed for parking.
- Restarts: `drain(limit)` (cli: SIGTERM/SIGINT, limit `DRAIN_LIMIT_MS` = 10 min,
  a constant: nobody asked for a knob). While draining, sends queue and `start` is
  refused (`busy`, "restarting, try again"): refusing is simpler than creating a
  session that cannot launch. Waiting sessions do not hold the drain (a person
  may take hours). At the limit, executing sessions get `carry_on = 1`, a note,
  and an interrupt. Second signal exits immediately.
- Self-started turns: Claude Code starts turns on its own (a background task's
  completion notice) after switchboard saw the previous turn end. Text, tool or plan
  activity on an idle session flips it to `working` (and cancels its park timer), so
  the drain waits for it; the agent's own turn end sets it idle again. Not for ACP,
  whose turns only start from a prompt and whose late updates must not resurrect one.
- Recovery on start: sessions in `starting`/`working`/`waiting`, marked
  `carry_on`, or idle with running subagents were cut off; they are parked, then
  resumed and sent a short note (switchboard restarted, last turn cut off, pending
  request cancelled, carry on and check what was done) plus their queue. A crash
  and a kill look the same as a drain timeout. Sessions with only a queue get it
  delivered, including ones the owner had stopped with `interrupt` (so a restart
  delivers a stop-kept queue). Idle sessions stay parked. Failures to continue
  are a note in the session, not a crash. `whenRecovered()` resolves when done.
- A crash can hit between accepting a message and the agent acting on it. Claude Code
  may even have it in its transcript and still answer nothing on resume, so recovery
  repeats the last prompt when no text, tool or request followed it. Delivery is
  therefore at least once, and the note asks the agent to check before repeating.
- Leftover agents: `agent_processes` holds pid, server pid and start time of each agent.
  Recovery ends those whose pid and start time match and whose parent is no longer that
  server, with their children, before any session resumes. systemd and launchd already
  do most of this; a server started by hand has nobody else to do it. An agent whose
  server still runs is that server's: its session and record are left alone, so a second
  `stdio` client does not take over the first one's turns.
- Until its turn in recovery comes, a session queues messages and can be closed, and it
  stays `carry_on`, so being stopped again in between loses nothing. `resume` marks the
  session `starting` before it awaits anything, so two messages at once start one agent.
- `serve` claims the state directory (an exclusive SQLite transaction on `serve.lock`,
  released by the kernel however the process ends) before recovery, because recovery
  used to park and resume the sessions of a server that was still running. `stdio` does
  not claim it: one process per client is its documented use.
- Cost: a continued session spends tokens at startup; capacity limits apply
  (sessions beyond `max_live_sessions` get a note and stay parked, their queue kept).
- The service manager's stop timeout must exceed the drain limit (systemd
  `TimeoutStopSec`), and `KillMode` must not kill agent children before the
  drain ends; that lives in the deployer's unit, not here.
- Dashboard stays read-only: queued badge, queue list in the drawer, and a
  "restarting" notice while draining.

## Live list prices and a persisted default model

- Prices: a model may carry `price_ref` (`ollama:<name>` or `anthropic:<name>`).
  `PriceBook` scrapes the provider's public pricing page (HTML table for ollama,
  the markdown page for anthropic) at startup and every 12 h, only for sources
  referenced; there is no API for either. A failed fetch or a page whose table
  vanished keeps the last good values and logs one line. Resolution per model:
  live price, then `input_price`/`output_price`, then none ("no published
  price"). `ModelInfo.priceSource` / `pricedAt` say which. Scraping is brittle
  by nature, so the config prices stay as the fallback and nothing blocks on it.
- Default model: an unrestricted dashboard viewer can switch an agent's default
  among its catalog. It is stored in SQLite (`agent_defaults`) so it survives
  restarts, and beats the config (override, then the agent's `model`, then the
  catalog `default`). An override whose model left the catalog is ignored
  rather than deleted, so putting the model back revives it. Choosing the
  config's own default clears the override. Restricted users cannot change it
  (`forbidden`, HTTP 403).

## Model rankings (LMArena)

- A model may carry `arena` (a name or list). `ArenaBoards` reads two LMArena
  boards through the Hugging Face datasets-server JSON API (`lmarena-ai/
  leaderboard-dataset`): coding = config `webdev`, category `overall`;
  reasoning = config `text`, category `hard_prompts`. Daily plus once at
  startup, only when some model has `arena`. Pages are fetched one at a time
  with a pause and up to three retries, because bursts are rate limited and an
  empty body is the usual symptom. A board that still fails keeps its last
  good copy, which is stored in SQLite (`bench_boards`) so restarts do not
  blank it.
- Why LMArena: it is the only current, machine-readable source without a key
  that covers closed and open models alike. Artificial Analysis now needs an
  API key; Aider, SWE-bench and LiveBench data are stale or not published as a
  feed. A speed axis is left out for lack of a keyless source.
- Matching is exact or `name (`; never fuzzy. A snapshot-pinned model
  (`DeepSeek-V4-Pro (High, 20260813)`) must not borrow an older sibling's score.
- Ranks are computed per agent catalog, not globally (`withRanks`), because
  the question on the dashboard is "which of my options", and they are
  additive on `ModelInfo` (`bench`, `ranks`, `valueScore`). Value is rating
  above 1000 per 3:1 blended dollar; free or unpriced models get no value rank.
- The dashboard models section is a CSS 3D flip card (front list, back chart);
  it only appears when `benchmarks` is in the snapshot, i.e. some model has
  `arena`. The flip state lives in the page and is flipped in place, so the
  periodic re-render does not interrupt the animation.

## Model rankings (Artificial Analysis)

- A model may carry `aa`, one Artificial Analysis slug matched exactly. The
  free API (`/api/v2/language/models/free`, `x-api-key` header, paged) gives
  the Intelligence Index and `performance_v3.mean_output_tokens_per_second`;
  these are the `intelligence` and `speed` axes. The Coding Index is null for
  every model on the free tier, so there is no such axis; if a future response
  carries values, that is still not enough reason to add one without a decision.
  The old `performance.median_output_tokens_per_second` is always null and unused.
- A null or missing value is "no data" for that axis. The API has no deprecated
  flag, so unscored models also show as no data; nothing is guessed or taken
  from a sibling variant.
- The free tier is 100 requests per 24 h, so `ArtificialAnalysisBoard` pages
  sequentially (1 s apart, two retries per page), refreshes daily, and at
  startup skips the fetch when the stored board (`bench_boards`, id `aa`) is
  under 20 h old. A response with `x-ratelimit-remaining` below 10 stops the
  refresh and keeps the stored board. The API has no publication date, so the
  fetch date is used. Value remains LMArena-based on purpose.
- `BenchBoards` combines both sources behind the same lookup the session
  manager already used; snapshot boards gained `axes` (LMArena boards keep
  `axis`). The two new bar colours are Okabe-Ito reddish purple `#cc79a7`
  (intelligence) and vermillion `#d55e00` (speed).

## Model rankings (Terminal-Bench)

- A model may carry `tbench`, its exact name in the Model column of the public
  leaderboard at tbench.ai. There is no API (robots.txt disallows `/api/`), so
  `TerminalBenchBoard` reads the leaderboard page itself: the Next.js flight
  data holds one `{"leaderboard":…,"rows":[…]}` record, the same data the table
  renders. The leaderboard's title ("Terminal-Bench 4.1") is the label and its
  `updated_at` date the as-of date, so a new benchmark version shows up as
  such. One request a day; a failed, unparseable or empty page keeps the
  stored board (`bench_boards`, id `tbench`).
- Separate axis, not blended into coding (decided 2026-12-12). WebDev is an Elo
  from human votes on generated web apps; Terminal-Bench is the share of
  terminal tasks an agent harness plus model solves. Combining them needs an
  arbitrary normalisation, and on our catalogs they disagree a lot (Kimi K3 is
  #2 on WebDev and #5 on Terminal-Bench among the OpenCode models), which a
  blend would hide. The tag reads `webdev` and `terminal`; value stays
  LMArena-based.
- A model run several times (agents, efforts) uses its best run; agent and
  effort travel with it (`bench.terminal`) and appear in tooltips, because a
  score from a weaker harness (mini-swe-agent) is not comparable to one from
  Claude Code. Nothing is taken from another version of the model.
- The chart shows only axes that have a board, so a deployment without
  `tbench` keeps its old layout. Bar colour lavender `#a594f9`.

## Agents on another machine (`host`)

- Decided 2026-12-13: an agent can run on another machine over SSH, chosen per
  agent (`host` on `claude` and `acp` agents, mutually exclusive with `run_as`).
  It mirrors `run_as`: `src/drivers/ssh.ts` builds the invocation the way
  `run-as.ts` builds sudo's, and the claude driver, the ACP driver, accounts and
  `check` all go through it. The ssh binary is injectable (`sshPath`) for tests,
  like `sudoPath`; `test/fixtures/fake-ssh.sh` stands in for it.
- Invocation: `ssh -T -o BatchMode=yes -o ServerAliveInterval=30 -o
  ServerAliveCountMax=3 <host> -- <string>`. ssh joins its arguments with
  spaces and gives the result to the remote login shell, so the string is built
  once with every word single-quoted: `env K='v'... 'bash' '-lc' '<script>'
  '<cwd>' '<command>' '<args>'...`. The script expands a leading `~` in the cwd
  (and in the command, so `executable = "~/.local/bin/claude"` works) against
  the remote `$HOME`, `cd`s and `exec "$@"`s. `bash -l` is what gives the remote
  command its PATH. Env is `CLAUDE_*`, `ANTHROPIC_*`, `SWITCHBOARD_*` plus the
  agent's `env`, as with `run_as`, but not the local PATH. Local spawn cwd is `/`
  (the workspace does not exist here). Aborting kills the ssh client; the agent
  sees EOF on stdin and exits.
- For host agents `switchboard-claude` passes `executable ?? "claude"` to the remote unchanged; `executable` and workspace paths
  may start with `~`, which the remote shell expands.
- Workspaces: a workspace belongs to the host it names (or to this machine).
  `default` is per host: the flagged workspace of that host, else its first; at
  most one flagged per host is a config error (for hosts only: local
  workspaces keep the old lenient "first flagged wins" rule so existing configs
  still load). `start` picks the agent's host's default; a workspace on another
  host is refused with the valid ones listed. Restricted users get the same
  rule over the workspaces they may use. `host` is added to `AgentInfo` and
  `WorkspaceInfo`, so the `agents` tool, `workspaces` and the dashboard show it.
- Accounts: one per host, id `ssh:<host>` (e.g. `ssh:build-box`), running the
  first claude agent's `executable` (default `claude`) on that host for
  `auth status --json` and `auth login --claudeai` (code on stdin). Ssh
  failures show as status `unknown`.
- Archive: native transcripts of host sessions are skipped (neither read nor
  deleted, even with `delete_agent_transcripts`). They are optional input to the
  summary, and reading or deleting them over ssh would add a second remote
  channel for little gain. The summary then uses switchboard's own event record.
- Not done for host agents: the Claude usage probe (local, non-`run_as`,
  non-`host` agent only), and the OpenCode child-session watcher (its SQLite
  file is local), so OpenCode subagents on a host fall back to tool-call
  tracking. `switchboard check` probes over ssh (`ConnectTimeout=5`) that each
  host agent's command exists (`command -v`) and each host workspace is a
  directory; an unreachable host is reported as such, not as a failure to find
  things.

## Agent workspaces and attachments

- Per-agent `workspace`: validated at config load (known id, same host as the
  agent). `start` chooses the named workspace, else the agent's own, else the
  host default. The agent's own is skipped silently when the caller may not use
  it, so a restricted user still starts somewhere valid. `AgentInfo.workspace`
  shows it only when the caller can use it.
- Attachments go to `inbox/` inside the session's workspace: the agent already
  has read access there and its cwd makes the relative paths in the note
  correct, on every kind of host. No separate staging area to clean up.
- Files are named `<UTC timestamp>-<clean name>` (plus `-2`, `-3` for repeats in
  one call) rather than probing for existing names, which would take an extra
  round trip over ssh and race anyway. Local writes use exclusive create.
- Write paths: local uses node fs; `run_as` pipes the bytes to
  `sudo -n -u <user> -H -- bash -c 'mkdir -p ... && cat > ...'` so the file is
  owned by that user; ssh uses the same remote shell conventions as the
  drivers (`~` expansion, `BatchMode`). One function (`saveAttachments`) does
  collection, limits and naming for all three.
- Downloads refuse private addresses because switchboard runs with its own
  user's network reach, and a chat client (or a restricted user) must not be
  able to use it to read loopback services or the LAN. The check runs in the
  connection's DNS lookup (so a name cannot be validated and then resolve
  elsewhere), on literal IPs, and on every redirect hop, which is followed
  manually. Tests inject a permissive policy; the default is strict.
- Limits: 8 MiB inline per call (the request body limit is 12 MiB for base64
  overhead); 50 MiB per download and 100 MiB per call, counted while streaming;
  60 s and 5 redirects per download; 10 files per call.
- All attachments are collected before anything is written or any session is
  created, so a bad one leaves no trace; a write failing midway can leave
  earlier files of the same call in `inbox/`.

## Peers: one front door, a switchboard per machine (decided 2026-12-20)

- Decided by the owner 2026-12-20: mutual TLS, `host` deprecated with a removal
  date, the JSON `/peer/v1` API with one SSE stream, and importing existing
  host sessions into the peer.

Replaces `host` (ssh) for agents on another machine. Every machine runs its own
switchboard with only local agents; one of them, the front door, also lists the
agents, workspaces and sessions of its peers as its own and forwards calls to
them over HTTPS. Clients keep talking to one MCP endpoint and one dashboard.

- Why: `host` needs an ssh key on the front door that logs into the other
  machine as the agent user, which is a general shell. It also leaves features
  off for host agents (native transcript archive, usage probe, OpenCode
  child-session watcher) because they read local files. On a peer every agent
  is local, so all of that works again, on the machine that has the files.
- Boundary: `SessionManagerApi` (plus the dashboard's `detail`, `snapshot` and
  accounts). The front door's core is unchanged; a `Federation` in front of it
  implements the same interface, routing each call to the local manager or to a
  `PeerClient`. The peer side is a thin HTTP adapter over its own unchanged
  `SessionManager`. No driver changes: the peer runs the real claude and acp
  drivers.
- Peer API (`/peer/v1`, JSON over HTTPS, one route per method, no other routes):
  `GET hello` (version, peer id, capabilities), `GET agents`, `GET workspaces`,
  `GET sessions`, `POST start`, `POST sessions/:name/{send,respond,stop,refresh}`,
  `GET sessions/:name/wait?cursor&max_wait_ms` (long-poll), `GET
  sessions/:name/detail?since&limit`, `POST refresh-all`, `POST history`, `GET
  usage`, `GET accounts`, `POST accounts/:id/login`, `POST accounts/:id/code`,
  `GET events` (server-sent events, below). Bodies are the existing types from
  `src/types.ts` and `src/core/api.ts`; errors are `{error, code}` with the
  `SwitchboardError` codes, re-thrown unchanged on the front door. There is no
  route that runs a command, reads a file or names a path outside the peer's
  own config: the caller can only pick a configured agent and workspace.
- Identity across the hop: the front door enforces every per-user rule (agents,
  workspaces, session ownership) with its own config and `resolveAccess`
  before forwarding. Calls carry `on_behalf_of` (the caller's email, or none
  for the household admin); the peer records it as the session owner and
  otherwise treats the front door as unrestricted. The peer has no `users` of
  its own for peer calls and does not parse OAuth tokens.
- Auth: mutual TLS. The peer listens on one address (the private link) with
  `requestCert` and `rejectUnauthorized`, trusting only a CA made for
  switchboard peers, so a client without the front door's certificate fails
  the TLS handshake before any HTTP is parsed. The front door pins the peer's
  CA too. Config names the files (`[peer_server] listen, cert, key, client_ca`
  on the peer; `[[peers]] id, url, ca, cert, key` on the front door). Chosen over a
  bearer token: no shared secret in env files, encryption of prompts and
  attachments on the wire, both ends authenticated, and the same pattern the
  owner already runs elsewhere. `switchboard check` warns 30 days before
  either certificate expires.
- Ids: peer agent and workspace ids appear unchanged on the front door with
  `host` = the peer id (so existing per-user config, docs and callers keep
  working). An id that collides with a local one (or another peer's) is dropped
  from the federation and reported by `check`. Workspace defaults per host keep
  the `host` rules (`default` is per host; `start` refuses a workspace on
  another host).
- Session names: the front door chooses names for sessions it starts on a peer
  (`start` takes an optional `name`; the peer refuses one already in use and
  the front door picks again), avoiding names known locally and on any peer.
  Calls are routed by a name → peer map rebuilt from each peer's session list.
  A pre-existing clash (both sides created a name on their own) shows the peer
  one as `<name>@<peer>`; that form is always accepted.
- Cursors and streams: a session lives entirely on one machine, so cursors are
  that machine's event seqs and pass through untouched; `wait` is forwarded as a
  long-poll with the same cursor and `max_wait_ms` (the front door adds a few
  seconds to its HTTP timeout). Peer restarts keep seqs (they are in its store);
  front-door restarts lose nothing (it holds no peer session state).
- `GET events`: one SSE stream per peer of session changes (`{name, state,
  updatedAt, attention?}` with an `id` per event; reconnect with
  `Last-Event-ID`). The front door uses it to keep its cached view fresh (so the
  synchronous `agents`, `workspaces`, `list` and `snapshot` stay synchronous),
  to send its own notifications for peer sessions (owner's chat and all), and
  as the liveness signal. Peers do not notify on their own unless configured to.
- Peer down: its agents and workspaces are still listed, marked `unreachable`
  (new optional field on `AgentInfo`, `WorkspaceInfo` and `SessionSummary`);
  its sessions show from the last cache. Calls that need it fail fast with a
  speakable `SwitchboardError` (new code `unreachable`: "lab-box is not
  answering; its sessions keep running there and come back when it does").
  `check` reports a peer as unreachable, TLS-refused or version-mismatched,
  separately from agent problems.
- Attachments: forwarded as given; the peer downloads URLs under its own strict
  private-address policy and writes into its workspace. The peer's body limit
  matches the front door's.
- History: queries go to every reachable peer in parallel (2 s budget) and the
  results are merged with the local ones by time; a session name is routed to
  its owner. Unreachable peers are named in the result.
- Accounts: the dashboard lists each peer's accounts as `<peer>:<id>` and drives
  login and code entry through the peer routes; only unrestricted callers.
- Usage: the peer runs its own probe; the front door merges peer usage into
  `snapshot` and `usageHint`.
- Restart drain: a peer restarting behaves as it does locally (running turns
  finish, new sends queue on the peer). While the front door cannot reach it,
  sends fail with `unreachable` rather than queue on the front door.
- Migration: `switchboard peers import <peer>` moves the front door's existing
  `host` sessions of agents the peer now serves (rows and events) into the peer
  with `POST import`, keeping names, owners and conversation ids, so they
  resume there (their transcripts are already on that machine). Only parked,
  idle, failed or closed sessions move; working ones are skipped and listed.
  `import` is the one route that writes rows and is off unless
  `[peer_server] allow_import = true`.
- `host` (ssh) is deprecated, not removed: it keeps working, the config parser
  and `check` print a deprecation warning pointing here, and it is removed in
  the first release after 2027-03-31.
- What this does not change: anyone holding the front door's client
  certificate can start any agent the peer serves, with that agent's
  permission mode, as the peer's agent user. The gain is no general shell and a
  narrow, logged API; if the peer's agents run with bypassed permissions as a
  user with passwordless sudo, a front-door compromise is still a peer
  compromise. Limit what the peer serves to close that.

### Peers: implementation notes (2026-12-20)

- Code: `src/peer/` (`server.ts` the adapter, `client.ts`, `federation.ts`, `accounts.ts`, `events.ts`,
  `check.ts`, `import.ts`), `src/serve.ts` opens the listeners. Config: `[peer_server]`, `[[peers]]`,
  `[http] enabled`. Federation is used by `serve` and `stdio` when `[[peers]]` is set.
- The peer API added `GET accounts` (the derived list, cheap) and `GET accounts/:id` (status, spawns the CLI)
  to the spec's list; `POST accounts/:id/code` takes `{login_id, code}`. `GET sessions` returns the
  dashboard's session rows with owners; the front door filters with `canSee` and strips owners for
  restricted callers. `POST history` takes `restrict_to` (an email) so restricted callers only see their own.
- `GET events` ids are `<boot>.<n>`: a reconnect with another boot or an id outside the ring (500) gets
  `event: resync`, and the client refetches everything. Repeated events for one session in one state are
  thinned to one per 2 s; attention (done, waiting, failed) is never dropped. Each event makes the front door
  refetch the session list (debounced 1 s, at once for attention); every stream open and a 30 s timer do a
  full refresh. The last good view of each peer is kept in `<state_dir>/peers/<id>.json`, so a restart
  while a peer is down still lists its agents as unreachable.
- Session names: `start` accepts `name` (`[a-z0-9-]`, max 40; `name_taken` if used). New error codes:
  `name_taken`, `unreachable`. The front door tries up to six free names.
- The client does not keep connections alive: a connection that closes right after the TLS handshake and
  before any HTTP is reported as a refused certificate (TLS 1.3 clients finish the handshake before the
  server checks theirs).
- Import is the only database write the CLI does while the service is stopped; usage rows of the per-turn
  ledger (`usage_turns`) stay behind (totals on the session row move). A moved idle session lands `parked`.
- No database schema change: the store gained export/insert helpers only.
- Not done: the front door does not forward `setDefaultModel` for peer agents (refused with a hint to change
  it on the peer), and peer sessions have no per-peer benchmark/catalog beyond the peer's own model list.


### Control socket (2026-12-30)

- Contract: `docs/control-socket.md`, shared with the menu bar app; fixtures in `test/fixtures/control/`.
- `/v1/events` is event-driven: session writes (`SessionManager.onChange`), the federation's `onChange` and the
  start of a drain publish, at most one event per 250 ms (a drain at once). A 5 s recheck, only while someone
  listens, catches what has no event, such as an archived session. A status equal to the last one sent is not
  sent again, so an idle engine with a stream open does next to nothing.
- `since` is a `state_since` column the store sets when `state` changes; existing rows start at `updated_at`.
  Peers send it as `stateSince` on their session rows.
- A socket path longer than 103 bytes is not served (the kernel's limit; Node would cut it short silently):
  `serve` logs a warning and runs on.
- The socket is 0600 from the start through the umask around `listen`. That mode is the protection:
  `state_dir` is left as it is, since `run_as` users read the archive under it.
- `POST /v1/restart` and SIGTERM share one drain, and a signal during a restart's drain joins it. Only a second
  signal exits at once.
- Sessions of a peer that is not answering are left out of the status: they are stale, and `peers` says so.
- An expired but refreshable Claude login is `signedIn: null`: Claude Code usually renews it by itself.

### The app and its packages (2026-12-30)

- Design: `docs/design/app/`. The menu bar app (`macos/`) and the engine are separate programs; the app talks to the
  engine only through the control socket and its command line, so the engine's language can change.
- Homebrew takes the engine out of launchd on every upgrade, while macOS still counts it as switched on. The app
  checks launchd itself (`launchctl print`) and registers the engine again. Homebrew reopens an app it quit, so the
  cask opens a closed one first; opening it from `postflight` as well made the app show Settings after each upgrade.
- Windows take their size with `.intrinsicContentSize`. With `.preferredContentSize` the grouped Form in Settings and
  its window resized each other until AppKit ended the app. Drawing views to images did not show it, so
  `Switchboard --windows` (debug builds, run in CI) opens every window for real.
- `paths` and `status` answer for a config that is not valid TOML: a typo must not hide a running engine.
- Release: only `mac-sign` sees the certificate. It runs nothing from npm and unpacks what the build job made away
  from its checkout, so a bad dependency can't swap the signing script.
- A release holds no Anthropic code: the Claude Agent SDK, whose licence reserves all rights, is replaced by
  `switchboard-claude` (`docs/claude-driver.md`), and `engine.sh` fails on anything under `@anthropic-ai/`. Licences of
  the crates, Rust's standard library and musl ship beside Node's and npm's.
- Homebrew reads version "64" out of `…-linux-arm64.tar.gz`, so the formula states it. Its x86_64 url is outside the
  `on_*` blocks: a formula with no url on a Mac fails to load there. `brew audit --strict` on a Mac then calls the
  version redundant; on Linux it passes.
- The Mac linker's UUID covers object file paths; `-oso_prefix` makes `switchboard-claude` the same from any checkout.
- Node's official build needs glibc, so there is no Alpine package.
- The tap `jeffclimbsbikes/homebrew-tap` uses `master`.
