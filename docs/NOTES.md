# switchboard — working notes

Decisions and why. Goal: an MCP server that is the control plane for
coding-agent sessions (Claude Code first, any ACP agent such as OpenCode): start,
list, prompt, resume, answer questions, stop. Remote connector for claude.ai
(voice too), self-hosted on your own computers. Parts of the program:
`docs/engine.md`. Older research: `docs/design/research/`.

## Requirements (from the owner, 2026-11-14)
- Voice Claude delegates to Claude Code, real back-and-forth: Claude Code can
  ask questions; voice answers from context or asks the owner in real time.
- "Fully fledged, legit" connector auth from claude.ai.
- Tell the owner when a job is done.
- Agent-agnostic (Claude Code, OpenCode, ...). Build our own; take ideas from
  claude-code-rc-mcp, claude-sessions-mcp, Spotify's thing ("XIRP"?).
- Tests + CI with no secrets.
- Design doc: draw.io diagrams, one whole-system diagram, few words.

## Tools and sign-in (2026-11)

- Existing MCP servers scraped tmux or used an undocumented bridge; none could
  answer an agent's questions or approvals. So switchboard speaks the agent's own
  protocol: Claude Code's stream-json (`docs/claude-driver.md`), and ACP for
  everything else. Both give the same events.
- Every MCP call returns within `max_wait` (25 s). Waiting on a person is a state
  of its own, returned early; `wait` long-polls from a cursor. claude.ai allows a
  tool call 240 s, with reports of 30 to 60, and has no elicitation or standing
  stream.
- switchboard is its own OAuth 2.1 server (PKCE, CIMD and DCR), because
  Cloudflare Access's managed OAuth failed with claude.ai. Access guards only the
  step a person takes (`/authorize`, `/dashboard`); the rest is bypassed there and
  checked by switchboard's own tokens.

## Ideas from the first plan, not built (2026-11)

A git worktree per session, allow/ask/block rules per tool (as in Omnara) and an "open in Claude app" link. Whether
claude.ai voice mode can use custom connector tools was an open question then (`docs/design/research/03-auth-cloudflare.md`).

## One Rust program (2026-12-31)

- The TypeScript engine was replaced by one program, `switchboard`, and deleted.
  It needed Node (588 MB to 1.1 GB installed, 83 to 130 MB idle). The goal now is
  under 30 MB idle, one signed binary, and nothing to install beside it. The
  command line, the service, the MCP server and the front door are all that
  program. It runs no Anthropic code: the `claude` it drives is the user's.
- **One switchboard per person per computer**, in that person's own account. The
  operating system then keeps people apart, and the engine has no roles. It
  replaced `[users]` and `run_as`, which were bookkeeping inside one process.
- **Only the main switchboard dials** (`docs/link.md`). Control goes one way and
  the main one has to reach the machine, never the other way round. A second way of
  connecting would be a second thing to secure.
- **Any depth** (`docs/design/app/architecture.md`). A switchboard offers the one
  above it everything it can use itself; each link is the same link, names are
  paths, and there is no routing table and no second protocol. **There is no
  per-machine switch to forbid passing on**: whoever controls the machine above can
  run any command as that account there, and so use its link. A switch that looks
  safe and is not would be worse than none. Instead the yes says who comes with it,
  every machine shows who is above, someone new is announced, and `control leave`
  cuts them all off.
- **Pairing with a code** shown on the machine, then a yes there. The code never
  travels: both sides prove it over the two keys they saw, so a relay in the
  middle fails. After that each side pins the other's key. No certificate
  authority, nothing expires, nothing to copy by hand.
- **A machine learns the names of the others** under the same main one and whether
  they are online, nothing more, and of those above it their names, owners and
  accounts. A name is enough to show a person where their Mac sits; anything else
  would help whoever broke into one machine to the next. Without a connection both
  are unknown, not old: a stale "online" would be a lie.
- **The front door** (`docs/door.md`) gives several people on one computer one
  address. It runs unprivileged, with no agents, files or keys to machines. The
  owner checks matter because everyone behind it has an account on the same
  computer: it listens on a socket only it can create (anyone could take a port
  while it restarts and receive everyone's tokens); each end of an engine socket
  asks the system who is on the other; and `sudo switchboard door` refuses a
  program that anyone else could have changed, since its owner would become root.
- **No open port without a login.** `init` and `setup` leave the web listener off:
  every account on a computer can reach a loopback port. `auth` `none` and `dev`
  are refused beyond loopback.
- **`stdio` goes through the running engine** over the control socket, so local
  clients share its sessions and need no port. Without one it runs its own and
  takes the state directory's lock: two engines on one database would both pick up
  its sessions.
- **glibc 2.28, linked dynamically, not musl**, so that accounts and names from
  LDAP, systemd and mDNS resolve. Alpine is not supported.
- **Dropped**, and refused at start with a sentence saying what to do, because
  ignoring them would run an agent as the wrong person or in the wrong place:
  `[users]` and `run_as` (one switchboard per account), `host` over SSH (a key that
  is a general shell, and features missing on the far side), `[[peers]]`,
  `[peer_server]` and hand-made certificates (pairing replaces them),
  `peers import`. Linked machines are updated together, so there is no talking to
  older ones.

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
  `XDG_DATA_HOME`, else `~/.local/share`),
  table `session_v2`. A subagent is a child session (`parent_id` = the ACP
  session id, recursively for nested ones) with `time_busy`, `time_idle` and
  `idle_outcome`. Read-only, opened per poll, `busy_timeout` set. Chosen over
  OpenCode's HTTP API because `opencode serve` is a different process from the
  `opencode acp` that runs our session and its busy state is per process, while the
  database is the one record every process writes.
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
- The database path, poll and grace times can be set by tests only; there is no
  config knob.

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
- Restarts: SIGTERM, SIGINT or a restart over the control socket drains for up to
  10 min (`DRAIN_LIMIT`, a constant: nobody asked for a knob). While draining, sends queue and `start` is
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
  would otherwise park and resume the sessions of a server that is still running.
  `stdio` without a running engine and `archive` claim it too.
- Cost: a continued session spends tokens at startup; capacity limits apply
  (sessions beyond `max_live_sessions` get a note and stay parked, their queue kept).
- The service manager's stop timeout must exceed the drain limit (systemd
  `TimeoutStopSec`), and `KillMode` must not kill agent children before the
  drain ends; that lives in the deployer's unit, not here.

## Live list prices and a persisted default model

- Prices: a model may carry `price_ref` (`ollama:<name>` or `anthropic:<name>`).
  the engine scrapes the provider's public pricing page (HTML table for ollama,
  the markdown page for anthropic) at startup and every 12 h, only for sources
  referenced; there is no API for either. A failed fetch or a page whose table
  vanished keeps the last good values and logs one line. Resolution per model:
  live price, then `input_price`/`output_price`, then none ("no published
  price"). `ModelInfo.priceSource` / `pricedAt` say which. Scraping is brittle
  by nature, so the config prices stay as the fallback and nothing blocks on it.
- Default model: the dashboard can switch an agent's default among its catalog.
  It is stored in SQLite (`agent_defaults`) so it survives restarts, and beats the
  config (override, then the agent's `model`, then the catalog `default`). An
  override whose model left the catalog is ignored rather than deleted, so putting
  the model back revives it. Choosing the config's own default clears the
  override. A machine client cannot change it.

## Model rankings (LMArena)

- A model may carry `arena` (a name or list). the engine reads two LMArena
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
- Ranks are computed per agent catalog, not globally because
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
- The free tier is 100 requests per 24 h, so the board is paged
  sequentially (1 s apart, two retries per page), refreshes daily, and at
  startup skips the fetch when the stored board (`bench_boards`, id `aa`) is
  under 20 h old. A response with `x-ratelimit-remaining` below 10 stops the
  refresh and keeps the stored board. The API has no publication date, so the
  fetch date is used. Value remains LMArena-based on purpose.
- Snapshot boards have `axes` (LMArena boards keep `axis`). The two new bar
  colours are Okabe-Ito reddish purple `#cc79a7` (intelligence) and vermillion
  `#d55e00` (speed).

## Model rankings (Terminal-Bench)

- A model may carry `tbench`, its exact name in the Model column of the public
  leaderboard at tbench.ai. There is no API (robots.txt disallows `/api/`), so
  switchboard reads the leaderboard page itself: the Next.js flight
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

## Agent workspaces and attachments

- Per-agent `workspace`: validated at config load. `start` chooses the named
  workspace, else the agent's own, else the default. A machine client that may not
  use the agent's own gets the default it may use.
- Attachments go to `inbox/` inside the session's workspace: the agent already has
  read access there and its cwd makes the relative paths in the note correct. No
  separate staging area to clean up.
- Files are named `<UTC timestamp>-<clean name>` (plus `-2`, `-3` for repeats in
  one call) rather than probing for existing names, and created exclusively.
- Downloads refuse private addresses because switchboard runs with its own
  user's network reach, and a chat client must not be
  able to use it to read loopback services or the LAN. The check runs in the
  connection's DNS lookup (so a name cannot be validated and then resolve
  elsewhere), on literal IPs, and on every redirect hop, which is followed
  manually. This computer's own addresses are refused too.
  Tests inject a permissive policy; the default is strict.
- Limits: 8 MiB inline per call (the request body limit is 12 MiB for base64
  overhead); 50 MiB per download and 100 MiB per call, counted while streaming;
  60 s and 5 redirects per download; 10 files per call.
- All attachments are collected before anything is written or any session is
  created, so a bad one leaves no trace; a write failing midway can leave
  earlier files of the same call in `inbox/`.

## Control socket (2026-12-30)

- Contract: `docs/control-socket.md`, shared with the menu bar app; fixtures in `test/fixtures/control/`.
- `/v1/events` is event-driven: session writes, changes on linked machines and the
  start of a drain publish, at most one event per 250 ms (a drain at once). A 5 s recheck, only while someone
  listens, catches what has no event, such as an archived session. A status equal to the last one sent is not
  sent again, so an idle engine with a stream open does next to nothing.
- `since` is a `state_since` column the store sets when `state` changes; existing rows start at `updated_at`.
  Linked machines send it as `stateSince` on their session rows.
- A socket path longer than 103 bytes is not served (the kernel's limit):
  `serve` logs a warning and runs on.
- The socket is 0600, in a state directory the engine closes to others (0700).
- `POST /v1/restart` and SIGTERM share one drain, and a signal during a restart's drain joins it. Only a second
  signal exits at once.
- Sessions of a machine that is not answering are left out of the status: they are stale, and `machines` says so.
- An expired but refreshable Claude login is `signedIn: null`: Claude Code usually renews it by itself.

## The app and its packages (2026-12-30)

- Design: `docs/design/app/`. The menu bar app (`macos/`) and the engine are separate programs; the app talks to the
  engine only through the control socket and its command line, so the engine's language can change.
- Homebrew takes the engine out of launchd on every upgrade, while macOS still counts it as switched on. The app
  checks launchd itself (`launchctl print`) and registers the engine again. macOS can refuse that right after the app
  was replaced: `register()` says "Operation not permitted", the log of `backgroundtaskmanagementd` "invalid record
  generation" (seen on macOS 27.3.1, 0.25 s after the app opened). So the app asks until launchd has the engine, and
  after 30 s says what macOS said. `test-cask.sh` looks for a running engine after each step. Homebrew reopens an app it quit only
  on an upgrade, so the cask opens a closed one first. After an install or a reinstall the person opens it: the
  sandbox of `postflight_steps` does not let `open` through (error -10810), and `postflight` is deprecated.
- Windows take their size with `.intrinsicContentSize`. With `.preferredContentSize` the grouped Form in Settings and
  its window resized each other until AppKit ended the app. Drawing views to images did not show it, so
  `Switchboard --windows` (debug builds, run in CI) opens every window for real.
- `paths` and `status` answer for a config that is not valid TOML: a typo must not hide a running engine.
- Release: only `mac-sign` sees the certificate. It runs nothing from outside the repository and unpacks what the build job
  made away from its checkout, so a bad dependency can't swap the signing script.
- A release holds no Anthropic code. The Claude Agent SDK, whose licence reserves all rights, was never an option
  to ship, so `crates/claude-driver` speaks the protocol itself. The licences of the crates, Rust's standard library
  and SQLite ship with the program.
- Homebrew reads version "64" out of `…-linux-arm64.tar.gz`, so the formula states it. Its x86_64 url is outside the
  `on_*` blocks: a formula with no url on a Mac fails to load there. `brew audit --strict` on a Mac then calls the
  version redundant; on Linux it passes.
- The Mac linker's UUID covers object file paths; `-oso_prefix` makes the program the same from any checkout.
- The tap `jeffclimbsbikes/homebrew-tap` uses `master`.

## An update restarts every engine (2026-12-31)

- One installed program serves every account, and an update only restarts the engine of whoever made it. So each
  engine that a service manager starts again (`serve` with `SWITCHBOARD_SERVICE=1`) looks once a minute at the path
  it was started by: one `stat`, no watcher. Not `stdio` or a `serve` by hand: nothing would bring them back.
- Replaced means another device and inode, size or modification time. A running program keeps its inode, so a new
  file never has the same one. The time alone is not enough: release tarballs set it, and a release can be rebuilt
  under one version number, so the version says nothing either.
- The path is `argv[0]` when that is absolute (systemd), else the system's answer (launchd passes a bare name). On
  Linux `/proc/self/exe` is the real file, which Homebrew leaves behind when it moves its links.
- It restarts when the new program was the same at two looks, is whole, answers `--version`, and its `check` can read
  the config, and nothing ran at two looks in a row: 2 to 3 minutes after an update on an idle engine. One that fails is
  logged once, tried again every 10 minutes, and the old engine goes on.
- The config is checked because nobody is watching this restart: an engine that refuses it would be started over and
  over. A Linux program that is cut off can answer both questions, since its end is only read when needed, so its
  length is compared with its header. A crash later in the start is not caught.
- Nothing runs: no turn, subagent, question, login, archive run or pairing under way, and no message kept in a
  queue, since a restart would send one that `stop` had held back. Sessions of other machines do not count.
- No upper limit. The old program works as well as before, a question can wait for days, and a limit would cut off
  work nobody asked to cut. Whoever wants the new one sooner restarts by hand.
- macOS, tried with a small ad-hoc signed app: a process whose app is moved away and deleted runs on, but
  `codesign -v <pid>` fails from then on. One whose file is written over in place is killed (SIGKILL) at the next page
  it reads, and launchd starts it again.
- `brew upgrade` by the same person stops the engine before it moves the app, so there is nothing left to notice.
  The Mac app asks only an engine older than itself to restart: with another person's update, the app in memory is the
  old one and would have cut off the new engine.
- `--look-every` exists for the tests.

## Agents that give way (2026-12-31)

- `background = true` on an agent. Background mode on a Mac (`setpriority` with `PRIO_DARWIN_BG`), because a nice value
  changed nothing there; nice 19 elsewhere. Measurements: `docs/design/app/architecture.md`.
- Set in the child between fork and exec. From outside after the start, whatever the agent had already started would
  miss it, and on Linux its other threads too. A wrapper (`taskpolicy`, `nice`) would hide "not found" errors. The
  price is the only `unsafe` in the repository, in `claude-driver/src/process.rs`.
- The system hands it on to every child. The process macOS holds responsible for privacy permissions stays the same
  (compared with and without it).
- No I/O priority of its own on Linux: without one it follows the nice value (`ioprio_set(2)`).

## Setup on Linux says only what is true (2027-01-01)

- After starting or restarting the service, `setup` waits up to 20 s for a service engine to answer (45 s while
  systemd still has it running, since a login shell may take 30 s). Otherwise the step failed, with what is wrong with
  the state directory or config and the unit's last journal lines. Not every system keeps a journal a user can read,
  hence the direct checks.
- A status `setup` cannot read is an older engine. It is restarted through systemd, which it need not understand.
- `stdio` waits, at most 25 s (Claude Code gives a server 30 s to start), for an enabled service instead of taking the state lock in the gap of a restart. It reads the unit's
  links rather than asking systemd: an MCP client may have no session bus.
- The unit restarts after 2 s, and from systemd 254 on backs off to 15 s, never further, because systemd does not
  reset its count after a good start and every later restart would pay for old crashes. No start limit: systemd 245
  (Ubuntu 20.04) has no backoff, and a limit there would leave a service off after a passing problem.
- Unless `[http] enabled` says so, the web listener is on only with `auth.login = "cloudflare-access"`. A config
  without `[http]` and without that sign-in used to serve on `listen`, and has to say so now.
- A service whose login shell does not answer in 30 s starts with the `PATH` `setup` saw (`login-path` in the state
  directory), asks again later, and restarts when idle if the shell then names more folders.
- The Homebrew formula has no `service` block: two units for one engine failed each other. `setup` takes over one
  `brew services` made.

## Connecting machines that can be repaired (2027-01-01)

- **The code is spent when the request reaches a person, not when it is proven.** Between the two it is held for the key that
  proved it, for 30 s. Otherwise a lost answer, or a name that is taken, cost a walk to the other computer for a new one.
  Nobody else gains: the holder is known by its key, and a wrong try counts as before.
- **The yes counts for good at the main one's first call.** Chosen over a commit message in both directions, which can be lost just
  the same, and over writing unfinished pairings down on the main one, which would need its own cleaning up. Ten minutes is as
  long as the main one waits for the yes. What stays one-sided is a main one that heard the yes and never reached the machine again: it
  shows the machine as not answering, and drops it as soon as the machine says it does not know it.
- **A known key needs no code for a new address.** The code proves who a stranger is; the handshake proves that for a pinned
  key already. The address is changed only after the machine has answered over that connection.
- **A machine set up again is never replaced in silence**, and not while the old one answers: otherwise anyone with a code of
  their own could take a name, and with it the agents people send work to.
- **The Mac app can do what `switchboard add` can.** A machine that only moved is controlled already and shows no code, so a
  window that insists on one cannot repair it. The code is optional there and asked for when the engine says it is needed.
- **The printed address is checked, not put together.** `<host name>.local` was wrong on a Mac whose Bonjour name differs, and on
  most Linux servers, which serve no such name. A Mac is asked for its name (`scutil --get LocalHostName`); elsewhere one
  multicast DNS question is sent, and the answer has to be an address of this computer. No library: one packet.
- **The port is kept once it is chosen**, because the main one stores it. Only without `listen` in the config.
- **A broken part stops itself only.** A link key with the wrong mode, or a missing door account, used to stop the
  engine and everyone's sessions with it. Now it starts, `status` names the problem, and the part comes back by itself. It fails closed:
  a key is never replaced in silence, and a missing door opens nothing else. A config that would be unsafe (a door next to a
  port without a sign-in) is still refused at the start.
- **Unchanged lists are answered with a 304.** The hash is of the whole answer, so no part of the tree has to keep count of changes.
  The machine still puts the answer together; only the traffic is saved.
- **The Mac log is cut while it runs.** launchd keeps the file open, so it cannot be moved away: it is copied to `engine.log.1` and
  emptied in place. What is written between the two is lost.
- **Local Network permission on a Mac** (Apple TN3179): there is no way to ask whether it was denied, so the hint is added when a LAN
  address fails with "No route to host" or a `.local` name has no address, and is worded as a possibility.
