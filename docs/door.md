# The front door

For a computer where several people each have their own switchboard. One public address: it signs people in and hands each
request to that person's engine. Code: `crates/engine/src/door/`. With one person there is none, and the engine signs its
owner in itself.

`switchboard door serve --config /etc/switchboard/door.toml` runs as its own account without a login (`switchboard-door`, on a
Mac `_switchboard-door`), never as root. It runs no agents and reads no one's files or keys.

```toml
listen = "unix:/run/switchboard/switchboard-door/door.sock"
public_url = "https://switchboard.example.com"
state_dir = "/var/lib/switchboard-door"

[auth]                      # as in the engine; "none" and "dev" are refused
login = "cloudflare-access"
team = "example"
aud = "..."

[people]                    # who may sign in, and the account on this computer each one gets
"alex@example.com" = "alex"
"sam@example.com" = "sam"
```

`allow` is not used here: `[people]` is the list. The file and every directory above it must belong to root or the door's own
account and not be writable by others. The account of a person is never root and never the door's own.

## Where it listens

Everyone the door serves has an account on the same computer, so its own address must be one that only it can take. Any account
can listen on `127.0.0.1:8787` while the door restarts, and would then be handed everyone's tokens by the tunnel. So the door
listens on a Unix socket in its own directory, which `cloudflared` (`service: unix:/run/…/door.sock`), Caddy and nginx can all
use. `listen = "127.0.0.1:8787"` works and warns at each start; it is for a proxy that cannot use a Unix socket.

For the same reason an engine with `[door]` and `auth.login` `none` or `dev` must not listen on a port
(`http.enabled = false`): every account on the computer could use it.

## The way in

- Each engine with `[door]` in its config listens on `/run/switchboard/<account>/engine.sock` (Linux) or
  `/var/db/switchboard/<account>/engine.sock` (Mac, where `/var/run` is emptied at each start and a group can write to it).
  `door setup` makes the account, the config, the service, and one directory per person, owned by that person,
  mode 0711, inside one that belongs to root.
- When the engine cannot make that socket (the door's account or the directory is missing), it runs without it, says why in its
  log and in `switchboard status`, and tries again every 10 s. Nobody gets in another way meanwhile: it opens nothing instead, and
  a port without a sign-in next to `[door]` is refused as before.
- The socket's mode lets every account connect. The engine asks the system who is on the other end (`SO_PEERCRED`,
  `LOCAL_PEERCRED`) and answers only its own account and the door's.
- The door connects only when the socket file belongs to the account it looked up, and sends nothing before the system said that
  the process behind it does too. The path comes from the config, never from the request. Every request gets its own
  connection, so no two people ever share one.
- It forwards `/mcp`, `/dashboard` and `/dashboard/*`, streams included, after removing every `x-switchboard-*`,
  `authorization`, `cookie` and `cf-access-*` header, those that belong to one connection only (`connection` and what it names,
  `upgrade`, …) and trailers. Then it adds `x-switchboard-email`. The engine believes that header only on this socket, and
  refuses a request from the door without exactly one.
- An answer is not trusted either, because a person decides what runs in their account and everyone shares one web address.
  Only the headers in `ANSWER_HEADERS` (`proxy.rs`) pass: no cookies, nothing that speaks for the whole address. Every answer is
  `cache-control: no-store`, whatever the engine said: a cache in front, such as Cloudflare's, would otherwise serve one
  person's `/dashboard/x.js` to the next. Browsers asking for a service worker are refused.
- Everything about signing in stays in the door: OAuth, its metadata, tokens (its own database), and the dashboard's login
  page.
- An email that is not listed gets the same refusal as a wrong login, and nothing says who else exists. An engine that is
  not running: 503 with a plain sentence, for MCP as a JSON-RPC error. A socket that belongs to someone else looks the same from
  outside and is in the door's log.
- `[people]` is read again on `SIGHUP` and at each start. Removing someone, or giving their email another account, ends their
  tokens and open streams at once, also when it happened while the door was off: it remembers the list it last served. A file
  that cannot be used is reported and the list stays as it was.

## Setting it up

`door setup` shows what it will do and asks. `door people [add <email> <account> | remove <email>]` changes the list and tells
the door. Both need `sudo`, can be repeated, and take `--dry-run`.

The service runs a copy of the program that belongs to root: `/usr/local/libexec/switchboard-door`, on a Mac
`/Library/PrivilegedHelperTools/switchboard-door`. The original often belongs to one of the people, who could otherwise replace
it and become everyone.

The same is true of `sudo switchboard`: whoever owns that program decides what root does. So as root both commands first look
at the program they are, every directory above it and every link on the way. All must belong to root or to the administrator
who called `sudo`, and nobody else may write there. (Two groups may: `admin` on a Mac, whose members can all use `sudo`, and on
Linux the administrator's own group.) A Homebrew that belongs to you works with your `sudo`, and is refused with anyone else's.

**This catches a mistake, not an attack.** A program that was already replaced does not check itself, and has root the moment it
is started. It also does not see access lists (`ls -le`, `getfacl`), and root's shell without `sudo` counts as nobody's. What
decides is which program you put `sudo` in front of:

| To | Run | Why it is safe |
|---|---|---|
| set up the first time | `sudo <your download> door setup` | you fetched it with your own account into your own home, and compared its checksum with the release |
| change people, or anything in the config | `sudo /usr/local/libexec/switchboard-door door people …` (or `door setup …`) | only root can have changed that copy |
| upgrade | `sudo <your new download> door setup` | as the first time |

- The door's own copy cannot upgrade itself: its `door setup` finds the program already in place, and says so.
- `sudo switchboard door setup` after an upgrade is the same as the last row only if your own account installed that
  switchboard. If someone else did, or you are not sure, download it yourself.
- Never `sudo cp` or `sudo install` someone else's copy to a safe place first. That makes their program root's.
- An upgrade of switchboard does not upgrade the door. Until `door setup` ran again, the door is the old version.

## Tests

`cargo test -p switchboard door::` runs both ends over real sockets in one account. `test/door/run.sh` does the rest on a Linux
computer with systemd in a container: it runs `door setup` for real and shows that the accounts alex, sam and the door's own
cannot reach, read or stand in for each other, and whose program `sudo` accepts. Setup on a Mac is only tested against a computer in memory.

## Limits

- Whoever controls the door can act as everyone it knows, and an administrator can enter every account. The door is therefore
  small, and the engine never gets a way to ask it for anything.
- One person has at most 64 connections. Each counts from the moment its request is known to be theirs until the answer was
  written or the connection carries someone else's request. For one more, the oldest that is only waiting is closed; when all
  are busy the answer is 429. A client that takes nothing of its answer for 60 s is cut off.
- All connections without a signed-in request (new, idle, signing in, strangers) share 512 others. When those are used up, the
  one that has waited longest is closed. So holding on keeps nobody out, and never touches a signed-in request. Someone who
  opens many hundreds of new connections every second can still get in the way of new requests; that is for the proxy or
  Cloudflare in front to stop.
- Removing someone does not call back what was already handed to their connection. Removing them in Cloudflare alone does not end
  their tokens here, which renew for 30 days at each use; removing them from `[people]` does.
