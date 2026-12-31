# Linking two switchboards

The **main** switchboard controls the other one, the **machine**. The main one dials; the machine listens and never dials.
Each side belongs to one person's account. Code: `crates/engine/src/link/`.

## Keys

Each engine makes one ECDSA P-256 key the first time it needs one: `<state_dir>/link/key.pem` (0600, in a 0700 directory).
It is refused when another account could have read it. The self-signed certificate is made from it at every start and not
stored. A certificate's names and dates mean nothing; the only identity is the **key hash**, SHA-256 of the certificate's
SubjectPublicKeyInfo, read by the same parser that checks the handshake signature, so that both always mean the same key.

The connection is TLS 1.3 only, with both sides presenting their certificate. Verifiers always check the handshake
signature against the certificate shown. Sessions are never resumed and there is no early data: both would skip the
certificates. After pairing the main one accepts exactly the key hash it stored, during the
handshake. The machine accepts any certificate in the handshake, and then answers only the pairing requests to a key it
does not know.

Table `link_peers` in the database: `role` (`machine` or `upstream`), `name` (unique per role), `address`, `key_hash`,
`owner`, `account`, `added_at`. At most one `upstream`.

## Code

12 characters from the 32 of Crockford's base 32, 60 random bits, shown as `XXXX-XXXX-XXXX`. Reading ignores case, dashes
and spaces, and takes O as 0 and I or L as 1. Kept only in memory. One use, 10 minutes, gone after 5 wrong tries. Making a
new one ends the old one and refuses whoever was still waiting on it. Someone in the middle who gets the main one's proof
can try codes against it offline, but has only the 10 minutes in which finding one would help: 60 bits are far too many.

## Pairing

Over TLS as above, before either side knows the other. HTTP/1.1, JSON. `D` is the main one (it dials), `L` the machine.

```
K       = HKDF-SHA256(ikm = the 12 characters, salt = "switchboard link v1", info = "pair", 32 bytes)
context = SHA256(length-prefixed: key_hash(D), key_hash(L), nonce)        lengths as 8 bytes, big-endian
proof_D = HMAC-SHA256(K, "main" || context)
proof_L = HMAC-SHA256(K, "machine" || context || L.name)
```

Each side uses its own key hash and the one it **saw in the TLS handshake**, never one from the JSON.

1. `D` connects once to see the key of `L`, and from then on accepts only that one.
2. `D -> POST /link/v1/pair {nonce, proof}`. `nonce` is 32 random bytes, base64url. Wrong proof: 403 `wrong_code` and one try
   less; the comparison takes constant time. No code open: 403 `not_open`, the same for expired and used up. Right: the code is
   used up, and the answer is 200 `{id, name, proof}`.
3. `D` checks `proof_L`. Wrong means someone sits in between: it stops and says so. It also stops when it already has a machine
   of that name.
4. `D -> POST /link/v1/pair/<id> {name, owner?, account}`, once and within 30 s. Who is asking is told only now, to a machine that
   has proved the code; whoever else answers at that address learns nobody's name or email. `L` refuses names that a person
   could misread (control characters, text that hides or reorders itself).
5. `L` shows who asks. Nothing happens until a person there allows it (5 minutes, then it is refused).
6. `D -> GET /link/v1/pair/<id>` answers after a change or 20 s: `{"state": "waiting" | "allowed" | "refused"}`, only to the key
   that asked. `L` stores `D` when allowed, `D` stores `L` when it hears so. `D` asking again after a lost answer still gets
   `allowed`, until `L` removes it.

If `D` ends for good between the yes and hearing of it, `L` shows a main one that is not connected; remove it there and start over.

A machine that is already controlled refuses to open a code until its main one was removed. Names must be free on the main one,
without regard to case.

## Afterwards

Requests and answers in JSON over the same kind of connection, one request per connection, errors as `{"error": <sentence>, "code": <ErrorCode>}` with
`"account": true` for login errors. A key that is not (or no longer) paired gets 403 `not_paired` for everything but pairing. Bodies up to 12 MB (attachments travel inline or as links, as given). Every session and
account id is one percent-encoded path segment. All of it acts as the machine's own person; the main one has already
checked who is asking. The header `switchboard-for` (percent-encoded) says who that was: an email, which becomes the owner of a
new session, or `program:<name>` for a machine client of the main one. The machine treats that one as its own program
`main/<name>`: it sees only the sessions it started, and is never mistaken for a program of the machine with the same name.

| Request | Answer |
|---|---|
| `GET /link/v1/hello` | `{protocol: 1, version, boot, name}` |
| `GET /link/v1/agents`, `/workspaces`, `/sessions` | `AgentInfo[]`, `WorkspaceInfo[]`, `DashboardSession[]` |
| `GET /link/v1/usage` | `{usage: UsageSnapshot, hint?}` |
| `POST /link/v1/start` | `StartInput` to `SessionView` |
| `POST /link/v1/sessions/<s>/send` | `{message, now?, attachments?}` to `SendResult` |
| `POST /link/v1/sessions/<s>/respond` | `{requestId, answer}` to `SessionView` |
| `POST /link/v1/sessions/<s>/stop`, `/refresh` | `{mode}` or `{}` to `SessionView` |
| `GET /link/v1/sessions/<s>/wait?cursor&max_wait_ms`, `/detail?since&limit` | `WaitResult`, `SessionDetail` |
| `POST /link/v1/refresh` | `RefreshReport` |
| `POST /link/v1/history` | `HistoryQuery` to `HistoryResult` |
| `POST /link/v1/agents/<a>/model` | `{model: string or null}` to `AgentInfo` |
| `GET /link/v1/accounts`, `/accounts/<id>`; `POST /accounts/<id>/login`, `/accounts/<id>/code` | as the `Accounts` trait |
| `GET /link/v1/events` | server-sent `session` events (`SessionChange`), ids `<boot>:<n>`; `Last-Event-ID` replays the last 500, else one `resync` event; one `removed` event, then the end, when the machine removes its main one; a comment every 15 s |
| `DELETE /link/v1/me` | the main one gives up this machine: the machine removes the pair on its side |

A machine only offers its own agents, never those of machines below it.

Removing works on either side while the other is away, and ends open requests and streams at once on the side that does it.
What the other side learns:

- The machine removed its main one: a connected main one is told by `removed`. One that was away finds nobody listening, or
  gets `not_paired` if the machine is listening for someone else by then.
- The main one removed the machine: it says so with `DELETE /link/v1/me`. **A machine that is away then is not told**, because it
  never dials. It goes on accepting that main one's key until someone removes it there as well.

The main one keeps the event stream open, dials again after 1 s growing to 60 s with some randomness, and treats 40 s of
silence as a drop. While a machine is away its agents and sessions stay listed with `unreachable: true` from what it last
said (kept in `<state_dir>/link/cache/<name>.json`, 0600), and calls to it fail with `unreachable` after one more attempt of at most 2 s. An answer may take 10 s; 30 s for what
an agent has to accept, 90 s with attachments. A key that no longer matches is reported as exactly that and never accepted.

## What a stranger costs

A machine listens only while it has a main one or a code is open, and then anyone on the network can connect. Before a key is
known, a connection gets 5 s for the handshake, 5 s for the headers, 4 KB of body, one request and 30 s in all. There are at most
64 such connections, 16 from one address (one /64 for IPv6); a new one pushes out the oldest, so that a crowd cannot keep the
main one out.

## What a machine can do to its main one

It runs agents, so what it says about its own sessions is believed. It counts for nothing else:

- Its agents, workspaces and accounts always carry its name, and ids with a `/` or invisible characters are dropped.
- An answer about a session is an answer about the session that was asked for, whatever name is in it.
- A plain session name belongs to this machine's own session first, then to the machine that used it first, for as long as it has
  that session. Anyone else with the same name is shown as `machine/name`. New sessions get a name no known machine uses.
- Answers are limited to 16 MB, events to 64 KB, lists to 200 agents and 5000 sessions; at most 20 notifications at once and
  then one every 10 s; history dated in the future counts as now; a login link must lead to Claude's own sign-in page.
