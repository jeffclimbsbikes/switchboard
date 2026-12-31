//! What is particular to the ACP driver, against the repo's fake agent (the official TypeScript SDK).

mod drivers_support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use drivers_support::*;
use serde_json::{Value, json};
use switchboard::drivers::acp::AcpDriver;
use switchboard::drivers::{Driver, DriverEvent};
use switchboard::types::{
    Answer, ApprovalKind, Choice, PendingRequest, StopReason, SubagentStatus,
};

fn models(rig: &Rig) -> Vec<Value> {
    rig.read("models.log")
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

async fn start_with_model(model: &str) -> (Rig, Recorder) {
    let mut rig = acp_rig("resume");
    let log = rig.path("models.log");
    rig.env.extend(vars(&[("FAKE_ACP_MODEL_LOG", &log)]));
    let (mut options, mut rec) = rig.options();
    options.model = Some(model.to_owned());
    let session = rig.driver.start(options).await.unwrap();
    assert_eq!(result_of(&rec.turn(&session, "reply ok").await), "ok");
    session.close().await;
    (rig, rec)
}

fn errors(rec: &Recorder) -> Vec<DriverEvent> {
    rec.events
        .iter()
        .filter(|e| matches!(e, DriverEvent::Error { .. }))
        .cloned()
        .collect()
}

async fn failure(command: &[&str]) -> String {
    let mut driver = AcpDriver::new(
        command.iter().map(|s| s.to_string()).collect(),
        BTreeMap::new(),
        None,
    );
    driver.handshake_timeout = Duration::from_secs(2);
    let rig = acp_rig("resume");
    let (options, _rec) = rig.options();
    match driver.start(options).await {
        Ok(_) => panic!("{command:?} started"),
        Err(error) => error,
    }
}

#[tokio::test]
async fn applies_a_model_by_its_value_or_its_name() {
    for (wanted, value) in [
        ("fake-large", "fake-large"),
        ("fake-cloud/kimi-k3.1-pro", "fake-cloud/kimi-k3.1-pro"),
        ("fake-cloud/Kimi K3.1 Pro", "fake-cloud/kimi-k3.1-pro"),
    ] {
        let (rig, rec) = start_with_model(wanted).await;
        assert_eq!(
            models(&rig),
            [json!({"configId": "model", "value": value})],
            "{wanted}"
        );
        assert!(errors(&rec).is_empty());
    }
}

#[tokio::test]
async fn says_so_when_the_model_is_not_offered() {
    let (rig, rec) = start_with_model("fake-cloud/nope").await;
    assert!(models(&rig).is_empty());
    assert_eq!(
        errors(&rec),
        [DriverEvent::Error {
            message: "model fake-cloud/nope was not applied: the agent does not offer it"
                .to_owned(),
            fatal: false,
        }]
    );
}

#[tokio::test]
async fn reports_each_turns_cost_from_cumulative_updates() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    let mut costs = Vec::new();
    for text in ["spend 0.5", "spend 0.25", "reply free"] {
        let DriverEvent::TurnEnd { cost_usd, .. } = rec.turn(&session, text).await else {
            panic!();
        };
        costs.push(cost_usd);
    }
    assert_eq!(costs, [Some(0.5), Some(0.25), None]);
    session.close().await;
}

#[tokio::test]
async fn does_not_repeat_the_history_that_load_replays() {
    let rig = acp_rig("load");
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "count").await;
    let id = rec.session_id().await;
    session.close().await;
    let (session, mut rec) = rig.resume(&id).await;
    assert_eq!(result_of(&rec.turn(&session, "count").await), "turn 2");
    assert!(!format!("{:?}", rec.events).contains("REPLAYED"));
    session.close().await;
}

#[tokio::test]
async fn fails_when_resuming_an_unknown_conversation() {
    let rig = acp_rig("resume");
    let (mut options, rec) = rig.options();
    options.resume = Some("fake-missing".to_owned());
    assert!(rig.driver.start(options).await.is_err());
    assert!(!alive_after(rec).await);
}

async fn alive_after(mut rec: Recorder) -> bool {
    rec.settle(Duration::from_millis(100)).await;
    alive(rec.pid())
}

#[tokio::test]
async fn follows_tool_calls_and_flushes_text_between_them() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    let end = rec.turn(&session, "tools").await;
    assert_eq!(result_of(&end), "before\n\nafter");
    let kinds: Vec<String> = rec
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::Text { .. } => Some("text".to_owned()),
            DriverEvent::Tool { title, status, .. } => Some(format!("{title}:{status:?}")),
            DriverEvent::TurnEnd { .. } => Some("end".to_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "text",
            "read file:Pending",
            "read file:Running",
            "read file:Done",
            "text",
            "end"
        ]
    );
    assert!(rec.subagents().is_empty());
    session.close().await;
}

#[tokio::test]
async fn derives_subagents_from_the_task_tool_call() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "subagent 30").await;
    assert_eq!(
        rec.statuses(),
        [SubagentStatus::Running, SubagentStatus::Completed]
    );
    assert!(rec.tools().iter().any(|(title, _)| title == "task"));
    let mark = rec.events.len();
    rec.turn(&session, "instant-subagent").await;
    assert!(rec.events.iter().skip(mark).any(|e| matches!(e,
        DriverEvent::Subagent { status: SubagentStatus::Running, description: Some(d), agent_type: Some(a), .. }
            if d == "check the docs" && a == "general")));
    assert_eq!(rec.statuses()[2..], rec.statuses()[..2]);
    rec.turn(&session, "subagent 20 failed").await;
    assert_eq!(rec.statuses().last(), Some(&SubagentStatus::Failed));
    session.close().await;
}

#[tokio::test]
async fn an_interrupted_subagent_stays_open_for_the_manager() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    session.prompt("subagent 60000").await.unwrap();
    rec.wait(|e| matches!(e, DriverEvent::Subagent { .. }))
        .await;
    session.interrupt().await.unwrap();
    let end = rec.wait(is_turn_end).await;
    assert!(matches!(
        end,
        DriverEvent::TurnEnd {
            stop_reason: StopReason::Cancelled,
            ..
        }
    ));
    assert_eq!(rec.statuses(), [SubagentStatus::Running]);
    session.close().await;
}

#[tokio::test]
async fn maps_form_fields_in_their_order_and_converts_the_answers() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    session.prompt("askform").await.unwrap();
    let PendingRequest::Question { id, questions } = rec.request().await else {
        panic!("not a question");
    };
    let shape: Vec<(&str, usize)> = questions
        .iter()
        .map(|q| (q.question.as_str(), q.options.len()))
        .collect();
    assert_eq!(shape, [("Proceed?", 2), ("Name", 0), ("Count", 0)]);
    let answers = [("Proceed?", "yes"), ("Name", "Ada"), ("Count", "3")]
        .map(|(q, a)| (q.to_owned(), Choice::One(a.to_owned())));
    let answer = Answer::Question {
        answers: answers.into(),
        note: None,
    };
    session.respond(&id, answer).await.unwrap();
    let end = rec.wait(is_turn_end).await;
    let form: Value = serde_json::from_str(result_of(&end).trim_start_matches("form: ")).unwrap();
    assert_eq!(form, json!({"proceed": true, "name": "Ada", "count": 3}));
    session.close().await;
}

#[tokio::test]
async fn passes_permission_options_one_to_one_and_checks_the_answer() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    session.prompt("approve deploy").await.unwrap();
    let PendingRequest::Approval { id, options, .. } = rec.request().await else {
        panic!("not an approval");
    };
    let shape: Vec<_> = options
        .iter()
        .map(|o| (o.id.as_str(), o.label.as_str(), o.kind))
        .collect();
    assert_eq!(
        shape,
        [
            ("allow_once", "Allow once", ApprovalKind::AllowOnce),
            ("allow_always", "Always allow", ApprovalKind::AllowAlways),
            ("reject_once", "Reject", ApprovalKind::RejectOnce),
            ("reject_always", "Always reject", ApprovalKind::RejectAlways),
        ]
    );
    let approval = |option: &str| Answer::Approval {
        option_id: option.to_owned(),
        message: None,
    };
    assert_eq!(
        session.respond(&id, approval("maybe")).await,
        Err("unknown option maybe".to_owned())
    );
    let question = Answer::Question {
        answers: BTreeMap::new(),
        note: None,
    };
    assert_eq!(
        session.respond(&id, question).await,
        Err("expected an approval answer".to_owned())
    );
    session
        .respond(&id, approval("reject_always"))
        .await
        .unwrap();
    assert_eq!(result_of(&rec.wait(is_turn_end).await), "denied deploy");
    assert_eq!(
        session.respond(&id, approval("allow_once")).await,
        Err(format!("no pending request {id}"))
    );
    session.close().await;
}

#[tokio::test]
async fn interrupting_cancels_a_pending_permission() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    session.prompt("approve deploy").await.unwrap();
    rec.request().await;
    session.interrupt().await.unwrap();
    let end = rec.wait(is_turn_end).await;
    assert!(matches!(
        end,
        DriverEvent::TurnEnd {
            stop_reason: StopReason::Cancelled,
            ..
        }
    ));
    session.close().await;
}

#[tokio::test]
async fn rejects_a_second_prompt_while_a_turn_runs() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    session.prompt("slow 60000").await.unwrap();
    assert_eq!(
        session.prompt("reply hi").await,
        Err("a turn is already running".to_owned())
    );
    session.interrupt().await.unwrap();
    rec.wait(is_turn_end).await;
    session.close().await;
}

#[tokio::test]
async fn start_says_why_an_agent_could_not_be_used() {
    assert!(
        failure(&["/nonexistent/acp-agent"])
            .await
            .starts_with("cannot start /nonexistent/acp-agent: ")
    );
    assert_eq!(
        failure(&["sh", "-c", "exit 3"]).await,
        "agent process exited (code 3)"
    );
    assert_eq!(
        failure(&["sh", "-c", "exec sleep 60"]).await,
        "the agent did not answer in time"
    );
    assert_eq!(
        failure(&["sh", "-c", "head -c 40000000 /dev/zero; exec sleep 60"]).await,
        "agent wrote a line longer than 32 MB"
    );
}

#[tokio::test]
async fn dropping_the_session_ends_the_agent() {
    let rig = acp_rig("resume");
    let (session, mut rec) = rig.start().await;
    rec.session_id().await;
    let pid = rec.pid();
    drop(session);
    let deadline = std::time::Instant::now() + WAIT;
    while alive(pid) {
        assert!(std::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_session_env_reaches_the_agent_and_the_service_mark_does_not() {
    let mut rig = acp_rig("resume");
    let seen = rig.path("env.log");
    rig.env.extend(vars(&[
        ("FAKE_ENV_LOG", &seen),
        ("SWITCHBOARD_SESSION", "otter"),
        ("SWITCHBOARD_SERVICE", "1"),
    ]));
    rig.driver = Arc::new(acp(vars(&[("SWITCHBOARD_SERVICE", "1")])));
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "reply hi").await;
    session.close().await;
    assert_eq!(
        rig.read("env.log").trim(),
        r#"{"SWITCHBOARD_SESSION":"otter"}"#
    );
}
