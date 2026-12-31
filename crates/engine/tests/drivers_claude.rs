//! What is particular to the Claude Code driver, against the repo's fake claude.

mod drivers_support;

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use drivers_support::*;
use serde_json::Value;
use switchboard::drivers::claude::probe_usage;
use switchboard::drivers::{AgentSession, DriverEvent};
use switchboard::types::{
    Answer, ApprovalKind, Choice, PendingRequest, PlanStatus, StopReason, SubagentStatus,
    TokenUsage,
};

fn bypass() -> Rig {
    let mut driver = claude(fixture("fake-claude.mjs"));
    driver.permission_mode = "bypassPermissions".to_owned();
    claude_rig_with(driver)
}

fn approval(option: &str, message: Option<&str>) -> Answer {
    Answer::Approval {
        option_id: option.to_owned(),
        message: message.map(str::to_owned),
    }
}

fn log(rig: &Rig, kind: &str) -> Vec<Value> {
    rig.read("log.jsonl")
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| e["kind"] == kind)
        .collect()
}

/// A claude that is a shell script.
fn script(body: &str) -> (tempfile::TempDir, Rig) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("claude");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let rig = claude_rig_with(claude(path.to_string_lossy().into_owned()));
    (dir, rig)
}

async fn pending(rec: &mut Recorder, session: &Arc<dyn AgentSession>, prompt: &str) -> String {
    session.prompt(prompt).await.unwrap();
    rec.request().await.id().to_owned()
}

#[tokio::test]
async fn bypass_permissions_still_asks_questions_but_not_for_tools() {
    let rig = bypass();
    let (session, mut rec) = rig.start().await;
    assert_eq!(
        result_of(&rec.turn(&session, "approve deploy").await),
        "approved deploy"
    );
    assert!(
        !rec.events
            .iter()
            .any(|e| matches!(e, DriverEvent::Request { .. }))
    );
    let id = pending(&mut rec, &session, "ask pick? | a | b").await;
    let answer = Answer::Question {
        answers: [(
            "pick?".to_owned(),
            Choice::Many(vec!["a".into(), "b".into()]),
        )]
        .into(),
        note: None,
    };
    let mark = rec.events.len();
    session.respond(&id, answer).await.unwrap();
    assert_eq!(
        result_of(&rec.wait_from(mark, is_turn_end).await),
        "answered: a, b"
    );
    session.close().await;
}

#[tokio::test]
async fn titles_tools_with_a_short_argument_and_reports_how_they_ended() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "slow 50").await;
    let title = "Bash: sleep 0.05".to_owned();
    assert_eq!(
        rec.tools(),
        [
            (title.clone(), "Running".to_owned()),
            (title, "Done".to_owned())
        ]
    );
    session.close().await;
}

#[tokio::test]
async fn a_rejection_reaches_claude_with_its_message_and_fails_the_tool() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    let id = pending(&mut rec, &session, "approve deploy").await;
    session
        .respond(&id, approval("reject", Some("nope")))
        .await
        .unwrap();
    rec.wait(is_turn_end).await;
    let statuses: Vec<_> = rec.tools().into_iter().map(|(_, s)| s).collect();
    assert_eq!(statuses, ["Running", "Failed"]);
    assert_eq!(
        log(&rig, "approve_response")[0]["response"]["message"],
        "nope"
    );
    session.close().await;
}

#[tokio::test]
async fn always_allow_forwards_the_permission_suggestions() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    session.prompt("approve deploy").await.unwrap();
    let PendingRequest::Approval { id, options, .. } = rec.request().await else {
        panic!("not an approval");
    };
    let kinds: Vec<_> = options.iter().map(|o| o.kind).collect();
    assert_eq!(
        kinds,
        [
            ApprovalKind::AllowOnce,
            ApprovalKind::AllowAlways,
            ApprovalKind::RejectOnce
        ]
    );
    session
        .respond(&id, approval("always", None))
        .await
        .unwrap();
    rec.wait(is_turn_end).await;
    let sent = &log(&rig, "approve_response")[0]["response"]["updatedPermissions"];
    assert_eq!(sent[0]["rules"][0]["toolName"], "deploy");
    session.close().await;
}

#[tokio::test]
async fn interrupting_denies_what_is_pending() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    let id = pending(&mut rec, &session, "approve deploy").await;
    session.interrupt().await.unwrap();
    rec.wait(is_turn_end).await;
    assert_eq!(
        session.respond(&id, approval("allow", None)).await,
        Err(format!("no pending request {id}"))
    );
    assert_eq!(
        log(&rig, "approve_response")[0]["response"]["behavior"],
        "deny"
    );
    session.close().await;
}

#[tokio::test]
async fn an_unknown_option_is_refused_and_keeps_the_request_open() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    let id = pending(&mut rec, &session, "approve deploy").await;
    assert_eq!(
        session.respond(&id, approval("maybe", None)).await,
        Err("unknown option maybe".to_owned())
    );
    session.respond(&id, approval("allow", None)).await.unwrap();
    assert_eq!(result_of(&rec.wait(is_turn_end).await), "approved deploy");
    session.close().await;
}

#[tokio::test]
async fn refuses_an_answer_to_a_request_claude_withdrew() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "cancel").await;
    let id = rec.request().await.id().to_owned();
    assert_eq!(
        session.respond(&id, approval("allow", None)).await,
        Err(format!("no pending request {id}"))
    );
    session.close().await;
}

#[tokio::test]
async fn answers_a_control_request_it_does_not_know_with_an_error() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    assert_eq!(result_of(&rec.turn(&session, "unknown").await), "answered");
    assert!(
        rig.read("log.jsonl")
            .contains("unsupported control request: something_new")
    );
    session.close().await;
}

#[tokio::test]
async fn the_session_model_overrides_the_configured_one() {
    let mut driver = claude(fixture("fake-claude.mjs"));
    driver.model = Some("sonnet".to_owned());
    let rig = claude_rig_with(driver);
    let (mut options, mut rec) = rig.options();
    options.model = Some("opus".to_owned());
    let session = rig.driver.start(options).await.unwrap();
    rec.turn(&session, "reply hi").await;
    session.close().await;
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "reply hi").await;
    session.close().await;
    let models: Vec<_> = log(&rig, "init")
        .iter()
        .map(|e| e["model"].clone())
        .collect();
    assert_eq!(models, ["opus", "sonnet"]);
}

#[tokio::test]
async fn reports_each_turns_own_cost_and_tokens_also_after_a_resume() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    for text in ["reply one", "reply two"] {
        let end = rec.turn(&session, text).await;
        let DriverEvent::TurnEnd {
            cost_usd, tokens, ..
        } = end
        else {
            panic!();
        };
        assert_eq!(cost_usd, Some(0.25));
        assert_eq!(
            tokens,
            Some(TokenUsage {
                input: 100,
                output: 20,
                cache_read: 50,
                cache_write: 10
            })
        );
    }
    let id = rec.session_id().await;
    session.close().await;
    let (mut options, mut again) = rig.options();
    options.resume = Some(id);
    options.prior_cost_usd = Some(0.5);
    let resumed = rig.driver.start(options).await.unwrap();
    let end = again.turn(&resumed, "reply three").await;
    assert!(matches!(
        end,
        DriverEvent::TurnEnd {
            cost_usd: Some(0.25),
            ..
        }
    ));
    resumed.close().await;
}

#[tokio::test]
async fn passes_on_plan_limits() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "reply hi").await;
    let limit = rec
        .wait(|e| matches!(e, DriverEvent::RateLimit { .. }))
        .await;
    let DriverEvent::RateLimit {
        provider,
        window,
        utilization,
        resets_at,
        status,
    } = limit
    else {
        panic!();
    };
    assert_eq!(
        (provider.as_str(), window.as_str(), utilization, status),
        ("claude", "five_hour", Some(0.42), PlanStatus::Warning)
    );
    assert!(resets_at.is_some());
    session.close().await;
}

#[tokio::test]
async fn probes_plan_usage_without_a_prompt() {
    let usage = probe_usage(Some(&fixture("fake-claude.mjs")))
        .await
        .unwrap();
    assert!(usage.available);
    assert_eq!(usage.subscription_type.as_deref(), Some("max"));
    let windows: Vec<_> = usage
        .windows
        .iter()
        .map(|w| (w.window.as_str(), w.utilization))
        .collect();
    assert_eq!(
        windows,
        [("five_hour", Some(0.34)), ("seven_day", Some(0.61))]
    );
    assert!(probe_usage(Some("/nonexistent/claude")).await.is_err());
}

#[tokio::test]
async fn a_foreground_subagent_is_tracked_and_its_chatter_kept_out() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "subagent 50").await;
    assert_eq!(
        rec.statuses(),
        [SubagentStatus::Running, SubagentStatus::Completed]
    );
    let subagents = rec.subagents();
    assert_eq!(subagents[0].0, subagents[1].0);
    assert!(rec.events.iter().any(|e| matches!(e,
        DriverEvent::Subagent { description: Some(d), agent_type: Some(a), model: Some(m), .. }
            if d == "survey the repo" && a == "Explore" && m == "haiku")));
    let texts: Vec<_> = rec
        .events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, ["subagent done"]);
    session.close().await;
}

#[tokio::test]
async fn falls_back_to_the_tool_call_without_task_messages() {
    for tool in ["agent", "task"] {
        let rig = claude_rig();
        let (session, mut rec) = rig.start().await;
        rec.turn(&session, &format!("subagent-old 30 {tool}")).await;
        assert_eq!(
            rec.statuses(),
            [SubagentStatus::Running, SubagentStatus::Completed],
            "{tool}"
        );
        session.close().await;
    }
}

#[tokio::test]
async fn a_background_subagent_outlives_the_turn() {
    let rig = claude_rig();
    for (prompt, end) in [
        ("bgsubagent 200", SubagentStatus::Completed),
        ("bgsubagent 20 failed", SubagentStatus::Failed),
    ] {
        let (session, mut rec) = rig.start().await;
        rec.turn(&session, prompt).await;
        rec.wait(|e| {
            matches!(e, DriverEvent::Subagent { status, .. } if *status != SubagentStatus::Running)
        })
        .await;
        assert_eq!(rec.statuses(), [SubagentStatus::Running, end]);
        session.close().await;
    }
}

#[tokio::test]
async fn an_interrupt_leaves_a_running_subagent_to_the_manager() {
    let rig = claude_rig();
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
async fn close_returns_only_once_claude_has_exited() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "linger 700").await;
    assert!(alive(rec.pid()));
    let began = Instant::now();
    tokio::join!(session.close(), session.close());
    assert!(began.elapsed() >= Duration::from_millis(600));
    assert!(!alive(rec.pid()));
    rec.settle(Duration::from_millis(50)).await;
    assert!(
        !rec.events
            .iter()
            .any(|e| matches!(e, DriverEvent::Error { .. }))
    );
}

#[tokio::test]
async fn a_claude_that_will_not_stop_is_terminated_and_then_killed() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "linger 60000 stubborn").await;
    let began = Instant::now();
    session.close().await;
    assert!(began.elapsed() >= Duration::from_millis(7_500));
    assert!(!alive(rec.pid()));
    assert_eq!(log(&rig, "sigterm").len(), 1);
}

#[tokio::test]
async fn dropping_the_session_ends_claude() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "reply hi").await;
    let pid = rec.pid();
    drop(session);
    let deadline = Instant::now() + WAIT;
    while alive(pid) {
        assert!(Instant::now() < deadline, "claude is still there");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn says_why_claude_could_not_start() {
    let rig = claude_rig_with(claude("/nonexistent/claude".to_owned()));
    let (session, mut rec) = rig.start().await;
    assert!(
        rec.fatal()
            .await
            .starts_with("cannot start /nonexistent/claude in ")
    );
    session.close().await;
}

#[tokio::test]
async fn puts_the_exit_code_and_the_end_of_stderr_in_the_fatal_error() {
    let (_dir, rig) = script("echo 'no credentials here' >&2; exit 7");
    let (session, mut rec) = rig.start().await;
    assert_eq!(
        rec.fatal().await,
        "claude exited with code 7: no credentials here"
    );
    session.close().await;
}

#[tokio::test]
async fn a_line_without_end_ends_the_session_instead_of_filling_memory() {
    let (_dir, rig) = script("head -c 40000000 /dev/zero | tr '\\0' x; exec sleep 60");
    let (session, mut rec) = rig.start().await;
    assert_eq!(rec.fatal().await, "claude wrote a line longer than 32 MB");
    assert!(!alive(rec.pid()));
    session.close().await;
}

#[tokio::test]
async fn a_claude_that_neither_reads_nor_writes_blocks_nothing() {
    let (_dir, rig) = script("exec sleep 60");
    let (session, rec) = rig.start().await;
    let big = "x".repeat(4 * 1024 * 1024);
    let calls = async {
        session.prompt(&big).await.unwrap();
        session.interrupt().await.unwrap();
        assert!(
            session
                .respond("none", approval("allow", None))
                .await
                .is_err()
        );
    };
    tokio::time::timeout(Duration::from_secs(2), calls)
        .await
        .unwrap();
    session.close().await;
    drop(rec);
}

#[tokio::test]
async fn carries_lines_of_several_megabytes_both_ways() {
    let rig = claude_rig();
    let (session, mut rec) = rig.start().await;
    let size = 6 * 1024 * 1024;
    let end = rec
        .turn(&session, &format!("big {size} {}", "x".repeat(size)))
        .await;
    let sent = format!("{size} ").len() + size;
    assert_eq!(result_of(&end).len(), format!("{sent}:").len() + size);
    session.close().await;
}

#[tokio::test]
async fn the_session_env_reaches_claude_and_the_service_mark_does_not() {
    let mut rig = claude_rig();
    let seen = rig.path("env.log");
    rig.env.extend(vars(&[
        ("FAKE_ENV_LOG", &seen),
        ("SWITCHBOARD_SESSION", "otter"),
        ("SWITCHBOARD_SERVICE", "1"),
    ]));
    let (session, mut rec) = rig.start().await;
    rec.turn(&session, "reply hi").await;
    let id = rec.session_id().await;
    session.close().await;
    let (session, mut rec) = rig.resume(&id).await;
    rec.turn(&session, "reply again").await;
    session.close().await;
    let log = rig.read("env.log");
    assert_eq!(log.lines().count(), 2);
    for line in log.lines() {
        assert_eq!(line, r#"{"SWITCHBOARD_SESSION":"otter"}"#);
    }
}
