# The front door

For a computer where several people each have their own switchboard. One public address: it signs people in and hands each
request to that person's engine. Code: `crates/engine/src/door/`. With one person there is none, and the engine signs its
owner in itself.

`switchboard door serve --config /etc/switchboard/door.toml` runs as its own account without a login (`switchboard-door`).
It runs no agents and reads no one's files or keys.

```toml
listen = "127.0.0.1:8787"
public_url = "https://switchboard.example.com"
state_dir = "/var/lib/switchboard-door"

[auth]                      # as in the engine; "none" is refused
login = "cloudflare-access"
team = "example"
aud = "..."

[people]                    # who may sign in, and the account on this computer each one gets
"alex@example.com" = "alex"
"sam@example.com" = "sam"
```

`allow` is not used here: `[people]` is the list. The file must belong to root or the door's own account and not be
writable by others.

## The way in

- Each engine with `[door]` in its config listens on `/run/switchboard/<account>/engine.sock` (Linux) or
  `/var/run/switchboard/<account>/engine.sock` (Mac). `sudo switchboard door setup` makes the account, the config, the
  service, and one directory per person, owned by that person, mode 0711.
- The engine asks the system who is on the other end (`SO_PEERCRED`, `LOCAL_PEERCRED`) and answers only its own account and
  the door's.
- The door connects only when both the socket file and the process behind it belong to the account it looked up. The path
  comes from the config, never from the request.
- It forwards `/mcp` and `/dashboard*` as they are, streams included, after removing every `x-switchboard-*`,
  `authorization`, `cookie` and `cf-access-*` header, and adds `x-switchboard-email`. The engine believes that header only on
  this socket.
- Everything about signing in stays in the door: OAuth, its metadata, tokens (its own database), and the dashboard's login
  page.
- An email that is not listed gets the same refusal as a wrong login, and nothing says who else exists. An engine that is
  not running: 503 with a plain sentence, for MCP as a JSON-RPC error.
- `[people]` is read again on `SIGHUP` and at each start. Removing someone ends their tokens and open streams at once.

## Limits

Whoever controls the door can act as everyone it knows, and an administrator can enter every account. The door is therefore
small, and the engine never gets a way to ask it for anything.
