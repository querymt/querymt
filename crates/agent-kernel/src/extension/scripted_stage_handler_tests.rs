//! The test of the scripted stage handler (`scripted_stage_tests.rs`), kept
//! out of that module because a module exported under `test-support` holds no
//! test.

use super::StageCx;
use super::hook_stages::{StopRequest, StopResult};
use super::scripted_stage_tests::{Scripted, table};

fn stop() -> StopRequest {
    StopRequest {
        session_id: "s".into(),
        turn_id: "t".into(),
        cwd: None,
        model: "m".into(),
        permission_mode: "default".into(),
        stop_reason: "end_turn".into(),
        last_assistant_message: String::new(),
    }
}

#[tokio::test]
async fn the_handler_records_the_request_and_answers_what_was_scripted() {
    let handler = Scripted::<StopRequest>::with(|| StopResult {
        should_continue: true,
        block_reason: Some("go on".into()),
        ..Default::default()
    });
    let table = table(|b| {
        b.handler::<StopRequest>(handler.clone());
    });
    let cx = StageCx::of_table(table.clone());
    let outcome = table.raise(&cx, &stop()).await.unwrap();
    assert!(outcome.should_continue);
    assert_eq!(outcome.block_reason.as_deref(), Some("go on"));
    assert_eq!(handler.seen().len(), 1);
    assert_eq!(handler.seen()[0].session_id, "s");
}
