# Linking two switchboards

The **main** switchboard controls the other one, the **machine**. The main one dials; the machine listens and never dials.
Each side belongs to one person's account. Code: `crates/engine/src/link/`.

## Keys

Each engine makes one ECDSA P-256 key and a self-signed certificate the first time it needs one:
`<state_dir>/link/key.pem` (0600, in a 0700 directory) and `cert.pem`. A certificate's names and dates mean nothing; the
only identity is the **key hash**, SHA-256 of the certificate's SubjectPublicKeyInfo.

The connection is TLS 1.3 only, with both sides presenting their certificate. Verifiers always check the handshake
signature against the certificate shown. After pairing the main one accepts exactly the key hash it stored, during the
handshake. The machine accepts any certificate in the handshake, and then answers only the pairing requests to a key it
does not know.

Table `link_peers` in the database: `role` (`machine` or `upstream`), `name` (unique per role), `address`, `key_hash`,
`owner`, `account`, `added_at`. At most one `upstream`.

## Code

12 characters from the 32 of Crockford's base 32, 60 random bits, shown as `XXXX-XXXX-XXXX`. Reading ignores case, dashes
and spaces, and takes O as 0 and I or L as 1. Kept only in memory. One use, 10 minutes, gone after 5 wrong tries. Making a
new one ends the old one.

## Pairing

Over TLS as above, before either side knows the other. HTTP/1.1, JSON. `D` is the main one (it dials), `L` the machine.

```
K       = HKDF-SHA256(ikm = the 12 characters, salt = "switchboard link v1", info = "pair", 32 bytes)
context = SHA256(length-prefixed: key_hash(D), key_hash(L), D.name, D.owner or "", D.account, nonce)
proof_D = HMAC-SHA256(K, "main" || context)
proof_L = HMAC-SHA256(K, "machine" || context || L.name)
```

Each side uses its own key hash and the one it **saw in this TLS handshake**, never one from the JSON.

1. `D -> POST /link/v1/pair {name, owner?, account, nonce, proof}`. `nonce` is 32 random bytes, base64url. Wrong proof: 403
   `wrong_code` and one try less; the comparison takes constant time. No code open: 403 `not_open`, the same for expired and
   used up. Right: the code is used up, and the answer is 200 `{id, name, proof}`.
2. `D` checks `proof_L`. Wrong means someone sits in between: it stops and says so.
3. `L` shows who asks. Nothing happens until a person there allows it (5 minutes, then it is refused).
4. `D -> GET /link/v1/pair/<id>` answers after a change or 20 s: `{"state": "waiting" | "allowed" | "refused"}`, only to the key
   that asked. `L` stores `D` when allowed, `D` stores `L` when it hears so. `D` asking again after a lost answer still gets
   `allowed`.

A machine that is already controlled refuses to open a code until its main one was removed. Names must be free on the main one.

## Afterwards

Requests and answers in JSON over the same kind of connection, errors as `{"error": <sentence>, "code": <ErrorCode>}` with
`"account": true` for login errors. Bodies up to 12 MB (attachments travel inline or as links, as given). Every session and
account id is one percent-encoded path segment. All of it acts as the machine's own person; the main one has already
checked who is asking.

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
| `GET /link/v1/events` | server-sent `session` events (`SessionChange`), ids `<boot>:<n>`; `Last-Event-ID` replays the last 500, else one `resync` event; a comment every 15 s |
| `DELETE /link/v1/me` | the main one gives up this machine: the machine removes the pair on its side |

A machine only offers its own agents, never those of machines below it. Removing on either side works while the other is
away; the side that is left then sees its key refused and says so.

The main one keeps the event stream open, dials again after 1 s growing to 60 s with some randomness, and treats 40 s of
silence as a drop. While a machine is away its agents and sessions stay listed with `unreachable: true` from what it last
said (kept in `<state_dir>/link/cache/<name>.json`, 0600), and calls to it fail with `unreachable` at once or after 10 s. A key that no
longer matches is reported as exactly that and never accepted.
