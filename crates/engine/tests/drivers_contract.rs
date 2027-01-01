//! What every driver does, against a fake agent that understands the same prompt script
//! (`reply`, `count`, `ask`, `approve`, `slow`, `crash`).

mod drivers_support;

use drivers_support::*;
use switchboard::drivers::{DriverEvent, ToolStatus};
use switchboard::types::{Answer, ApprovalKind, Choice, PendingRequest, StopReason};

async fn replies_and_reports_a_resumable_session_id(rig: Rig) {
    let (session, mut rec) = rig.start().await;
    let end = rec.turn(&session, "reply hello").await;
    assert!(matches!(
        end,
        DriverEvent::TurnEnd {
            stop_reason: StopReason::EndTurn,
            ..
        }
    ));
    assert_eq!(result_of(&end), "hello");
    let at = |m: fn(&DriverEvent) -> bool| rec.events.iter().position(m);
    assert!(
        at(|e| matches!(e, DriverEvent::Process { .. })) == Some(0),
        "{:?}",
        rec.events
    );
    assert!(
        at(|e| matches!(e, DriverEvent::Text { text } if text.contains("hello"))) < at(is_turn_end)
    );
    let session_at = at(|e| matches!(e, DriverEvent::Session { .. }));
    assert!(session_at.is_some() && session_at < at(is_turn_end));
    session.close().await;
}

async fn keeps_context_across_turns(rig: Rig) {
    let (session, mut rec) = rig.start().await;
    assert_eq!(result_of(&rec.turn(&session, "count").await), "turn 1");
    assert_eq!(result_of(&rec.turn(&session, "count").await), "turn 2");
    session.close().await;
}

async fn surfaces_a_question_and_continues_with_the_answer(rig: Rig) {
    let (session, mut rec) = rig.start().await;
    session
        .prompt("ask which colour? | red | blue")
        .await
        .unwrap();
    let PendingRequest::Question { id, questions } = rec.request().await else {
        panic!("not a question");
    };
    assert_eq!(questions[0].question, "which colour?");
    let labels: Vec<_> = questions[0]
        .options
        .iter()
        .map(|o| o.label.as_str())
        .collect();
    assert_eq!(labels, ["red", "blue"]);
    let answer = Answer::Question {
        answers: [("which colour?".to_owned(), Choice::One("blue".to_owned()))].into(),
        note: None,
    };
    session.respond(&id, answer).await.unwrap();
    assert_eq!(result_of(&rec.wait(is_turn_end).await), "answered: blue");
    session.close().await;
}

async fn honours_an_approval(rig: Rig, wanted: ApprovalKind, expected: &str) {
    let (session, mut rec) = rig.start().await;
    session.prompt("approve deploy").await.unwrap();
    let PendingRequest::Approval {
        id, tool, options, ..
    } = rec.request().await
    else {
        panic!("not an approval");
    };
    assert!(tool.contains("deploy"), "{tool}");
    let option = options.iter().find(|o| o.kind == wanted).unwrap();
    let answer = Answer::Approval {
        option_id: option.id.clone(),
        message: None,
    };
    session.respond(&id, answer).await.unwrap();
    assert_eq!(result_of(&rec.wait(is_turn_end).await), expected);
    session.close().await;
}

async fn interrupts_a_running_turn(rig: Rig) {
    let (session, mut rec) = rig.start().await;
    session.prompt("slow 60000").await.unwrap();
    rec.wait(|e| {
        matches!(
            e,
            DriverEvent::Tool {
                status: ToolStatus::Running,
                ..
            }
        )
    })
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
    session.close().await;
}

async fn resumes_a_closed_conversation(rig: Rig) {
    let (first, mut rec) = rig.start().await;
    assert_eq!(result_of(&rec.turn(&first, "count").await), "turn 1");
    let id = rec.session_id().await;
    first.close().await;
    assert!(!alive(rec.pid()));
    assert!(first.prompt("count").await.is_err());
    let (second, mut again) = rig.resume(&id).await;
    assert_eq!(result_of(&again.turn(&second, "count").await), "turn 2");
    second.close().await;
}

async fn reports_a_crash_as_a_fatal_error(rig: Rig) {
    let (session, mut rec) = rig.start().await;
    session.prompt("crash").await.unwrap();
    rec.fatal().await;
    session.close().await;
}

macro_rules! contract {
    ($module:ident, $rig:expr) => {
        mod $module {
            use super::*;

            #[tokio::test]
            async fn replies_and_reports_a_resumable_session_id() {
                super::replies_and_reports_a_resumable_session_id($rig).await;
            }
            #[tokio::test]
            async fn keeps_context_across_turns() {
                super::keeps_context_across_turns($rig).await;
            }
            #[tokio::test]
            async fn surfaces_a_question_and_continues_with_the_answer() {
                super::surfaces_a_question_and_continues_with_the_answer($rig).await;
            }
            #[tokio::test]
            async fn honours_allow_once() {
                honours_an_approval($rig, ApprovalKind::AllowOnce, "approved deploy").await;
            }
            #[tokio::test]
            async fn honours_reject_once() {
                honours_an_approval($rig, ApprovalKind::RejectOnce, "denied deploy").await;
            }
            #[tokio::test]
            async fn interrupts_a_running_turn() {
                super::interrupts_a_running_turn($rig).await;
            }
            #[tokio::test]
            async fn resumes_a_closed_conversation() {
                super::resumes_a_closed_conversation($rig).await;
            }
            #[tokio::test]
            async fn reports_a_crash_as_a_fatal_error() {
                super::reports_a_crash_as_a_fatal_error($rig).await;
            }
        }
    };
}

contract!(claude_code, claude_rig());
contract!(acp_with_resume, acp_rig("resume"));
contract!(acp_with_load, acp_rig("load"));
