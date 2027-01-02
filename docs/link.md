# Linking two switchboards

The **main** switchboard controls the other one, the **machine**. The main one dials; the machine listens and never dials.
A machine may be a main one itself, to any depth: each link is the same, and a switchboard offers the one above it everything it
can use itself. Each side belongs to one person's account. Code: `crates/engine/src/link/`.

## Keys

Each engine makes one ECDSA P-256 key the first time it needs one: `<state_dir>/link/key.pem` (0600, in a 0700 directory).
It is refused when another account could have read it, when it is empty or damaged, and when it is gone although this switchboard
is paired: a new one made in silence would look to the other side like a stranger. Then only the link stands still, `control` and
`status` say why and what to do, and it goes on by itself once the file is right. It is replaced by a new one when a main switchboard is removed, unless
there are machines below, which know this one by its key; then it is replaced when the last of them is removed and no pairing is open. The self-signed certificate is made from it at every start and not
stored. A certificate's names and dates mean nothing; the only identity is the **key hash**, SHA-256 of the certificate's
SubjectPublicKeyInfo, read by the same parser that checks the handshake signature, so that both always mean the same key.

The connection is TLS 1.3 only, with both sides presenting their certificate. Verifiers always check the handshake
signature against the certificate shown. Sessions are never resumed and there is no early data: both would skip the
certificates. After pairing the main one accepts exactly the key hash it stored, during the
handshake. The machine accepts any certificate in the handshake, and then answers only the pairing requests to a key it
does not know.

Table `link_peers` in the database: `role` (`machine` or `upstream`), `name` (unique per role), `address`, `key_hash`,
`owner`, `account`, `added_at`, `confirmed` (the other side has been heard from since the yes). At most one `upstream`. Table
`link_port`: the port this machine took when none is configured. Table `link_above`: the key hashes of those further up that this
machine's person has already seen or been told about.

## Address and port

What `control open` shows is looked up when the code is made and is never made up. `address` under `[link]` comes alone when it is set.
Otherwise: the `.local` name, on a Mac the one Bonjour uses (`LocalHostName`), elsewhere the host name, and only when a multicast DNS
question for it is answered with an address of this computer; then the address of the interface that leads out. With neither
there is no code, and a sentence saying so.

Without `listen` the port is 8788, or the first free one of the 20 after it, or any free one: a second person on the same
computer gets their own. It is kept in the database, and does not change while someone controls this machine, because the main one
knows it. If it is taken then, `control` and `status` say so. A `listen` in the config is used exactly as it is. The
port is shown when it is not 8788.

What is typed is read generously: `https://name`, `name/`, `alex@name` and `[fe80::1%en0]:8788` all work.

A Mac that may not use the local network gets "No route to host" for addresses on it, and no address for `.local` names. For those
the error adds where to allow it: System Settings, Privacy & Security, Local Network.

## Code

12 characters from the 32 of Crockford's base 32, 60 random bits, shown as `XXXX-XXXX-XXXX`. Reading ignores case, dashes
and spaces, and takes O as 0 and I or L as 1. Kept only in memory. One use, 10 minutes. Making a new one ends the old one and
refuses whoever was still waiting on it. Someone in the middle who gets the main one's proof can try codes against it offline,
but has only the 10 minutes in which finding one would help: 60 bits are far too many.

A stranger on the network can try codes, too, and should neither get far nor use up the code for the right one. So a machine
looks at 30 tries at once and then at 30 a minute, malformed ones included; what comes faster is told 429 `slow_down` and does
not count. An address that has not tried for 10 s always gets its turn, so a flood from other addresses does not hold up the
right code. After 1000 wrong tries the code ends. What a stranger can still do is keep two switchboards from pairing, never get
in: with a flood from the main one's own address (behind the same router, say) for as long as it lasts, or with a dozen
addresses, easy to have with IPv6, by using up the 1000 tries.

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
2. `D -> POST /link/v1/pair {nonce, proof}`. `nonce` is 32 random bytes, base64url. Wrong proof: 403 `wrong_code`,
   and it counts as a try; the comparison takes constant time. No code open: 403 `not_open`, the same for expired and used up. Right: the code is
   held for this key for 30 s, `not_open` for every other, and the answer is 200 `{id, name, proof}`. The same key may prove it again when the
   answer was lost.
3. `D` checks `proof_L`. Wrong means someone sits in between: it stops and says so. It also stops when it already has a machine
   of that name, and gives the code back with `DELETE /link/v1/pair/<id>`, so that the same code still works after the person has
   decided (see "Adding again"). Until this proof, whoever answers could be anyone, so nothing they write is shown to the person.
4. `D -> POST /link/v1/pair/<id> {name, owner?, account, above, partial}`, within 30 s. This uses up the code. Saying exactly the same again
   changes nothing, so a lost answer does no harm; saying anything else is refused. `above` is who controls `D`, nearest
   first, as for `POST above` below. Who is asking is told only now, to a machine that
   has proved the code; whoever else answers at that address learns nobody's name or email. `L` refuses names that a person
   could misread (control characters, text that hides or reorders itself).
5. `L` shows who asks, and who is above them (and that there may be more, with `partial`), and says that they control this machine with it. `D` can leave out or invent
   who is above it; `L` only believes that the one asking proved the code. Nothing happens until a person there allows it. `L` refuses after 5 minutes. `D` does not rely on that: it gives up
   after 10 minutes, whatever `L` says, and a yes after that adds nothing.
6. `D -> GET /link/v1/pair/<id>` answers after a change or 20 s: `{"state": "waiting" | "allowed" | "refused"}`, only to the key
   that asked. `L` stores `D` when allowed, `D` stores `L` when it hears so. `D` asking again after a lost answer still gets
   `allowed`, until `L` removes it.

## Cut short

- **The connection is lost** while `D` waits for the yes: it asks again until its 10 minutes are over, and says meanwhile why it
  hears nothing. Nobody has to start over.
- **`L` restarts before the yes:** requests are only in memory, so it forgot this one. It tells `D` so, which stops and names the command for
  a new code.
- **`D` restarts before it heard the yes:** it knows nothing of `L`. `L` may have a yes that nobody took up. So `L` counts a yes
  as `confirmed` only when `D` makes its first ordinary call, which it does at once. Without one in 10 minutes, restarts included,
  `L` removes `D` as if its person had. Until then `control` says that it has not connected, and a new code can be opened at
  once, which undoes the yes too.
- **`D` heard the yes and then `L` cannot be reached:** `D` keeps it and dials on, shown as not answering. If `L` says at the
  first contact that it does not know `D`, `D` forgets it.

So each side ends up paired or clean, and trying again always works. An unconfirmed yes gives nothing more than a confirmed one:
the key is the one that proved the code.

## Adding again

`add` needs no code for a machine `D` already knows. It connects to the address, reads the key in the handshake, and if that is the pinned key
of one of its machines and the machine still accepts `D` (`hello`), only the address is changed. The TLS handshake proves that whoever answers
has that key; an address is never taken from anything less. Any other key needs a code.

A machine that was set up again has a new key and the old name. `D` sees that before the code is used up. When the old one answers,
the new one needs another name. When it does not, `D` offers to replace it (`switchboard add <address> --replace`; the Mac app and the web page ask the same, with No as the default). The old one is
removed only after the yes, in the same transaction that stores the new one, and only if it is still away then.

No loops: `L` refuses, with a sentence saying why, if its own key is among `above` or is `D`'s. `D` refuses to dial a machine
whose key is its own or is among those above it.

A machine that is already controlled refuses to open a code until its main one was removed (`switchboard control leave`). Names must be free on the main one,
without regard to case.

## Afterwards

Requests and answers in JSON over the same kind of connection, one request per connection, errors as `{"error": <sentence>, "code": <ErrorCode>}` with
`"account": true` for login errors. A key that is not (or no longer) paired gets 403 `not_paired` for everything but pairing. Bodies up to 12 MB (attachments travel inline or as links, as given). The lists the main one
reads again and again (agents, workspaces, sessions, usage, accounts, machines) carry an `ETag`, a hash of the answer. With the same
one in `If-None-Match` the answer is an empty 304. The hash covers the whole answer, with everything below in it, so a
change at any depth changes it. The main one forgets its tags with each new connection. Every session and
account id is one percent-encoded path segment. All of it acts as the machine's own person; the main one has already
checked who is asking. The header `switchboard-for` (percent-encoded) says who that was: an email, which becomes the owner of a
new session, or `program:<name>` for a machine client of the main one. The machine treats that one as its own program
`main/<name>`: it sees only the sessions it started, and is never mistaken for a program of the machine with the same name.
Passed on further it is `main/main/<name>`, one `main/` per link.

The header `switchboard-within: <ms>` on every request says how long the sender will still wait. A machine that passes a
request on waits at most 100 ms less than that, or its own limit if shorter, and with under 50 ms left it does not pass it on
(`unreachable`). It does not start a change for a sender whose time is already up.

| Request | Answer |
|---|---|
| `GET /link/v1/hello` | `{protocol: 1, version, boot, name}` |
| `GET /link/v1/agents`, `/workspaces`, `/sessions` | `AgentInfo[]`, `WorkspaceInfo[]`, `DashboardSession[]` |
| `GET /link/v1/usage` | `{usage: UsageSnapshot, hint?, below: [{machine, hint}]}` |
| `GET /link/v1/machines` | `[{machine, reachable, reason?, version?, agents}]`, every machine below, flat, `machine` a path; no addresses |
| `POST /link/v1/start` | `StartInput` to `SessionView` |
| `POST /link/v1/sessions/<s>/send` | `{message, now?, attachments?}` to `SendResult` |
| `POST /link/v1/sessions/<s>/respond` | `{requestId, answer}` to `SessionView` |
| `POST /link/v1/sessions/<s>/stop`, `/refresh` | `{mode}` or `{}` to `SessionView` |
| `GET /link/v1/sessions/<s>/wait?cursor&max_wait_ms`, `/detail?since&limit` | `WaitResult`, `SessionDetail` |
| `POST /link/v1/refresh` | `RefreshReport` |
| `POST /link/v1/history` | `HistoryQuery` to `HistoryResult` |
| `POST /link/v1/agents/<a>/model` | `{model: string or null}` to `AgentInfo` |
| `GET /link/v1/accounts`, `/accounts/<id>`; `POST /accounts/<id>/login`, `/accounts/<id>/code` | as the `Accounts` trait |
| `GET /link/v1/events` | server-sent `session` events (`SessionChange`), ids `<boot>:<n>`; without `Last-Event-ID` first one `start` event, whose id is where the stream is now; `Last-Event-ID` replays the last 500, else one `resync` event, after a restart of the machine followed by what it kept since; `changed` when what it offers changed shape (not replayed), for the main one to read the lists again; one `removed` event, then the end, when the machine removes its main one; a comment every 15 s |
| `POST /link/v1/above` | `{others: [{name, online}], above: [{name, owner?, account, key_hash}], partial}` to `{}`; sent after connecting and after every change |
| `DELETE /link/v1/me` | the main one gives up this machine: the machine removes the pair on its side |

## Any depth

**Paths.** Over a link a switchboard names its own agents, workspaces, accounts and sessions as it does itself, and what is
further down by its full path, `workstation/studio/claude`; the one receiving puts the machine's name in front. A path is one or
more ids joined by `/`, each checked like a single id and none `.` or `..`, at most 1024 bytes including what was put in front.
Routing takes off the first part. In a URL a path is still one percent-encoded segment. A plain session name is only ever for
one's own sessions and those of a machine directly below: from deeper, a session is always shown by its path, and a plain name
said over a link means a session of that machine itself. So a name leads back to the session it was shown for.

**Programs.** A machine in the middle hands a program's calls on with one more `main/`. The top one's list of what the program
may use names agents and workspaces by their full path.

**Errors** from further down keep their code. The body's `machine` says which machine the sentence begins with, relative to the
sender (`""` is the sender), and each switchboard on the way up puts the name it knows it by there.

**Nothing runs twice.** A request that may have gone out is never sent again by any switchboard. If its answer is lost, the
error says which machine did not answer and that what was asked for may still happen there.

**A broken link** leaves what is beyond it listed as unreachable, with the reason naming the link. Changes, and what needs a
person, that happened beyond it arrive once when it is back. What waits to be told is held in memory: when a switchboard on
the way restarts while the one above it is away, the sessions are still shown as they are, but that notice is gone. A switchboard that is no longer controlled by the one above it
(`not_paired`, or another key) takes everything beyond that link out of what it offers, so the top forgets it; it stays in that
switchboard's own list until its person removes it.

**Who is above.** `above` is the sender first, then those over it, nearest first; `partial` says that a link higher up is down,
so there may be more. The machine takes a list only if its first entry is the key of the connection, holds names that could be a
switchboard's, and has at most 512 entries (512 KB). It keeps it in memory, for the connection it came on, and shows it to its
own person (names, owners and accounts, never keys) only while it is complete. Someone above who was not there before is told
to that person as a notification (`link`), at most 8 at once and then one in 60 s.

**Rings.** Two pairings at the same moment could close one. A switchboard whose own key is in the list above it offers nothing to
the one controlling it and does nothing it asks (reading gives empty lists, everything else `unreachable`), and does not use a
machine whose key is above it. Both show why. Only links that are up count, and the list is cut at its first repeat, so no
request and no list goes round. It recovers by itself when someone removes one of the links.

**Limits** are per link and count everything beyond it: the list limits below hold for the whole branch, with a machine's own
entries first, and at most 200 machines below.

Removing works on either side while the other is away, and ends open requests and streams at once on the side that does it.
What the other side learns:

- The machine removed its main one: a connected main one is told by `removed`. One that was away finds nobody listening. If the
  machine is listening for someone else by then, it finds another key, or gets `not_paired` when the machine kept its key.
- The main one removed the machine: it says so with `DELETE /link/v1/me`. **A machine that is away then is not told**, because it
  never dials. It goes on accepting that main one's key until someone removes it there as well.

**Removing a main one ends its access; it does not undo what it did with it.** It could run agents, and so any command, as the
machine's account. It can have copied `key.pem` and other keys, changed the database, or left something running, such as another way
in. The machine makes a new link key, so that a copy of the old one is worth nothing. With machines below it cannot, as they know
it by the old one: the copy opens them until they are all removed and added again, which makes a new key. Nothing here can find
the rest. Who removes a main one they
no longer trust should look through that account, or set it up anew.

The main one keeps the event stream open, dials again after 1 s growing to 60 s with some randomness, and treats 40 s of
silence as a drop. While a machine is away its agents and sessions stay listed with `unreachable: true` from what it last
said (kept in `<state_dir>/link/cache/<name>.json`, 0600), and calls to it fail with `unreachable` after one more attempt of at most 2 s. An answer may take 10 s; 30 s for what
an agent has to accept, 90 s with attachments. A key that no longer matches is reported as exactly that and never accepted.

A call that fails does not end the event stream; the next one that fails does.

## What a stranger costs

A machine listens only while it has a main one or a code is open, and then anyone on the network can connect. Before a key is
known, a connection gets 5 s for the handshake, 5 s for the headers, 4 KB of body, one request and 30 s in all. There are at most
64 such connections, 16 from one address; a new one pushes out the oldest. A /64 counts as one address, except on the machine's own IPv6
networks, where every device has one of its own.

The main one is a stranger too until its handshake is done, so the address it last came from has 64 places of its own that no other
address can take, however fast it connects. Two cases are left. Someone who shares that address (behind the same router, or on
the main one's computer) competes for those places. And a main one with a new address is one of the crowd until it gets through once.

## What a machine can do to its main one

It runs agents, so what it says about its own sessions and about what is below it is believed, but it cannot speak for anyone else:

- Its agents, workspaces, accounts and the machines it says are below it always carry its name. Ids that are not a path of
  clean parts, or too long, are dropped.
- An answer about a session is an answer about the session that was asked for, whatever name or agent is in it.
- A program of the main one sees a session of a machine only when it may use that very agent and that very workspace of that machine. The
  machine's word that a session belongs to such a program counts only then. This holds for lists, history, changes and everything done
  with a session. A past session that comes without its workspace is not shown to programs.
- A plain session name belongs to this machine's own session first, live or archived, then to the machine that used it first, for as
  long as it has that session. Anyone else with the same name is shown as `machine/name`. New sessions get a name no known machine uses.
- Answers are limited to 16 MB and 500,000 values, those with agents to 4 MB, with workspaces or accounts to 1 MB, events to 64 KB;
  lists to 200 agents, 200 workspaces, 20 accounts and 5000 sessions, read one entry at a time.
- Events are taken 1000 at once and then 200 a second; the rest waits in the connection. Of what only says where a session is
  now, the latest of each session is passed on, for 100 sessions a second at most. What needs a person is passed on at once,
  20 times and then once every 10 s; beyond that it counts as a plain change, without a notification.
- History dated in the future counts as now.
- A login link must be exactly one of the two pages where Claude Code signs in, with Claude Code's own client id.
- What it gives as the reason for not working is shown on one line and in quotes.

All of this holds for what comes from further down: a machine in the middle can read and change what passes through it and
speak for the machines beyond it, and no more than that.

What it can do is lie about itself and what is below it: show sessions that do not exist, or put text meant to mislead into a title or an answer.

## What this does not protect from

An agent runs as the same account as the switchboard, on either computer, so nothing here protects from one that turns hostile.
It can read `key.pem` and be this switchboard elsewhere. It can also use the control socket like the person can: open a code, and allow
whoever asks.
