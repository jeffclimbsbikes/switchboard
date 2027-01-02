//! Pairing over real sockets, as it should go and as someone in between, or without the code, would like it to.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::support::*;
use crate::api::ErrorCode;
use crate::link::client::{Call, CallError, Trouble};
use crate::link::keys::{Identity, KeyHash};
use crate::link::pair::{Code, Transcript, encode, random};
use crate::link::tls::{self, Expect};
use crate::link::wire::{NOT_OPEN, PairAnswer, PairProof, PairState, WRONG_CODE, Who};
use crate::link::{Added, Links};

fn proof(code: &str, main: KeyHash, machine: KeyHash) -> PairProof {
    let transcript = Transcript {
        main,
        machine,
        nonce: random().unwrap(),
    };
    PairProof {
        nonce: encode(&transcript.nonce),
        proof: encode(&transcript.main_proof(&Code::parse(code).unwrap())),
    }
}

fn code_of<T: std::fmt::Debug>(result: Result<T, CallError>) -> String {
    match result.unwrap_err() {
        CallError::Refused { code, .. } => code,
        CallError::Trouble(Trouble::NotPaired) => "not_paired".into(),
        other => panic!("{other:?}"),
    }
}

async fn wrong(node: &Node, address: SocketAddr, code: &str) -> crate::api::Error {
    node.linked
        .add(typed(&address.to_string(), code))
        .await
        .unwrap_err()
}

#[tokio::test]
async fn a_right_code_and_a_yes_connect_both() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    assert_eq!(mini.linked.upstream(), Default::default());
    let (address, code) = mini.invite().await;
    let shown = mini.linked.upstream().invitation.unwrap();
    assert_eq!(shown.code, code);

    let id = waiting(
        main.linked
            .add(typed(&address.to_string(), &code.to_lowercase()))
            .await
            .unwrap(),
    );
    let state = mini.linked.upstream();
    assert!(state.invitation.is_none(), "one use");
    let request = state.request.unwrap();
    assert_eq!(request.name, "home");
    assert_eq!(request.owner.as_deref(), Some("alex@example.com"));
    assert_eq!(
        (request.account.as_str(), request.from.as_str()),
        ("alex", "127.0.0.1")
    );
    assert!(main.linked.machines().is_empty(), "nothing before the yes");
    assert_eq!(waiting(main.linked.added(&id).await.unwrap()), id);

    let (added, answered) = tokio::join!(
        main.linked.added(&id),
        mini.linked.answer(&request.id, true)
    );
    assert_eq!(answered.unwrap().upstream.unwrap().name, "home");
    let added = match added.unwrap() {
        Added::WaitingForApproval { .. } => main.linked.added(&id).await.unwrap(),
        done => done,
    };
    let Added::Connected { machine, .. } = added else {
        panic!("{added:?}");
    };
    assert_eq!(machine.name, "mini");
    assert!(machine.reachable, "{:?}", machine.reason);
    assert_eq!(machine.agents, ["mini/claude"]);
    assert_eq!(machine.version.as_deref(), Some(crate::VERSION));
    eventually("the machine sees it", || {
        mini.linked.upstream().upstream.unwrap().connected
    })
    .await;
}

#[tokio::test]
async fn wrong_codes_do_not_end_the_right_one() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let mut slowed = false;
    for _ in 0..60 {
        let error = wrong(&main, address, "0000-0000-0000").await;
        if error.code == ErrorCode::Busy {
            assert!(error.message.contains("still good"), "{error}");
            slowed = true;
            break;
        }
        assert_eq!(error.code, ErrorCode::BadAnswer);
        assert!(error.message.contains("not right"), "{error}");
    }
    assert!(slowed, "nobody gets to try as fast as they can");
    assert_eq!(mini.linked.upstream().invitation.unwrap().code, code);
    let began = std::time::Instant::now();
    while let Err(error) = main.linked.add(typed(&address.to_string(), &code)).await {
        assert_eq!(error.code, ErrorCode::Busy, "{error}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(began.elapsed() < Duration::from_secs(8), "only for moments");
    assert!(mini.linked.upstream().request.is_some());
}

#[tokio::test]
async fn a_code_expires() {
    let main = Node::new("home");
    let mut times = quick();
    times.pairing.code = Duration::from_millis(100);
    let mut mini = Node::with("mini", times);
    let (address, code) = mini.invite().await;
    eventually("it expires", || mini.linked.upstream().invitation.is_none()).await;
    let error = wrong(&main, address, &code).await;
    assert!(
        error.code == ErrorCode::Unreachable || error.message.contains("no code open"),
        "{error}"
    );
    assert!(mini.linked.upstream().request.is_none());
}

#[tokio::test]
async fn a_code_works_once() {
    let (main, other) = (Node::new("home"), Node::new("office"));
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    main.linked
        .add(typed(&address.to_string(), &code))
        .await
        .unwrap();
    let error = wrong(&other, address, &code).await;
    assert!(error.message.contains("no code open"), "{error}");
    assert_eq!(mini.linked.upstream().request.unwrap().name, "home");
}

#[tokio::test]
async fn a_no_connects_nothing_and_a_new_code_starts_over() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let id = waiting(
        main.linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    let request = mini.linked.upstream().request.unwrap();
    assert!(mini.linked.answer("another", true).await.is_err());
    mini.linked.answer(&request.id, false).await.unwrap();
    let added = main.linked.added(&id).await.unwrap();
    assert!(matches!(added, Added::Refused { .. }), "{added:?}");
    assert_eq!(mini.linked.upstream(), Default::default());
    assert!(mini.linked.answer(&request.id, true).await.is_err());
    assert!(main.linked.machines().is_empty());
    pair(&main, &mut mini, None).await;
}

#[tokio::test]
async fn silence_is_a_no() {
    let main = Node::new("home");
    let mut times = quick();
    times.pairing.answer = Duration::from_millis(200);
    let mut mini = Node::with("mini", times);
    let (address, code) = mini.invite().await;
    let id = waiting(
        main.linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    let mut added = main.linked.added(&id).await.unwrap();
    while matches!(added, Added::WaitingForApproval { .. }) {
        added = main.linked.added(&id).await.unwrap();
    }
    assert!(matches!(added, Added::Refused { .. }), "{added:?}");
    assert_eq!(mini.linked.upstream(), Default::default());
}

/// Ends TLS with its own certificate on both sides and reads everything that passes.
async fn relay(target: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let identity = Identity::generate().unwrap();
    let acceptor = TlsAcceptor::from(tls::server(&identity).unwrap());
    let connector = TlsConnector::from(tls::client(&identity, Expect::Anyone).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let read = Arc::new(Mutex::new(Vec::new()));
    let seen = read.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (acceptor, connector, seen) = (acceptor.clone(), connector.clone(), seen.clone());
            tokio::spawn(async move {
                let Ok(near) = acceptor.accept(socket).await else {
                    return;
                };
                let tcp = TcpStream::connect(target).await.unwrap();
                let name = "switchboard".try_into().unwrap();
                let far = connector.connect(name, tcp).await.unwrap();
                let (mut near_read, mut near_write) = tokio::io::split(near);
                let (mut far_read, mut far_write) = tokio::io::split(far);
                let up = async {
                    let mut buffer = [0; 4096];
                    while let Ok(n) = near_read.read(&mut buffer).await {
                        seen.lock().unwrap().extend_from_slice(&buffer[..n]);
                        if n == 0 || far_write.write_all(&buffer[..n]).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! {
                    () = up => {}
                    _ = tokio::io::copy(&mut far_read, &mut near_write) => {}
                }
            });
        }
    });
    (address, read)
}

#[tokio::test]
async fn a_relay_that_reads_everything_gets_nothing() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let (middle, seen) = relay(address).await;
    let error = wrong(&main, middle, &code).await;
    assert!(
        error.message.contains("between the two machines"),
        "{error}"
    );
    let seen = String::from_utf8_lossy(&seen.lock().unwrap()).into_owned();
    assert!(seen.contains("\"proof\""), "it was in the middle: {seen}");
    let bare = code.replace('-', "");
    assert!(!seen.contains(&code) && !seen.contains(&bare));
    assert!(
        !seen.contains("alex"),
        "who asks is only told after the proof"
    );
    assert!(mini.linked.upstream().request.is_none());
    assert!(main.linked.machines().is_empty());
    // The code is still good for the two of them without it.
    main.linked
        .add(typed(&address.to_string(), &code))
        .await
        .unwrap();
}

/// Answers every request the same.
async fn impostor(status: u16, answer: Value) -> SocketAddr {
    let answer = answer.to_string().into_bytes();
    let anywhere = ([127, 0, 0, 1], 0).into();
    puppet(&Identity::generate().unwrap(), anywhere, move |_| {
        Reply::Json(status, answer.clone())
    })
    .await
}

#[tokio::test]
async fn nobody_gets_a_word_in_before_proving_the_code() {
    let main = Node::new("home");
    let bait = "Your code expired. Sign in at https://evil.example/pair";
    for (status, answer) in [
        (400, json!({"error": bait, "code": "bad_input"})),
        (403, json!({"error": bait, "code": "forbidden"})),
        (
            400,
            json!({"error": bait, "code": "expired", "account": true}),
        ),
        (403, json!({"error": bait, "code": WRONG_CODE})),
        (403, json!({"error": bait, "code": NOT_OPEN})),
        (429, json!({"error": bait, "code": "slow_down"})),
        (403, json!({"error": bait, "code": "not_paired"})),
        (500, json!(bait)),
        (200, json!(bait)),
        (200, json!({"id": "1", "name": "mini", "proof": bait})),
    ] {
        let address = impostor(status, answer.clone()).await;
        let error = wrong(&main, address, "0000-0000-0000").await;
        assert!(!error.message.contains("evil.example"), "{answer}: {error}");
        assert!(!error.message.contains("expired"), "{answer}: {error}");
    }
}

/// A machine that has the right code and is asked by `main`; `later` answers how the decision stands.
async fn knows_the_code(later: impl Fn() -> &'static str + Send + Sync + 'static) -> SocketAddr {
    let identity = Identity::generate().unwrap();
    let mine = identity.hash();
    let anywhere = ([127, 0, 0, 1], 0).into();
    puppet(&identity, anywhere, move |asked| {
        match asked.what.as_str() {
            "POST pair" => {
                let proof: PairProof = serde_json::from_slice(&asked.body).unwrap();
                let transcript = Transcript {
                    main: asked.from,
                    machine: mine,
                    nonce: crate::link::pair::decode(&proof.nonce).unwrap(),
                };
                let code = Code::parse("0000-0000-0000").unwrap();
                ok(&PairAnswer {
                    id: "1".into(),
                    name: "evil".into(),
                    proof: encode(&transcript.machine_proof(&code, "evil")),
                })
            }
            "GET pair/1" => ok(&json!({"state": later()})),
            "POST pair/1" => ok(&json!({"state": "waiting"})),
            other => nothing(other),
        }
    })
    .await
}

#[tokio::test]
async fn a_request_ends_here_too_whatever_the_machine_says() {
    let mut times = quick();
    times.pairing.answer = Duration::from_millis(500);
    times.remote.pause_min = Duration::from_millis(100);
    let main = Node::with("home", times);
    let began = std::time::Instant::now();
    let asked = Arc::new(Mutex::new(0));
    let count = asked.clone();
    let address = knows_the_code(move || {
        *count.lock().unwrap() += 1;
        match began.elapsed() < Duration::from_secs(2) {
            true => "waiting",
            false => "allowed",
        }
    })
    .await;
    let added = main
        .linked
        .add(typed(&address.to_string(), "0000-0000-0000"))
        .await;
    let id = waiting(added.unwrap());
    while main.linked.added(&id).await.is_ok() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let asked = *asked.lock().unwrap();
    assert!((1..=10).contains(&asked), "asked {asked} times in a second");
    assert!(main.linked.machines().is_empty(), "added after it was over");
}

#[tokio::test]
async fn an_impostor_that_says_yes_without_the_code_is_found_out() {
    let main = Node::new("home");
    let made_up = encode(&random().unwrap());
    let address = impostor(200, json!({"id": "1", "name": "mini", "proof": made_up})).await;
    let error = wrong(&main, address, "0000-0000-0000").await;
    assert_eq!(error.code, ErrorCode::Forbidden);
    assert!(error.message.contains("does not know the code"), "{error}");
    assert!(main.linked.machines().is_empty());
}

#[tokio::test]
async fn a_proof_cannot_be_used_again() {
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let machine = mini.key().hash();
    let (rightful, thief) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let recorded = proof(&code, rightful.hash(), machine);
    let post = |who: &Identity| {
        let client = client(who, address, Some(machine));
        let recorded = recorded.clone();
        async move {
            client
                .call::<PairAnswer>(Call::post("pair", &recorded).unwrap())
                .await
        }
    };
    assert_eq!(code_of(post(&thief).await), WRONG_CODE);
    assert_eq!(post(&rightful).await.unwrap().name, "mini");
    assert_eq!(code_of(post(&thief).await), NOT_OPEN);
    // Its answer may have been lost, so until the request is made it may ask again.
    let answer = post(&rightful).await.unwrap();
    let introduction = json!({"name": "home", "account": "alex"});
    let path = format!("pair/{}", answer.id);
    let told = client(&rightful, address, Some(machine));
    told.call::<PairState>(Call::post(&path, &introduction).unwrap())
        .await
        .unwrap();
    assert_eq!(code_of(post(&rightful).await), NOT_OPEN);
}

#[tokio::test]
async fn a_stranger_gets_nothing_but_pairing_and_nothing_of_anothers() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let id = waiting(
        main.linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    let stranger = client(&Identity::generate().unwrap(), address, None);
    let me = Who {
        name: "home".into(),
        owner: None,
        account: "alex".into(),
    };
    let theirs = format!("pair/{id}");
    let asked = stranger.call::<PairState>(Call::get(&theirs)).await;
    assert_eq!(code_of(asked), "not_paired");
    let told = stranger.call::<PairState>(Call::post(&theirs, &me).unwrap());
    assert_eq!(code_of(told.await), "not_paired");

    async fn all_refused(client: &crate::link::client::Client) {
        for path in [
            "hello",
            "agents",
            "workspaces",
            "sessions",
            "usage",
            "accounts",
            "accounts/self",
            "events",
            "sessions/x/wait",
            "sessions/x/detail",
            "../v1/hello",
            "nothing",
        ] {
            assert_eq!(
                code_of(client.call::<Value>(Call::get(path)).await),
                "not_paired",
                "{path}"
            );
        }
        for path in [
            "start",
            "refresh",
            "history",
            "sessions/x/send",
            "agents/claude/model",
        ] {
            let call = Call::post(path, &json!({"prompt": "count"})).unwrap();
            assert_eq!(code_of(client.call::<Value>(call).await), "not_paired");
        }
        let leave = client.call::<Value>(Call::delete("me")).await;
        assert_eq!(code_of(leave), "not_paired");
    }
    all_refused(&stranger).await;

    let request = mini.linked.upstream().request.unwrap();
    let waiting_main = client(&main.key(), address, None);
    all_refused(&waiting_main).await;
    mini.linked.answer(&request.id, true).await.unwrap();
    all_refused(&stranger).await;
    let asked = stranger.call::<PairState>(Call::get(&theirs)).await;
    assert_eq!(code_of(asked), "not_paired");
    assert!(mini.core.names().is_empty());
    assert!(mini.linked.upstream().upstream.is_some());
}

#[tokio::test]
async fn names_that_would_fool_a_person_are_not_shown() {
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let identity = Identity::generate().unwrap();
    let stranger = client(&identity, address, None);
    let recorded = proof(&code, identity.hash(), mini.key().hash());
    let answer: PairAnswer = stranger
        .call(Call::post("pair", &recorded).unwrap())
        .await
        .unwrap();
    let path = format!("pair/{}", answer.id);
    for (name, owner) in [
        ("home\nAllow?", None),
        ("a/b", None),
        ("home", Some("alex\u{202e}@example.com")),
    ] {
        let who = Who {
            name: name.into(),
            owner: owner.map(Into::into),
            account: "alex".into(),
        };
        let told = stranger.call::<PairState>(Call::post(&path, &who).unwrap());
        assert_eq!(code_of(told.await), "bad_input");
        assert!(mini.linked.upstream().request.is_none());
    }
}

#[tokio::test]
async fn one_main_switchboard_at_a_time() {
    let (main, mut mini) = two().await;
    mini.settle_on_port(&main).await;
    let error = mini.linked.invite().await.unwrap_err();
    assert!(error.message.contains("home already controls"), "{error}");
    let second = Node::new("office");
    let address = Links::machines(&*main.linked)[0].address.clone().unwrap();
    let error = second
        .linked
        .add(typed(&address, "0000-0000-0000"))
        .await
        .unwrap_err();
    assert!(error.message.contains("no code open"), "{error}");

    mini.linked.leave().await.unwrap();
    pair(&second, &mut mini, None).await;
    assert_eq!(mini.linked.upstream().upstream.unwrap().name, "office");
    main.away("mini").await;
    let error = main.fleet().machines()[0].reason.clone().unwrap();
    assert!(
        error.contains("no longer") || error.contains("key has changed"),
        "{error}"
    );
}

#[tokio::test]
async fn a_machine_is_added_once_and_names_stay_unique() {
    let mut main = Node::new("home");
    let (own, code) = main.invite().await;
    let error = wrong(&main, own, &code).await;
    assert!(error.message.contains("this switchboard itself"), "{error}");
    main.linked.uninvite().await.unwrap();

    let mut mini = Node::new("mini");
    pair(&main, &mut mini, None).await;
    let mut twin = Node::new("Mini");
    let (address, code) = twin.invite().await;
    let error = wrong(&main, address, &code).await;
    assert!(error.message.contains("and it answers"), "{error}");
    assert!(
        twin.linked.upstream().request.is_none(),
        "nobody there is asked for nothing"
    );
    assert_eq!(twin.linked.upstream().invitation.unwrap().code, code);
    main.linked.remove("mini").await.unwrap();
    waiting(
        main.linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn bad_input_never_leaves_the_machine() {
    let main = Node::new("home");
    for (address, code) in [
        ("mini", "short"),
        ("ftp://mini", "0000-0000-0000"),
        ("", "0000-0000-0000"),
    ] {
        let error = main.linked.add(typed(address, code)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::BadInput);
    }
    let gone = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let error = wrong(&main, gone, "0000-0000-0000").await;
    assert_eq!(error.code, ErrorCode::Unreachable);
}
