//! What `chat()` of the Rust API returns for each way a run can end.

use super::hook_stages::{Rig, Script};
use crate::config::HooksConfig;
use crate::events::{RunOutcome, StopType};
use crate::test_utils::{MockChatResponse, mock_querymt_tool_call};
use querymt::chat::{ChatOutput, ChatOutputItem, FinishReason};
use std::sync::Arc;

async fn rig(script: Arc<Script<ChatOutput>>) -> Rig {
    Rig::with_delegates(|_| HooksConfig::default(), None, &[], |_| script).await
}

fn say(text: &str) -> ChatOutput {
    MockChatResponse::text_only(text).into()
}

fn stop_type(error: &anyhow::Error) -> Option<StopType> {
    match error.downcast_ref::<RunOutcome>() {
        Some(RunOutcome::Stopped { stop_type, .. }) => Some(*stop_type),
        _ => None,
    }
}

#[tokio::test]
async fn chat_returns_its_own_reply_or_why_there_is_none() {
    // Output-limit recovery sends requests of its own, so the reply goes by the
    // newest prompt in the request and not by its number.
    let rig = rig(Arc::new(|_, messages: &[querymt::chat::ChatMessage]| {
        let request = format!("{messages:?}");
        Ok(if request.contains("prompt-four") {
            say("answer four")
        } else if request.contains("prompt-three") {
            let mut declined = say("Sure, ");
            declined.items.push(ChatOutputItem::refusal("Cyber harm."));
            declined.finish_reason = Some(FinishReason::ContentFilter);
            declined
        } else if request.contains("prompt-two") {
            // Cut off while still reasoning: no reply is stored.
            ChatOutput::from_projections(
                Some("pondering".into()),
                None,
                None,
                None,
                Some(FinishReason::Length),
            )
        } else {
            say("answer one")
        })
    }))
    .await;
    let session = rig.agent.chat_session().await.unwrap();

    assert_eq!(session.chat("prompt-one").await.unwrap(), "answer one");

    let error = session.chat("prompt-two").await.unwrap_err();
    assert_eq!(stop_type(&error), Some(StopType::ModelTokenLimit));

    let error = session.chat("prompt-three").await.unwrap_err();
    assert_eq!(stop_type(&error), Some(StopType::ContentFilter));
    let message = error.to_string();
    assert!(message.contains("Cyber harm."), "{message}");
    assert!(!message.contains("Sure"), "a declined reply is discarded");

    assert_eq!(session.chat("prompt-four").await.unwrap(), "answer four");
    let requests = rig.requests();
    let last = requests.last().unwrap();
    assert!(
        last.contains("prompt-four") && last.contains("prompt-one"),
        "{last}"
    );
    assert!(
        !last.contains("prompt-three"),
        "the declined turn is left out: {last}"
    );
    rig.agent.shutdown().await;
}

#[tokio::test]
async fn chat_keeps_what_a_cut_off_reply_said() {
    let rig = rig(Arc::new(|_, _| {
        let mut broken_off = say("Half an ans");
        broken_off.finish_reason = Some(FinishReason::Other);
        Ok(broken_off)
    }))
    .await;
    let error = rig.agent.chat("one").await.unwrap_err();
    assert_eq!(stop_type(&error), Some(StopType::Other));
    assert!(error.to_string().contains("Half an ans"), "{error}");
    rig.agent.shutdown().await;
}

/// A built-in command starts no model turn; its answer is the reply, also when
/// the command failed.
#[tokio::test]
async fn chat_returns_the_answer_of_a_built_in_command() {
    let rig = rig(Arc::new(|index, _| Ok(say(&format!("answer {index}"))))).await;
    let session = rig.agent.chat_session().await.unwrap();

    let reply = session.chat("/compact").await.unwrap();
    assert_eq!(reply, "Nothing to compact: the conversation is empty");
    assert!(!session.chat("/worktree list").await.unwrap().is_empty());
    let failed = session.chat("/worktree nonsense").await.unwrap();
    assert!(!failed.is_empty());
    assert!(rig.requests().is_empty(), "no model turn");

    session.chat("one").await.unwrap();
    let reply = session.chat("/compact").await.unwrap();
    assert!(reply.starts_with("Compacted the conversation"), "{reply}");
    rig.agent.shutdown().await;
}

/// The delegate's result is stored in the middle of the declined turn. The
/// whole turn is left out of the next request, not only what follows the result.
#[tokio::test]
async fn a_turn_declined_after_a_delegation_is_left_out() {
    let script = |_, messages: &[querymt::chat::ChatMessage]| {
        let request = format!("{messages:?}");
        // The delegate's request holds only its own task.
        Ok(if !request.contains("prompt-one") {
            say("child finished")
        } else if request.contains("prompt-three") {
            say("answer three")
        } else if request.contains("Delegation completed") {
            let mut declined = say("");
            declined.finish_reason = Some(FinishReason::ContentFilter);
            declined
        } else if request.contains("prompt-two") {
            let call = mock_querymt_tool_call(
                "call-1",
                "delegate",
                r#"{"target_agent_id":"coder","objective":"CHILD-TASK"}"#,
            );
            MockChatResponse::with_tools("delegating", vec![call]).into()
        } else {
            say("answer one")
        })
    };
    let rig = Rig::with_delegates(
        |_| HooksConfig::default(),
        None,
        &["coder"],
        |_| -> Arc<Script<ChatOutput>> { Arc::new(script) },
    )
    .await;
    let session = rig.agent.chat_session().await.unwrap();

    assert_eq!(session.chat("prompt-one").await.unwrap(), "answer one");
    let error = session.chat("prompt-two").await.unwrap_err();
    assert_eq!(stop_type(&error), Some(StopType::ContentFilter));
    let requests = rig.requests();
    let declined = requests.last().unwrap();
    assert!(declined.contains("child finished"), "{declined}");

    assert_eq!(session.chat("prompt-three").await.unwrap(), "answer three");
    let requests = rig.requests();
    let last = requests.last().unwrap();
    assert!(last.contains("prompt-one"), "{last}");
    for dropped in ["prompt-two", "CHILD-TASK", "child finished"] {
        assert!(!last.contains(dropped), "{dropped}: {last}");
    }
    rig.agent.shutdown().await;
}

/// Each of two overlapping prompts gets the reply to itself: the second one
/// waits for the first.
#[tokio::test]
async fn overlapping_chats_get_their_own_replies() {
    let rig = rig(Arc::new(|_, messages: &[querymt::chat::ChatMessage]| {
        let last = messages.last().map(|message| format!("{message:?}"));
        let asked = last.unwrap_or_default();
        Ok(say(if asked.contains("prompt-bravo") {
            "reply to bravo"
        } else {
            "reply to alpha"
        }))
    }))
    .await;
    let session = rig.agent.chat_session().await.unwrap();
    for _ in 0..5 {
        let (alpha, bravo) =
            tokio::join!(session.chat("prompt-alpha"), session.chat("prompt-bravo"));
        assert_eq!(alpha.unwrap(), "reply to alpha");
        assert_eq!(bravo.unwrap(), "reply to bravo");
    }
    rig.agent.shutdown().await;
}
