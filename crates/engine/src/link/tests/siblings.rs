//! What a machine learns about the others under the same main one.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::support::*;
use crate::link::client::{Call, CallError, Trouble};
use crate::link::keys::Identity;
use crate::link::{Links, Sibling};

fn others(node: &Node) -> Option<Vec<(String, bool)>> {
    let others: Vec<Sibling> = node.linked.upstream().upstream?.others?;
    Some(others.into_iter().map(|s| (s.name, s.online)).collect())
}

async fn learns(node: &Node, expected: &[(&str, bool)]) {
    let expected: Vec<_> = expected.iter().map(|(n, on)| ((*n).into(), *on)).collect();
    let what = format!("{} learns {expected:?}", node.name);
    eventually(&what, || others(node).as_ref() == Some(&expected)).await;
}

#[tokio::test]
async fn machines_under_one_main_one_learn_who_else_is_there() {
    let (mut main, mini) = two().await;
    learns(&mini, &[]).await;
    let mut attic = Node::new("attic");
    pair(&main, &mut attic, None).await;
    learns(&mini, &[("attic", true)]).await;
    learns(&attic, &[("mini", true)]).await;

    attic.stop().await;
    learns(&mini, &[("attic", false)]).await;
    attic.start();
    learns(&mini, &[("attic", true)]).await;
    learns(&attic, &[("mini", true)]).await;

    main.stop().await;
    eventually("mini is alone", || {
        !mini.linked.upstream().upstream.unwrap().connected
    })
    .await;
    assert_eq!(others(&mini), None, "nobody knows who is online now");
    main.start();
    learns(&mini, &[("attic", true)]).await;

    main.linked.remove("attic").await.unwrap();
    learns(&mini, &[]).await;
    assert!(attic.linked.upstream().upstream.is_none());
}

#[tokio::test]
async fn nothing_of_it_stays_when_control_ends() {
    let (main, mut mini) = two().await;
    let mut attic = Node::new("attic");
    pair(&main, &mut attic, None).await;
    learns(&mini, &[("attic", true)]).await;
    mini.linked.leave().await.unwrap();
    learns(&attic, &[("mini", false)]).await;

    let office = Node::new("office");
    pair(&office, &mut mini, None).await;
    learns(&mini, &[]).await;
}

#[tokio::test]
async fn only_names_and_whether_they_are_online_are_told() {
    let told: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = told.clone();
    let (main, _evil) = with_puppet(quick(), move |asked| {
        if asked.what == "POST above" {
            let body: Value = serde_json::from_slice(&asked.body).unwrap();
            log.lock().unwrap().push(body["others"].clone());
        }
        nothing(&asked.what)
    })
    .await;
    let mut mini = Node::new("mini");
    pair(&main, &mut mini, None).await;
    let expected = json!([{"name": "mini", "online": true}]);
    eventually("it is told", || {
        told.lock().unwrap().last() == Some(&expected)
    })
    .await;
}

#[tokio::test]
async fn a_machine_that_refuses_the_list_stays_connected() {
    let (main, _old) = with_puppet(quick(), |asked| match asked.what.as_str() {
        "POST above" => Reply::Json(404, br#"{"error":"There is no such request."}"#.to_vec()),
        what => nothing(what),
    })
    .await;
    main.connected("evil").await;
    let mut mini = Node::new("mini");
    pair(&main, &mut mini, None).await;
    tokio::time::sleep(quick().remote.settle * 5).await;
    assert!(main.machine("evil").reachable);
}

#[tokio::test]
async fn a_hostile_list_is_cut_to_what_makes_sense() {
    let (main, mut mini) = two().await;
    learns(&mini, &[]).await;
    let (address, main_key) = (mini.address(), main.key());
    let hostile = client(&main_key, address, None);
    let me = json!({"name": "home", "account": "alex", "key_hash": main_key.hash().to_string()});
    let said = |list: &Value| json!({"others": list, "above": [me]});
    let tell = async |list: &Value| {
        let body = said(list);
        let call = Call::post("above", &body).unwrap();
        hostile.call::<Value>(call).await
    };

    let strange = json!([
        {"name": "attic", "online": true, "address": "192.0.2.7", "owner": "sam@example.com"},
        {"name": "ATTIC", "online": false},
        {"name": "Mini", "online": true},
        {"name": "home", "online": true},
        {"name": "\u{1b}[2J", "online": true},
        {"name": "a\u{202e}b", "online": true},
        {"name": "a/b", "online": true},
        {"name": "", "online": true},
        {"name": "x".repeat(41), "online": true},
        {"name": "maybe", "online": "yes"},
        {"name": ["deep"], "online": true},
        "text",
        {"name": "den", "online": false},
    ]);
    tell(&strange).await.unwrap();
    learns(&mini, &[("attic", true), ("den", false)]).await;

    let many = |n: usize| -> Value {
        let one = |i| json!({"name": format!("m{i}"), "online": true});
        (0..n).map(one).collect()
    };
    tell(&many(1_500)).await.unwrap();
    assert_eq!(others(&mini).unwrap().len(), 200);
    for refused in [many(20_000), json!({"name": "attic"})] {
        let told = tell(&refused).await;
        assert!(matches!(told, Err(CallError::Refused { .. })), "{told:?}");
    }
    assert_eq!(others(&mini).unwrap().len(), 200);

    let stranger = client(&Identity::generate().unwrap(), address, None);
    let body = said(&strange);
    let call = Call::post("above", &body).unwrap();
    let told = stranger.call::<Value>(call).await;
    assert!(
        matches!(told, Err(CallError::Trouble(Trouble::NotPaired))),
        "{told:?}"
    );

    // What was said on an earlier connection does not count on the next one.
    mini.settle_on_port(&main).await;
    learns(&mini, &[]).await;
}
