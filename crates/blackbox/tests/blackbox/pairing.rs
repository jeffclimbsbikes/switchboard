use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blackbox::{
    EXIT_OK, Machine, Sandbox, Server, add, front_settings, open_code, pair, start_machine, until,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{WebPkiSupportedAlgorithms, ring};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use tokio_rustls::rustls::{self, ClientConfig, DigitallySignedStruct, SignatureScheme};

/// Every agent the main one lists, and whether it can be reached.
async fn agents(main: &Server) -> BTreeMap<String, bool> {
    let answer = main.client().await.call("agents", json!({})).await;
    let listed = answer.data["agents"].as_array().cloned().expect("agents");
    listed
        .iter()
        .map(|a| {
            let id = a["id"].as_str().expect("an id").to_owned();
            (id, a["unreachable"] != true)
        })
        .collect()
}

fn all() -> BTreeMap<String, bool> {
    ["claude", "a/claude", "b/claude"]
        .map(|id| (id.to_owned(), true))
        .into()
}

fn all_but_a() -> BTreeMap<String, bool> {
    let mut all = all();
    all.insert("a/claude".into(), false);
    all
}

async fn paired(sandbox: &Sandbox, names: &[&str]) -> (Server, Vec<Machine>) {
    let mut machines = Vec::new();
    for name in names {
        machines.push(start_machine(sandbox, name, json!({})).await);
    }
    let main = sandbox.server(front_settings()).await;
    for machine in &machines {
        pair(sandbox, &main, machine).await;
    }
    until("every machine to answer", 10_000, async || {
        agents(&main).await.values().all(|up| *up).then_some(())
    })
    .await;
    (main, machines)
}

async fn back(main: &Server) {
    until("a to come back", 20_000, async || {
        (agents(main).await["a/claude"]).then_some(())
    })
    .await;
}

#[tokio::test]
async fn the_main_one_lists_its_own_and_both_machines_agents_and_workspaces() {
    let sandbox = Sandbox::new();
    let (main, _machines) = paired(&sandbox, &["a", "b"]).await;
    assert_eq!(agents(&main).await, all());
    let answer = main.client().await.call("agents", json!({})).await;
    let mut workspaces: Vec<&str> = answer.data["workspaces"]
        .as_array()
        .expect("workspaces")
        .iter()
        .filter_map(|w| w["id"].as_str())
        .collect();
    workspaces.sort_unstable();
    assert_eq!(workspaces, ["a/ws", "b/ws", "ws"]);
    let listed = sandbox
        .cli(&["machines", "--json", "--config", &main.config])
        .await;
    let listed: Vec<Value> = serde_json::from_str(&listed.stdout).expect("JSON");
    let named: Vec<(&Value, &Value)> = listed
        .iter()
        .map(|m| (&m["name"], &m["reachable"]))
        .collect();
    assert_eq!(
        named,
        [(&json!("a"), &json!(true)), (&json!("b"), &json!(true))]
    );
}

#[tokio::test]
async fn four_in_a_row_offer_the_last_one_to_the_first() {
    let sandbox = Sandbox::new();
    let main = sandbox.server(front_settings()).await;
    let mut machines = Vec::new();
    // An agent that gives up at once: how that ended has to come back from the last one.
    let quits = sandbox.script("bin/quits", "exit 1");
    let agents_there = json!({ "claude": { "driver": "claude", "executable": quits } });
    for name in ["a", "b", "c"] {
        let over = json!({ "agents": agents_there });
        machines.push(start_machine(&sandbox, name, over).await);
    }
    pair(&sandbox, &main, &machines[0]).await;
    pair(&sandbox, &machines[0].server, &machines[1]).await;
    pair(&sandbox, &machines[1].server, &machines[2]).await;
    until("the last one to show at the first", 10_000, async || {
        agents(&main).await.get("a/b/c/claude").copied()
    })
    .await;

    let client = main.client().await;
    let started = client
        .call("start", json!({ "prompt": "hi", "agent": "a/b/c/claude" }))
        .await;
    let session = started.data["session"].as_str().expect("a session");
    assert!(session.starts_with("a/b/c/"), "{session}");
    until("its end to show at the first", 10_000, async || {
        let waited = client.call("wait", json!({ "session": session })).await;
        (waited.data["state"] == "failed").then_some(())
    })
    .await;

    machines[1].server.kill9().await;
    until("what is beyond to stop answering", 10_000, async || {
        (agents(&main).await.get("a/b/c/claude") == Some(&false)).then_some(())
    })
    .await;
    assert!(agents(&main).await["a/claude"]);
    machines[1].server.start(&sandbox).await;
    until("it to come back", 20_000, async || {
        (agents(&main).await.get("a/b/c/claude") == Some(&true)).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_wrong_code_pairs_nothing() {
    let sandbox = Sandbox::new();
    let machine = start_machine(&sandbox, "a", json!({})).await;
    let main = sandbox.server(front_settings()).await;
    let mut code = open_code(&sandbox, &machine).await;
    let last = code.pop();
    code.push(if last == Some('7') { '8' } else { '7' });
    let exit = add(&sandbox, &main, &machine, &code).exited().await;
    assert_ne!(exit.code, Some(0));
    assert_eq!(
        agents(&main).await,
        BTreeMap::from([("claude".to_owned(), true)])
    );
}

/// Takes any machine's certificate: the stranger does not care who it talks to.
#[derive(Debug)]
struct AnyMachine(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for AnyMachine {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// What a request for `/link/v1/hello` gets back: nothing when the handshake is turned down.
async fn hello(port: u16, with_certificate: bool) -> String {
    // Deprecated for lacking post-quantum key exchange, which this test does not need.
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let algorithms = provider.signature_verification_algorithms;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyMachine(algorithms)));
    let config = if with_certificate {
        // The one kind of key a switchboard has.
        let own = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        let cert = rcgen::CertificateParams::new(vec!["stranger".to_owned()])
            .and_then(|params| params.self_signed(&own))
            .expect("a certificate");
        let key = PrivatePkcs8KeyDer::from(own.serialize_der());
        config
            .with_client_auth_cert(vec![cert.der().clone()], key.into())
            .expect("a certificate")
    } else {
        config.with_no_client_auth()
    };
    let request = b"GET /link/v1/hello HTTP/1.1\r\nHost: machine\r\nConnection: close\r\n\r\n";
    let talk = async {
        let tcp = TcpStream::connect(("127.0.0.1", port)).await?;
        let name = ServerName::from(IpAddr::from([127, 0, 0, 1]));
        let mut tls = TlsConnector::from(Arc::new(config))
            .connect(name, tcp)
            .await?;
        tls.write_all(request).await?;
        let mut answer = Vec::new();
        // A connection cut short still leaves what came before.
        if let Err(error) = tls.read_to_end(&mut answer).await {
            answer.extend(error.to_string().into_bytes());
        }
        std::io::Result::Ok(String::from_utf8_lossy(&answer).into_owned())
    };
    tokio::time::timeout(Duration::from_secs(20), talk)
        .await
        .expect("the machine ends the connection")
        .unwrap_or_else(|error| error.to_string())
}

#[tokio::test]
async fn a_paired_machine_answers_no_one_else() {
    let sandbox = Sandbox::new();
    let (_main, machines) = paired(&sandbox, &["a"]).await;
    let port = machines[0].port;
    let answer = hello(port, true).await;
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer:?}");
    assert!(answer.contains("not_paired"), "{answer:?}");
    let answer = hello(port, false).await;
    assert!(!answer.contains("HTTP/1.1 200"), "{answer:?}");
}

#[tokio::test]
async fn a_killed_machine_shows_as_unreachable_the_main_one_stays_quick_and_it_comes_back() {
    let sandbox = Sandbox::new();
    let (main, machines) = paired(&sandbox, &["a", "b"]).await;
    machines[0].server.kill9().await;
    until("a to show as unreachable", 10_000, async || {
        (!agents(&main).await["a/claude"]).then_some(())
    })
    .await;

    let client = main.client().await;
    let began = Instant::now();
    assert_eq!(agents(&main).await, all_but_a());
    client.call("sessions", json!({})).await;
    let refused = client
        .call("start", json!({ "prompt": "hi", "agent": "a/claude" }))
        .await;
    assert!(began.elapsed() < Duration::from_secs(2));
    assert_eq!(refused.data["error"], "unreachable");

    machines[0].server.start(&sandbox).await;
    back(&main).await;
    assert_eq!(agents(&main).await, all());
}

#[tokio::test]
async fn a_main_one_restarted_while_a_machine_is_down_still_lists_it_as_unreachable() {
    let sandbox = Sandbox::new();
    let (main, machines) = paired(&sandbox, &["a", "b"]).await;
    machines[0].server.kill9().await;
    main.kill9().await;
    main.start(&sandbox).await;
    assert_eq!(agents(&main).await, all_but_a());
    machines[0].server.start(&sandbox).await;
    back(&main).await;
}

#[tokio::test]
async fn sigterm_stops_a_main_one_with_machines_and_a_machine_with_its_main_one_attached() {
    let sandbox = Sandbox::new();
    let (main, machines) = paired(&sandbox, &["a"]).await;
    assert_eq!(machines[0].server.stop().await, EXIT_OK);
    assert_eq!(main.stop().await, EXIT_OK);
}

#[tokio::test]
async fn sigterm_stops_a_machine_while_a_connection_to_it_is_still_in_its_handshake() {
    let sandbox = Sandbox::new();
    let (_main, machines) = paired(&sandbox, &["a"]).await;
    let _half_open = TcpStream::connect(("127.0.0.1", machines[0].port))
        .await
        .expect("a connection");
    assert_eq!(machines[0].server.stop().await, EXIT_OK);
}
