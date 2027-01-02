# switchboard

**An MCP server that turns coding agents into something you can delegate to by talking.** Start, steer, answer and resume [Claude Code](https://code.claude.com) or any [Agent Client Protocol](https://agentclientprotocol.com) agent (OpenCode, Codex, Gemini CLI, ...) from any MCP client, including claude.ai on your phone, by voice.

You talk to Claude. Claude hands the work to a real coding agent on a computer you control, relays the agent's questions back to you, and you get a ping when it is done.

![A conversation](docs/design/app/diagrams/2-conversation.svg)

## Why

Regular Claude, in the app or by voice, is a good place to think out loud, but it cannot touch your code. Coding agents can, but they live in a terminal on your machine. The goal: say "build me a packing list app", walk away, and have a real agent do it, asking you the one question it needs to ask, while you are in the car.

Existing options did not cover that:

- **Terminal scrapers and remote-session bridges** drive tmux or an undocumented API. They can start work, but they cannot answer an agent's questions or approvals.
- **Phone apps for one agent** are tied to one vendor and one client.
- **Long blocking calls** break on flaky mobile and voice connections, which cut tool calls off after a short time.

switchboard is the missing control plane: one small program whose MCP tools map to how you would talk about the work, whose calls always return quickly, and whose sessions survive restarts and hang-ups. It works alone on one computer, and it can control your other computers.

## How it works

- **Sessions.** Each `start` makes a session: an agent working in one of the folders you listed (a *workspace*), named by a short word like "otter". It is `starting`, `working`, `waiting` (on you), `idle`, `parked`, `failed` or `closed`. Idle sessions park after 30 minutes and `send` resumes them with their context.
- **Bounded waits.** No tool call blocks longer than `max_wait` (25 s). Long work is followed with `wait`. Hang up mid-build and nothing is lost.
- **Questions and approvals.** When the agent asks something, the session goes to `waiting` and Claude gets the question with its options. Claude answers from what you already said or asks you, and passes your words to `respond` ("blue", "2", "allow", "deny", "always").
- **Queue or interrupt.** Messages sent to a busy session are queued and delivered together as its next turn. `send` with `now: true` interrupts instead.
- **Restarts.** On a restart or stop, running turns get time to finish (10 minutes; a Mac's launchd allows one). Sessions that were cut off, by that or by a crash, resume by themselves and carry on.
- **Subagents.** Subagents that Claude Code and OpenCode start are tracked, and a session with some still running is not parked.
- **Notifications.** When a turn ends, fails or needs you and nobody is waiting on it, you get a message through Telegram, ntfy or a command of yours. An unanswered question is repeated after 10 minutes.

Claude Code is driven through its own stream-json protocol ([docs/claude-driver.md](docs/claude-driver.md)), other agents through ACP. switchboard contains no Anthropic code: it runs the `claude` you installed, signed in as you.

| Tool | What it does |
| --- | --- |
| `agents` | agents, their models, and workspaces, with descriptions and a usage hint |
| `start` | new session on a task (`prompt`; optional `agent`, `workspace`, `model`, `title`, `attachments`) |
| `send` | follow-up; resumes a parked session, queues if busy, `now` interrupts |
| `wait` | progress since a cursor: activity, a question, or the reply |
| `respond` | answer a question or approval in your words |
| `sessions` | all sessions, one line each |
| `stop` | `interrupt` the turn, `clear_queue`, or `close` the session |
| `refresh` | restart an idle agent, conversation intact, so it reloads instructions, skills and MCP servers |
| `history` | search live and archived sessions (with `[archive]`, or when controlling other machines) |

`start` and `send` take up to 10 files as `attachments`, each a `url` or inline `data` with a `name`. They are saved in `inbox/` in the workspace. Inline data may total 8 MiB; downloads 50 MiB each and 100 MiB per call, and only from public addresses.

## Install

Install and sign in to the agents you use (Claude Code, OpenCode) yourself. switchboard does not include them.

### Mac (macOS 14 or later, Apple silicon)

```sh
brew install --cask jeffclimbsbikes/tap/switchboard && open /Applications/Switchboard.app
```

Or take the disk image from the [releases page](https://github.com/jeffclimbsbikes/switchboard/releases). The menu bar app asks which folders and agents to use, then runs the engine in the background: it starts at login, comes back after a crash, and keeps running when you quit the app. If agents need Full Disk Access, you grant it to Switchboard once.

### Linux (arm64 and x86_64)

glibc 2.28 or newer. Alpine and other musl systems do not work.

With [Homebrew](https://brew.sh):

```sh
brew install --formula jeffclimbsbikes/tap/switchboard
switchboard setup
```

Or with the tarball:

```sh
version=0.1.0                                             # the release you want
arch=$(uname -m); [ "$arch" = aarch64 ] && arch=arm64
url=https://github.com/jeffclimbsbikes/switchboard/releases/download/v$version
curl -fLO "$url/switchboard-$version-linux-$arch.tar.gz" -O "$url/SHA256SUMS"
sha256sum -c --ignore-missing SHA256SUMS
mkdir -p ~/.local && tar -xzf "switchboard-$version-linux-$arch.tar.gz" -C ~/.local --strip-components=1
~/.local/bin/switchboard setup              # put ~/.local/bin on your PATH for what follows
```

`setup` asks for folders, agents, your email, whether to run in the background (a systemd user service) and whether another switchboard may control this computer. It says what it will do before it does it, and can be run again to change things. It waits until the service answers; if something cannot be done it says why and exits 1. It works over SSH; the service needs a systemd user session, which `su` and `sudo` do not give. It is the only way to install the service: there is no `brew services` for switchboard, and `setup` takes over one that Homebrew made earlier. Without a terminal it asks nothing and takes everything as options (`switchboard setup --help`).

On a Mac, `switchboard setup` works too, but running in the background is switched on in the app, so someone has to do that once at the screen.

### Updating and removing

| Installed with | Update | Remove |
|---|---|---|
| Homebrew, Mac | `brew upgrade --cask switchboard` | `brew uninstall --cask switchboard` (`--zap` also deletes config, state and logs) |
| Homebrew, Linux | `brew upgrade --formula switchboard` | `systemctl --user disable --now switchboard`, delete `~/.config/systemd/user/switchboard.service`, `brew uninstall --formula switchboard` |
| Tarball | unpack the new one over the old, then `systemctl --user daemon-reload` | `systemctl --user disable --now switchboard`, delete `~/.local/bin/switchboard`, `~/.local/share/doc/switchboard`, `~/.local/share/systemd/user/switchboard.service` and `~/.config/systemd/user/switchboard.service` |

An engine that runs in the background notices within a few minutes that its program was replaced and restarts once nothing is running. That holds for everyone who uses switchboard on that computer, not only for who updated it. To have the new one at once, restart it: "Restart Engine" in the app, or `systemctl --user restart switchboard`.

On Linux your config stays in `~/.config/switchboard` and your sessions in `~/.local/state/switchboard`.

## First use: from Claude Code

`setup` ends by printing this line with the program's full path:

```sh
claude mcp add switchboard -- "$(command -v switchboard)" stdio
```

Then ask Claude Code to start a session on a task. `stdio` talks to the running engine over a private socket, so no port is open and nothing needs a login. If no engine is running, it runs one of its own for as long as the client is connected; where the background service is switched on (Linux), it waits for that one instead, so a restart never leaves two engines after the same sessions. Claude Desktop and other local MCP clients can run the same command.

## From claude.ai

claude.ai needs a public HTTPS address and a sign-in. A fresh setup has neither: it opens no web port at all. The tested way is a Cloudflare Tunnel (your computer dials out, no open ports) with Cloudflare Access for the sign-in.

1. Point a tunnel for `switchboard.example.com` at `http://127.0.0.1:8787` (the `listen` address in your config).
2. Make two Access applications:

   | Host and path | Policy | Why |
   |---|---|---|
   | `switchboard.example.com/authorize` and `/dashboard` | allow your email | the steps a person takes; switchboard checks the Access token itself |
   | `switchboard.example.com` (the rest) | bypass | claude.ai's servers call these; switchboard checks its own tokens |

   The more specific path has to win. Check with `curl` from outside your network. If you use a WAF, skip it for Anthropic's address range, `160.79.104.0/21`.
3. In the config, change `[http]` to `enabled = true` and add the sign-in (`public_url` goes above the first `[section]`):

   ```toml
   public_url = "https://switchboard.example.com"

   [http]
   enabled = true

   [auth]
   login = "cloudflare-access"
   team = "your-team"                  # your-team.cloudflareaccess.com
   aud = "..."                         # AUD tag of the first application
   allow = ["alex@example.com"]
   ```

4. Restart (the app's "Restart Engine", or `systemctl --user restart switchboard`) and add `https://switchboard.example.com/mcp` as a custom connector in claude.ai.

Everyone in `allow` gets everything this switchboard can do. For several people with their own files and logins, see [A computer shared by several people](#a-computer-shared-by-several-people). Another HTTPS proxy can carry the traffic, but the sign-in is Cloudflare Access.

On Linux, a service stops when your last login ends unless lingering is on (`loginctl enable-linger`, which `setup` offers).

## Control another machine

![One person's laptop, a home server and the machines it controls](docs/design/app/diagrams/08-machines.svg)

Every computer runs the same program. One of them, the **main** one, can run agents on the others. Control goes one way only: the main one controls the machine, and the machine can do nothing to the main one. It learns the names of the main one’s other machines and whether they are online, nothing more.

On the machine that will be controlled (here `mini`):

```sh
switchboard control open          # shows its address and a code
```

On the main one:

```sh
switchboard add mini.local        # the address as shown there; asks for the code
```

Then, back on `mini`, allow it (`control open` asks right there on a terminal; otherwise `switchboard control allow`). Nothing connects until someone there says yes. The Mac app does all of this in windows, and the main one's web dashboard can add a machine too. Both engines have to be running.

- **Names.** The main one sees the machine's agents and folders as `mini/claude` and `mini/dev`. On `mini` itself they stay `claude` and `dev`. Set the machine's name with `name` under `[link]`.
- **Network.** The main one dials; the machine listens (port 8788, or the next free one when someone else on that computer uses it) and never dials. The main one has to reach that address.
- **A new address?** Run `switchboard add <new address>` on the main one. It knows the machine by its key, so there is no code.
- **Set up again?** Add it as if it were new; `add` offers to replace the old entry of that name.
- **Something in the way?** `switchboard control` on the machine and `switchboard machines` on the main one say what, and which command helps.
- **The code** works once, for 10 minutes. After pairing each side accepts only the other's key.
- **One main one per machine.**
- **What it can do:** anything your account on that machine can do, through an agent.
- **Ending it:** `switchboard control leave` on the machine, or `switchboard machines remove mini` on the main one. A machine that is off when the main one removes it is not told, so remove it there too. Ending control does not undo what was done while it lasted.

`switchboard machines` and `switchboard control` show who controls whom. The protocol is [docs/link.md](docs/link.md).

### Any depth

A machine can control others too, and whoever controls it can use them through it. Your laptop controls `homeserver`, that controls `workstation`, that controls `studio`, and from the laptop you run `homeserver/workstation/studio/claude`. As many links as you like, and you can use every machine on the way directly as well.

![The same agent, as each machine in a chain of four calls it](docs/design/app/diagrams/11-any-depth.svg)

- **A yes covers everyone above.** Letting `workstation` control `studio` lets `homeserver` and the laptop do it too. The question names them, and every machine shows who is above it.
- **Keys stay between neighbours.** The laptop never gets a key to `studio`, and need not be able to reach it.
- **A cut in the middle** stops no work. What is beyond it shows as away, and what happened there arrives once when the link is back. If a machine on the way restarts while the one above it is away, its waiting notices are gone, but the sessions still show.
- **Loops are refused.** [How it works](docs/design/app/architecture.md#any-depth).

## A computer shared by several people

![Two people, two accounts, one front door](docs/design/app/diagrams/09-accounts.svg)

A switchboard belongs to one person and runs in their own account. So on a shared computer each person runs `switchboard setup` in their own account, with their own folders, Claude login and machines.

For one public address for all of them there is the **front door**. It runs under its own account, signs people in, and passes each request to that person's switchboard over a local socket. It runs no agents and reads nobody's files. An administrator sets it up:

```sh
sudo "$(command -v switchboard)" door setup     # asks, shows what it will do, then does it
sudo /usr/local/libexec/switchboard-door door people add sam@example.com sam
```

`setup` prints the `[door]` lines each person adds to their own config. Before running anything with `sudo`, read which program to run in [docs/door.md](docs/door.md): whoever can change that file becomes root. Linux with systemd is tested with real accounts; setup on a Mac is tested only against a simulated computer.

An administrator can enter every account, and whoever controls the front door can act as anyone it knows.

## Dashboard

- **In the Mac app:** what is running, each session's conversation, answering questions, sending messages, stopping, and who controls whom. No web port needed.
- **On the web**, also on a phone (it can be added to the home screen): `https://switchboard.example.com/dashboard`, behind the same sign-in. It shows what is running, sessions and their history, usage, the models, connected clients and the tool contract. You can answer questions and approvals, add and remove machines, change an agent's default model, and sign Claude Code in again when its login has expired. You cannot start sessions or send messages there.
- **In a terminal:** `switchboard status`.

## Configuration

`~/.config/switchboard/config.toml` (or `--config`, or `$SWITCHBOARD_CONFIG`). `setup` or the app writes the first one; after that it is yours to edit. [switchboard.example.toml](switchboard.example.toml) is the reference for every setting.

You will mostly touch:

- `[agents.<id>]`: `driver = "claude"` (with `executable`, `model`, `permission_mode`, ...) or `"acp"` (with `command`).
- `[workspaces]`: the folders agents may work in.
- `description` on either, so Claude can pick the right one.
- `background = true` on an agent, if the computer has more important work, such as a local model: the agent and its builds then give way to it, and take longer.

```sh
switchboard check       # is the config valid, are the agents and folders there
switchboard paths       # where the config, state and control socket are
switchboard grants      # who is signed in (--revoke signs everyone out)
```

Restart the engine after a change. switchboard refuses a config that other accounts can change.

A local program without a browser (a job runner) can have its own token, limited to some agents and folders: `[machine_clients.<name>]` in the example. It works over HTTP from the same computer, when a sign-in is configured.

## Models

Give an agent a `models` list and Claude picks one per session with its cost in view; `start` then accepts only those. An agent's `model`, or a default chosen on the dashboard, wins over the list's `default`.

Each model can show a price (typed in, or kept current from Ollama's or Anthropic's pricing page with `price_ref`) and ranks within the list from [LMArena](https://lmarena.ai) (`arena`), [Terminal-Bench](https://www.tbench.ai/leaderboard) (`tbench`) and [Artificial Analysis](https://artificialanalysis.ai) (`aa`, needs a free API key). Names must match exactly; nothing is guessed. Prices are list prices for comparison, not your bill.

## Usage

The web dashboard shows cost and tokens per session and Claude's plan windows as Claude Code reports them. Two optional sources are off until configured: Ollama's usage (`[usage.ollama]`) and a probe that asks Claude Code for the plan windows without sending a prompt (`[usage.claude]`, experimental). Both rest on undocumented endpoints. The `agents` tool ends with a one-line hint so Claude can steer toward a cheaper agent.

## Archive

With an `[archive]` section, sessions left alone for 35 days are summarized by an agent you choose, written as markdown files with an `index.jsonl`, and only then removed. The `history` tool and the dashboard search them, and new sessions are told where they are. It runs daily; `switchboard archive --dry-run` lists what is due, and `switchboard archive` does it now (stop the engine first).

## Security model

switchboard runs coding agents with whatever permissions you give them. With `bypassPermissions`, anyone who can call it can run code as you. It has no sandbox of its own.

- **One person, one account.** The engine and its agents run as you, with your files and logins. There are no roles inside it.
- **No open port unless you ask.** The web port is off unless the config turns it on (`enabled = true` under `[http]`) or sets up Cloudflare Access, which `enabled = false` still overrides: local clients and the app use a socket only your account can open.
- **A web port needs a sign-in.** `auth` `none` and `dev` are refused beyond loopback. On loopback they are still open to every account on the computer, so set them only where you are the only one; `serve` and `check` warn about it.
- **Remote access** is OAuth with an email allow list. Tokens are stored hashed. A refresh token is good for 30 days from each use and a reused one ends the whole grant. Removing someone in Cloudflare does not end their tokens; taking them out of `allow` and restarting does.
- **Linked machines** pin each other's keys. See [Control another machine](#control-another-machine).

## Building from source

With [rustup](https://rustup.rs), which picks the version in `rust-toolchain.toml`:

```sh
git clone https://github.com/jeffclimbsbikes/switchboard && cd switchboard
cargo build --release -p switchboard      # target/release/switchboard
macos/build.sh                            # the Mac app, signed for this machine only
```

Working rules: [AGENTS.md](AGENTS.md).

## How it is tested

GitHub runs these for every change, on clean Linux and Mac machines. They need no model and no account. The two that are run by hand say so.

**A network of machines.** `make network-test` builds the engine, starts a small home network in Docker and uses it the way people do: two people, each with their own account and switchboard on every machine, pair them, run agents from one on the other, and pull the plug. You only need Docker.

![Two machines with two people each, an intruder, and a real Mac that can join](docs/design/app/diagrams/10-test-network.svg)

Each scenario gets its own machines and network, so they all run at once, and everything is removed afterwards:

- **Pairing:** two people pair at the same time and see only their own machines. The address works as printed, pairing survives a cut connection and a killed engine on either side, and a machine that moved is found again.
- **Walls:** the other account on the same computer can read nothing and connect to nothing.
- **Front door:** real sign-ins, forged ones, people who are not on the list, and someone who is removed.
- **Attacks:** an intruder in the middle of the connection, wrong codes by the hundred, and a machine that only pretends.
- **Life:** a machine is paused, cut off or killed in the middle of work. Nothing is lost and nothing runs twice.
- **Four in a row:** each machine can reach only the next one. The first runs an agent on the last, all four are used at once, the ones in the middle are cut off, paused and killed with messages on their way, two people do it side by side, and a loop is refused.
- **Eight in a row:** how much delay and memory each link adds.
- **Upgrade and memory:** state written by an older version still opens, and an idle engine stays under 30 MB.

macOS cannot run in Docker, so by hand, `MAC=1 make network-test` lets the Mac you run it on join as one more machine. Details: [test/network/README.md](test/network/README.md).

**The rest.** `cargo test` covers the parts, and a black-box suite that starts the real program, kills it at bad moments and fills its disk; it also runs against the finished packages. `test/door/run.sh` sets up the front door on a Linux system with real accounts. `test/linux-setup/run.sh` installs the program for an ordinary user on a Linux system with systemd, runs `setup`, reboots it, and breaks it to see that `setup` says so. On GitHub's Macs the app opens every window, is installed, upgraded and removed with Homebrew, and has its program replaced while it runs. A few tests drive a real Claude Code on a real model; those are run by hand.

## More

- [docs/NOTES.md](docs/NOTES.md): decisions and why.
- [docs/design/app](docs/design/app/architecture.md): the design of the app, machines and people.
- [docs/control-socket.md](docs/control-socket.md): how the app and the command line talk to the engine.
- [docs/design/research](docs/design/research): prior art, agent protocols, sign-in.

## License

MIT
