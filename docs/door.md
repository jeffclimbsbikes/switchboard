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
  `sudo switchboard door setup` makes the account, the config, the service, and one directory per person, owned by that person,
  mode 0711, inside one that belongs to root.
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

`sudo switchboard door setup` shows what it will do and asks. `sudo switchboard door people [add <email> <account> | remove
<email>]` changes the list and tells the door. Both can be repeated, and take `--dry-run`.

The service runs a copy of the program that belongs to root (`/usr/local/libexec/switchboard-door`, on a Mac
`/Library/PrivilegedHelperTools/switchboard-door`). The original often belongs to one of the people, who could otherwise
replace it and become everyone. After an upgrade, run `door setup` again.

## Tests

`cargo test -p switchboard door::` runs both ends over real sockets in one account. `test/door/run.sh` does the rest on a Linux
computer with systemd in a container: it runs `door setup` for real and shows that the accounts alex, sam and the door's own
cannot reach, read or stand in for each other. Setup on a Mac is only tested against a computer in memory.

## Limits

- Whoever controls the door can act as everyone it knows, and an administrator can enter every account. The door is therefore
  small, and the engine never gets a way to ask it for anything.
- Someone signed in can use up their own 64 requests, never another person's. Someone with an account on the computer can
  open enough connections to keep others out for a while.
