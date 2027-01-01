//! Two people on the same computers, the front door, the walls between accounts, and attacks on pairing.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use serde_json::{Value, json};

use super::{Lab, Notes, basics, config, link, open_code, pair, pair_with, until, upstream, url};
use crate::lab::Account;

fn email(user: &str) -> String {
    format!("{user}@example.com")
}

/// An answer with the name asked for blanked, so two of them can be compared.
fn blank(answer: &str, name: &str) -> String {
    answer.replace(name, "§")
}

struct Person {
    main: Account,
    far: Account,
    secret: String,
    file: String,
    session: String,
}

pub async fn pairing(lab: Lab) -> Result<Notes> {
    let home = lab.machine("homeserver").await?;
    let station = lab.machine("workstation").await?;
    let prepare = async |user: &str, port: u16, listen: u16| -> Result<Person> {
        let main = lab.account(&home, user);
        let far = lab.account(&station, user);
        let owner = format!("owner = \"{}\"", email(user));
        main.configure(&config(port, &owner, &link("homeserver", listen)))
            .await?;
        far.configure(&config(port, &owner, &link("workstation", listen)))
            .await?;
        tokio::try_join!(main.start(), far.start())?;
        pair(&main, &far, &format!("workstation:{listen}")).await?;
        Ok(Person {
            main,
            far,
            secret: format!("secret-of-{user}"),
            file: format!("{user}-notes.txt"),
            session: String::new(),
        })
    };
    let (mut alex, mut sam) =
        tokio::try_join!(prepare("alex", 8787, 8788), prepare("sam", 8790, 8789))?;

    let mut clients = Vec::new();
    for (person, port) in [(&mut alex, 8787), (&mut sam, 8790)] {
        let mut mcp = person.main.mcp(&url(port), None).await?;
        let agents = mcp.call("agents", json!({})).await?;
        let mut ids: Vec<&str> = agents["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["id"].as_str())
            .collect();
        ids.sort_unstable();
        ensure!(
            ids == ["claude", "workstation/claude"],
            "{} sees {ids:?}",
            person.main.label
        );
        let data = base64::engine::general_purpose::STANDARD.encode(&person.secret);
        person.session = mcp
            .start(json!({
                "agent": "workstation/claude",
                "prompt": format!("reply {}", person.secret),
                "attachments": [{ "name": person.file, "data": data }],
            }))
            .await?;
        let done = mcp
            .wait_for(&person.session, "idle", Duration::from_secs(15))
            .await?;
        ensure!(
            done["reply"]
                .as_str()
                .is_some_and(|r| r.contains(&person.secret)),
            "reply: {done}"
        );
        clients.push(mcp);
    }

    let paths = alex
        .far
        .ok(&format!("find \"$HOME/ws\" -name '*{}'", alex.file))
        .await?;
    let path = paths
        .lines()
        .next()
        .context("alex's attachment is not on workstation")?;
    ensure!(
        sam.far.sh(&format!("cat '{path}'")).await?.code != 0,
        "sam read alex's attachment"
    );

    let other = &mut clients[1];
    let rows = other.rows().await?;
    ensure!(
        rows.len() == 1 && rows[0]["session"] == sam.session,
        "sam's sessions: {rows:?}"
    );
    if alex.session != sam.session {
        let calls = [
            ("wait", json!({ "seconds": 1 })),
            ("send", json!({ "message": "reply taken" })),
            ("stop", json!({ "mode": "close" })),
            ("history", json!({})),
        ];
        for (tool, args) in calls {
            let ask = |name: &str| {
                let mut args = args.clone();
                args["session"] = json!(name);
                args
            };
            let theirs = other.raw(tool, ask(&alex.session)).await?.to_string();
            let nobody = other.raw(tool, ask("no-such-session")).await?.to_string();
            ensure!(
                blank(&theirs, &alex.session) == blank(&nobody, "no-such-session"),
                "{tool} tells sam that alex's session exists: {theirs} / {nobody}"
            );
        }
    }
    for query in [&alex.secret, &alex.file] {
        let theirs = other
            .raw("history", json!({ "query": query }))
            .await?
            .to_string();
        let nothing = other
            .raw("history", json!({ "query": "zz-nothing-zz" }))
            .await?
            .to_string();
        ensure!(
            blank(&theirs, query) == blank(&nothing, "zz-nothing-zz"),
            "sam's history finds {query}: {theirs}"
        );
    }
    siblings(&lab, &alex, &sam).await?;
    Ok(vec![
        "both pairs at once; each sees only their own".into(),
        "a machine learns the names of its owner's others and whether they are online".into(),
    ])
}

/// alex adds a third machine: workstation hears of it, and sam's engine there does not.
async fn siblings(lab: &Lab, alex: &Person, sam: &Person) -> Result<()> {
    let studio = lab.on("studio", "alex").await?;
    let owner = format!("owner = \"{}\"", email("alex"));
    studio
        .configure(&config(8787, &owner, &link("studio", 8788)))
        .await?;
    studio.start().await?;
    pair(&alex.main, &studio, "studio:8788").await?;
    let learns = async |machine: &Account, expected: Value| {
        let what = format!("{} to learn {expected}", machine.label);
        until(&what, Duration::from_secs(20), async || {
            let others = &upstream(machine).await?["upstream"]["others"];
            ensure!(*others == expected, "it says {others}");
            Ok(Some(()))
        })
        .await
    };
    let online = |name: &str, online: bool| json!([{ "name": name, "online": online }]);
    learns(&alex.far, online("studio", true)).await?;
    learns(&studio, online("workstation", true)).await?;
    learns(&sam.far, json!([])).await?;
    studio.stop().await?;
    learns(&alex.far, online("studio", false)).await?;
    let out = alex.main.cli("machines remove studio").await?;
    ensure!(out.code == 0, "machines remove: {}", out.all());
    learns(&alex.far, json!([])).await
}

// ---- the front door

const DOOR: &str = "http://127.0.0.1:8787";

fn door_engine(user: &str) -> String {
    config(
        8787,
        &format!("owner = \"{}\"", email(user)),
        &format!(
            "[http]\nenabled = false\n\n[door]\nsocket = \"/run/switchboard/{user}/engine.sock\"\n\
             user = \"switchboard-door\"\n\n{}",
            link("homeserver", if user == "alex" { 8788 } else { 8789 })
        ),
    )
}

fn door_toml(login: &str, people: &[&str]) -> String {
    let people: String = people
        .iter()
        .map(|u| format!("\"{}\" = \"{u}\"\n", email(u)))
        .collect();
    format!(
        "listen = \"127.0.0.1:8787\"\npublic_url = \"{DOOR}\"\nstate_dir = \"/home/switchboard-door/state\"\n\n\
         [auth]\nlogin = \"{login}\"\nteam = \"example\"\naud = \"rig\"\n\n[people]\n{people}"
    )
}

/// The shipped program.
const SHIPPED: &str = "switchboard door serve --config /etc/switchboard/door.toml";
/// The same door with the signing keys from a file (`src/door.rs`), so a test can sign assertions.
const WITH_TEST_KEYS: &str =
    "sb-net door --config /etc/switchboard/door.toml --keys \"$HOME/keys.json\"";

const B64: &str = "b64() { basenc --base64url -w0 | tr -d =; }";

struct Door {
    account: Account,
}

impl Door {
    async fn write(&self, login: &str, people: &[&str]) -> Result<()> {
        self.account
            .write("/etc/switchboard/door.toml", &door_toml(login, people))
            .await
    }

    /// The key Access would sign with, published as `keys.json`, and one it never heard of.
    async fn keys(&self) -> Result<()> {
        self.account
            .ok(&format!(
                "{B64}; cd \"$HOME\" && for k in signing forger; do openssl genpkey -algorithm RSA \
                 -pkeyopt rsa_keygen_bits:2048 -out $k.pem 2>/dev/null; done && \
                 n=$(openssl rsa -in signing.pem -noout -modulus | cut -d= -f2 | basenc -d --base16 | b64) && \
                 printf '{{\"keys\":[{{\"kty\":\"RSA\",\"kid\":\"rig\",\"n\":\"%s\",\"e\":\"AQAB\"}}]}}' \"$n\" >keys.json"
            ))
            .await
            .map(drop)
    }

    /// What Access puts on the requests of a browser signed in as `user`.
    async fn assertion(&self, user: &str, key: &str) -> Result<String> {
        let claims = format!(
            "{{\"iss\":\"https://example.cloudflareaccess.com\",\"aud\":[\"rig\"],\"email\":\"{}\",\"iat\":%s,\"exp\":%s}}",
            email(user)
        );
        self.account
            .ok(&format!(
                "{B64}; cd \"$HOME\" && now=$(date +%s) && \
                 h=$(printf '{{\"alg\":\"RS256\",\"kid\":\"rig\"}}' | b64) && \
                 c=$(printf '{claims}' \"$now\" $((now + 600)) | b64) && \
                 printf '%s.%s.%s' $h $c \"$(printf '%s.%s' $h $c | openssl dgst -sha256 -sign {key}.pem | b64)\""
            ))
            .await
    }

    async fn start(&self, program: &str) -> Result<()> {
        self.account
            .ok(&format!(
                "cd \"$HOME\"; nohup {program} >>serve.log 2>&1 </dev/null & echo $! >\"$HOME/serve.pid\""
            ))
            .await?;
        until(
            "the door to answer 401",
            Duration::from_secs(10),
            async || {
                if !self.account.alive().await? {
                    bail!("the door exited:\n{}", self.account.log().await);
                }
                let out = self
                    .account
                    .sh(&format!(
                        "curl -s -o /dev/null -w '%{{http_code}}' -X POST {DOOR}/mcp"
                    ))
                    .await?;
                Ok((out.stdout == "401").then_some(()))
            },
        )
        .await
    }

    async fn sign_in(&self, client: &Account, user: &str, key: &str) -> Result<Value> {
        let assertion = self.assertion(user, key).await?;
        let answer = client
            .ok(&format!("sb-net probe oauth {DOOR} {assertion}"))
            .await?;
        Ok(serde_json::from_str(&answer)?)
    }
}

/// One tool call with curl, so headers can be anything and the stream can be watched.
fn curl_tool(token: &str, extra: &str, tool: &str, args: &Value) -> String {
    let body = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                       "params": { "name": tool, "arguments": args } });
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "curl", "version": "0" } } });
    format!(
        "H=(-H 'content-type: application/json' -H 'accept: application/json, text/event-stream' \
         -H 'authorization: Bearer {token}' {extra}); \
         sid=$(curl -s -D - -o /dev/null -m 10 \"${{H[@]}}\" -d '{init}' {DOOR}/mcp | tr -d '\\r' | \
         awk -F': ' 'tolower($1)==\"mcp-session-id\"{{print $2}}'); \
         [ -n \"$sid\" ] && H+=(-H \"mcp-session-id: $sid\"); \
         curl -s -o /dev/null -m 10 \"${{H[@]}}\" -d '{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}' {DOOR}/mcp; \
         curl -sN -m 30 -w '\\nHTTP %{{http_code}}' \"${{H[@]}}\" -d '{body}' {DOOR}/mcp"
    )
}

pub async fn door(lab: Lab) -> Result<Notes> {
    let machine = lab.machine("homeserver").await?;
    let alex = lab.account(&machine, "alex");
    let sam = lab.account(&machine, "sam");
    let door = Door {
        account: lab.account(&machine, "switchboard-door"),
    };
    for (account, user) in [(&alex, "alex"), (&sam, "sam")] {
        account.configure(&door_engine(user)).await?;
        account.start().await?;
    }

    door.keys().await?;
    door.write("dev", &["alex", "sam"]).await?;
    let dev = door
        .account
        .sh(&format!("cd \"$HOME\" && {SHIPPED}"))
        .await?;
    ensure!(
        dev.code != 0 && dev.all().contains("cloudflare-access"),
        "a door with dev login: exit {} {}",
        dev.code,
        dev.all()
    );
    door.write("cloudflare-access", &["alex", "sam"]).await?;
    door.start(SHIPPED).await?;
    door.account.stop().await?;
    door.start(WITH_TEST_KEYS).await?;

    let mine = door.sign_in(&alex, "alex", "signing").await?;
    let alex_token = mine["access_token"]
        .as_str()
        .with_context(|| format!("alex: {mine}"))?
        .to_owned();
    let mut client = alex.mcp(&url(8787), Some(&alex_token)).await?;
    let alex_session = client
        .start(json!({ "prompt": "reply alex-through-the-door" }))
        .await?;
    client
        .wait_for(&alex_session, "idle", Duration::from_secs(15))
        .await?;
    let held = |dashboard: Value| dashboard.to_string().contains("alex-through-the-door");
    ensure!(
        held(alex.control("/v1/dashboard").await?),
        "alex's session is not on alex's engine"
    );
    ensure!(
        !held(sam.control("/v1/dashboard").await?),
        "alex's session is on sam's engine"
    );

    let theirs = door.sign_in(&sam, "sam", "signing").await?;
    let sam_token = theirs["access_token"]
        .as_str()
        .with_context(|| format!("sam: {theirs}"))?
        .to_owned();
    let mut sams = sam.mcp(&url(8787), Some(&sam_token)).await?;
    ensure!(sams.rows().await?.is_empty(), "sam sees alex's sessions");
    let mut again = alex.mcp(&url(8787), Some(&alex_token)).await?;
    ensure!(
        again.rows().await?.len() == 1,
        "alex's token stopped working"
    );

    for forged in [
        format!("-H 'x-switchboard-email: {}'", email("alex")),
        format!("-H 'cf-access-authenticated-user-email: {}'", email("alex")),
    ] {
        let status = sam
            .ok(&format!(
                "curl -s -o /dev/null -w '%{{http_code}}' -X POST {forged} {DOOR}/mcp"
            ))
            .await?;
        ensure!(status == "401", "{forged} without a token got {status}");
    }
    let forged = format!("-H 'x-switchboard-email: {}'", email("alex"));
    let seen = sam
        .ok(&curl_tool(&sam_token, &forged, "sessions", &json!({})))
        .await?;
    ensure!(
        seen.contains("HTTP 200") && !seen.contains(&alex_session),
        "a forged header changed who sam is: {seen}"
    );

    let unlisted = door.sign_in(&sam, "mallory", "signing").await?;
    ensure!(
        unlisted["access_token"].is_null(),
        "someone not listed got a token"
    );
    ensure!(
        !unlisted.to_string().contains(&email("alex")),
        "the refusal names who exists: {unlisted}"
    );
    let forged_assertion = door.sign_in(&sam, "alex", "forger").await?;
    ensure!(
        forged_assertion["access_token"].is_null(),
        "an assertion signed by another key signed in: {forged_assertion}"
    );

    let mut sams = sam.mcp(&url(8787), Some(&sam_token)).await?;
    let slow = sams.start(json!({ "prompt": "slow 60000" })).await?;
    let script = curl_tool(
        &sam_token,
        "",
        "wait",
        &json!({ "session": slow, "seconds": 20 }),
    );
    let waiting = sam.sh(&script);
    let removed = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        door.write("cloudflare-access", &["alex"]).await?;
        // Before the signal: the stream can be cut before `docker exec` has returned.
        let at = Instant::now();
        door.account
            .ok("kill -HUP \"$(cat \"$HOME/serve.pid\")\"")
            .await?;
        Ok::<_, anyhow::Error>(at)
    };
    let (stream, at) = tokio::join!(
        async { waiting.await.map(|o| (o, Instant::now())) },
        removed
    );
    let ((stream, ended), at) = (stream?, at?);
    // Still open when sam was removed, and cut rather than answered.
    ensure!(
        ended > at && !stream.stdout.contains("\"result\""),
        "sam's stream was not open at the removal: {}",
        stream.stdout
    );
    ensure!(
        ended.saturating_duration_since(at) < Duration::from_secs(5),
        "removal left sam's stream open: {}",
        stream.stdout
    );
    let status = async |token: &str| -> Result<String> {
        sam.ok(&format!(
            "curl -s -o /dev/null -w '%{{http_code}}' -X POST -H 'authorization: Bearer {token}' {DOOR}/mcp"
        ))
        .await
    };
    ensure!(
        status(&sam_token).await? == "401",
        "sam's token outlived the removal"
    );
    ensure!(
        status(&alex_token).await? != "401",
        "removing sam ended alex's token"
    );

    alex.stop().await?;
    let down = alex
        .ok(&curl_tool(&alex_token, "", "sessions", &json!({})))
        .await?;
    ensure!(
        down.contains("HTTP 503") && down.contains("\"jsonrpc\""),
        "an engine that is not running: {down}"
    );
    Ok(vec![
        "sign-in lands each in their own engine; forged, unlisted and removed are refused".into(),
    ])
}

// ---- the walls

pub async fn walls(lab: Lab) -> Result<Notes> {
    let machine = lab.machine("homeserver").await?;
    let alex = lab.account(&machine, "alex");
    let sam = lab.account(&machine, "sam");
    let door = lab.account(&machine, "switchboard-door");
    let root = machine.account("root");
    for (account, user) in [(&alex, "alex"), (&sam, "sam")] {
        account.configure(&door_engine(user)).await?;
        account.start().await?;
    }
    // Opening the home shows that the engine's own permissions hold, not only the system's default.
    alex.ok("chmod 755 \"$HOME\"").await?;
    open_code(&alex).await?;

    for path in [
        "state/switchboard.db",
        "state/link/key.pem",
        "state/control.sock",
    ] {
        alex.ok(&format!("test -e \"$HOME/{path}\""))
            .await
            .with_context(|| format!("alex has no {path}"))?;
    }
    alex.ok("test -S /run/switchboard/alex/engine.sock")
        .await
        .context("alex has no socket for the door")?;
    let attempts = [
        "ls /home/alex/state",
        "cat /home/alex/state/switchboard.db",
        "cat /home/alex/state/link/key.pem",
        "curl -sf -m 3 --unix-socket /home/alex/state/control.sock http://x/v1/status",
        "rm -f /run/switchboard/alex/engine.sock && ! test -e /run/switchboard/alex/engine.sock",
        "cat /proc/$(cat /home/alex/serve.pid)/environ",
    ];
    for attempt in attempts {
        // The owner can, so a failure for sam is about the account and not about a wrong path.
        if !attempt.starts_with("rm ") {
            alex.ok(attempt)
                .await
                .context("alex cannot do what sam must not")?;
        }
        let out = sam.sh(attempt).await?;
        ensure!(out.code != 0, "sam could: {attempt}");
    }
    let knock = format!(
        "curl -s -o /dev/null -w '%{{http_code}}' -m 5 --unix-socket /run/switchboard/alex/engine.sock \
         -H 'x-switchboard-email: {}' -H 'content-type: application/json' \
         -H 'accept: application/json, text/event-stream' http://x/mcp -d '{{\"jsonrpc\":\"2.0\",\"id\":1,\
         \"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{{}},\
         \"clientInfo\":{{\"name\":\"curl\",\"version\":\"0\"}}}}}}'",
        email("alex")
    );
    let welcome = door.sh(&knock).await?;
    ensure!(
        welcome.stdout == "200",
        "the door's account was not let in: {}",
        welcome.stdout
    );
    for other in [&sam, &root] {
        let out = other.sh(&knock).await?;
        ensure!(
            !out.stdout.starts_with('2'),
            "{} got {} from alex's engine socket",
            other.label,
            out.stdout
        );
    }
    let ports = root
        .ok("awk -v u=\"$(id -u alex)\" '$4==\"0A\" && $8==u {split($2,a,\":\"); print strtonum(\"0x\" a[2])}' /proc/net/tcp /proc/net/tcp6")
        .await?;
    ensure!(
        ports.split_whitespace().all(|p| p == "8788"),
        "alex's engine listens on TCP ports sam can reach: {ports}"
    );
    Ok(vec![
        "sam reads nothing of alex's; only alex and the door reach alex's engine".into(),
    ])
}

// ---- attacks on pairing

const IMPOSTOR: &str = r#"#!/bin/bash
read -r request
echo "$request" >>"$HOME/asked.log"
while read -r line && [ "$line" != $'\r' ]; do :; done
case "$request" in
  "POST /link/v1/pair "*) body='{"id":"x","name":"workstation","proof":"PROOF"}' ;;
  "POST /link/v1/pair/"*) body='{"state":"waiting"}' ;;
  "GET /link/v1/pair/"*) body='{"state":"allowed"}' ;;
  *) exit 0 ;;
esac
printf 'HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: %s\r\nconnection: close\r\n\r\n%s' "${#body}" "$body"
sleep 0.3
"#;

async fn add(main: &Account, address: &str, code: &str) -> Result<bool> {
    let out = main
        .feed(
            &format!("timeout 8 switchboard add {address}"),
            &format!("{code}\n"),
        )
        .await?;
    // Still waiting after that means the code was taken and someone is being asked.
    Ok(out.code == 0 || out.code == 124)
}

async fn machines(main: &Account) -> Result<Value> {
    let out = main.cli("machines --json").await?;
    serde_json::from_str(&out.stdout)
        .with_context(|| format!("`machines --json` exited {}: {}", out.code, out.all()))
}

fn wrong(code: &str) -> String {
    let last = if code.ends_with('7') { '8' } else { '7' };
    format!("{}{last}", &code[..code.len() - 1])
}

pub async fn attack(lab: Lab) -> Result<Notes> {
    let main = lab.on("homeserver", "alex").await?;
    let far = lab.on("workstation", "alex").await?;
    let intruder = lab.on("intruder", "alex").await?;
    main.configure(&config(8787, "", &link("homeserver", 8788)))
        .await?;
    far.configure(&config(8787, "", &link("workstation", 8788)))
        .await?;
    tokio::try_join!(main.start(), far.start())?;

    let code = open_code(&far).await?;
    basics::relay(&intruder, 8788, "workstation:8788").await?;
    ensure!(
        !add(&main, "intruder:8788", &code).await?,
        "pairing went through a relay"
    );
    intruder
        .ok("grep -q 'accepting connection' \"$HOME/relay.log\"")
        .await
        .context("the relay was never used, so this proved nothing")?;
    ensure!(
        machines(&main).await? == json!([]),
        "a relay became a machine"
    );
    let asked = upstream(&far).await?;
    ensure!(
        asked.get("request").is_none_or(Value::is_null),
        "the relay reached the person to ask: {asked}"
    );

    // The other way round: the person typed an intruder's address. It knows no code, says yes to
    // everything and calls itself allowed, so only the main one's check of its proof is in the way.
    basics::certificate(&intruder, "impostor").await?;
    intruder
        .write(
            "$HOME/impostor.sh",
            &IMPOSTOR.replace("PROOF", &"A".repeat(43)),
        )
        .await?;
    intruder
        .ok("chmod +x \"$HOME/impostor.sh\" && nohup socat -d -d OPENSSL-LISTEN:8789,reuseaddr,fork,cert=\"$HOME/impostor.crt\",key=\"$HOME/impostor.key\",verify=0 \
             EXEC:\"$HOME/impostor.sh\" >\"$HOME/impostor.log\" 2>&1 </dev/null &")
        .await?;
    until(
        "the impostor to listen",
        Duration::from_secs(5),
        async || {
            Ok((intruder
                .sh("grep -q listening \"$HOME/impostor.log\"")
                .await?
                .code
                == 0)
                .then_some(()))
        },
    )
    .await?;
    let code = open_code(&far).await?;
    ensure!(
        !add(&main, "intruder:8789", &code).await?,
        "a machine that does not know the code was added"
    );
    intruder
        .ok("grep -q 'POST /link/v1/pair ' \"$HOME/asked.log\"")
        .await
        .context("the impostor was never asked, so this proved nothing")?;
    ensure!(
        machines(&main).await? == json!([]),
        "an impostor became a machine"
    );

    // Someone who knows no code and speaks the protocol by hand: the machine's own check has to stop it,
    // since there is no honest main one here to notice.
    open_code(&far).await?;
    basics::certificate(&intruder, "guesser").await?;
    let zeros = "A".repeat(43);
    let answer = intruder
        .ok(&format!(
            "curl -sk -m 5 -w '\\n%{{http_code}}' --cert \"$HOME/guesser.crt\" --key \"$HOME/guesser.key\" \
             -H 'content-type: application/json' https://workstation:8788/link/v1/pair \
             -d '{{\"name\":\"homeserver\",\"account\":\"alex\",\"nonce\":\"{zeros}\",\"proof\":\"{zeros}\"}}'"
        ))
        .await?;
    ensure!(
        answer.ends_with("403") && answer.contains("wrong_code"),
        "a made-up proof got {answer}"
    );

    let code = open_code(&far).await?;
    ensure!(
        !add(&main, "workstation:8788", &wrong(&code)).await?,
        "a wrong code was taken"
    );
    let asked = upstream(&far).await?;
    ensure!(
        asked.get("request").is_none_or(Value::is_null),
        "a wrong code reached the person to ask: {asked}"
    );
    // A stranger guessing fast is slowed, and does not use up the code for the one who has it.
    // The main one has not tried for 10 s by then, so its turn is not the stranger's to take.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let flood = intruder
        .ok(&format!(
            "for i in $(seq 100); do curl -sk -m 5 -o /dev/null -w '%{{http_code}}\\n' \
             --cert \"$HOME/guesser.crt\" --key \"$HOME/guesser.key\" -H 'content-type: application/json' \
             https://workstation:8788/link/v1/pair \
             -d '{{\"name\":\"homeserver\",\"account\":\"alex\",\"nonce\":\"{zeros}\",\"proof\":\"{zeros}\"}}'; done; true"
        ))
        .await?;
    let tried = flood.lines().filter(|l| *l == "403").count();
    let slowed = flood.lines().filter(|l| *l == "429").count();
    ensure!(
        (10..=60).contains(&tried) && tried + slowed == 100,
        "of 100 guesses {tried} were looked at and {slowed} slowed down"
    );
    pair_with(&main, &far, "workstation:8788", &code)
        .await
        .context("after many wrong tries from a stranger the right code did not pair")?;

    basics::certificate(&intruder, "stranger").await?;
    for request in [
        "https://workstation:8788/link/v1/hello",
        "https://workstation:8788/link/v1/sessions",
        "-X DELETE https://workstation:8788/link/v1/me",
    ] {
        let out = intruder
            .sh(&format!(
                "curl -sk -m 5 -o /dev/null -w '%{{http_code}}' --cert \"$HOME/stranger.crt\" \
                 --key \"$HOME/stranger.key\" {request}"
            ))
            .await?;
        ensure!(
            !out.stdout.starts_with('2'),
            "a stranger got {} for {request}",
            out.stdout
        );
        let bare = intruder
            .sh(&format!(
                "curl -sk -m 5 -o /dev/null -w '%{{http_code}}' {request}"
            ))
            .await?;
        ensure!(
            !bare.stdout.starts_with('2'),
            "no certificate got {} for {request}",
            bare.stdout
        );
    }
    until(
        "the pair to still work",
        Duration::from_secs(10),
        async || Ok((machines(&main).await?[0]["reachable"] == true).then_some(())),
    )
    .await?;
    Ok(vec![
        "relay, wrong codes and a stranger are all refused".into(),
    ])
}
