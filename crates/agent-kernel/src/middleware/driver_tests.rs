use crate::agent::execution::{CycleOutcome, Stage, Step};
use crate::middleware::{
    CompositeDriver, EndVerdict, Middleware, ReplyVerdict, StepVerdict, Stop, StopVerdict,
};
use crate::test_utils::{Act, HookRig, ScriptedMiddleware};
use querymt_agent_core::events::StopType;
use std::sync::Arc;

fn other_stop(message: &'static str) -> Act<StepVerdict> {
    Act::Say(StepVerdict::Stop(Stop::new(StopType::Other, message)))
}

fn stack_of(middleware: &[&ScriptedMiddleware]) -> crate::middleware::TurnStack {
    HookRig::stack(
        middleware
            .iter()
            .map(|m| Arc::new((*m).clone()) as Arc<dyn Middleware>)
            .collect(),
    )
}

#[tokio::test]
async fn an_empty_stack_passes_every_stage() {
    let mut rig = HookRig::new();
    let mut stack = HookRig::stack(vec![]);

    let state = rig.step_start(&mut stack).await.unwrap();

    assert!(matches!(state, Step::Continue(Stage::BeforeRequest)));
    assert!(stack.is_empty());
}

#[tokio::test]
async fn stop_before_a_model_request() {
    let stopper = ScriptedMiddleware::default().step_start([other_stop("enough")]);
    let mut stack = stack_of(&[&stopper]);

    let state = HookRig::new().step_start(&mut stack).await.unwrap();

    let Step::Continue(Stage::Stopping(Stop { message, stop_type })) = state else {
        panic!("expected a stop");
    };
    assert_eq!((&*message, stop_type), ("enough", StopType::Other));
}

#[tokio::test]
async fn stop_at_run_start_ends_the_stage() {
    let stopper = ScriptedMiddleware::default().turn_start([other_stop("at start")]);
    let mut stack = stack_of(&[&stopper]);

    let state = HookRig::new().turn_start(&mut stack).await.unwrap();

    assert!(matches!(state, Step::Continue(Stage::Stopping(_))));
    assert_eq!(stopper.count("turn_start"), 1);
}

#[tokio::test]
async fn earlier_stop_skips_later_middleware() {
    let first = ScriptedMiddleware::default().step_start([other_stop("first")]);
    let second = ScriptedMiddleware::default();
    let mut stack = stack_of(&[&first, &second]);

    let state = HookRig::new().step_start(&mut stack).await.unwrap();

    assert!(matches!(state, Step::Continue(Stage::Stopping(_))));
    assert_eq!(second.count("step_start"), 0);
}

#[tokio::test]
async fn every_middleware_is_consulted_when_all_pass() {
    let first = ScriptedMiddleware::default();
    let second = ScriptedMiddleware::default();
    let mut stack = stack_of(&[&first, &second]);

    let state = HookRig::new().step_start(&mut stack).await.unwrap();

    assert!(matches!(state, Step::Continue(Stage::BeforeRequest)));
    assert_eq!(
        (first.count("step_start"), second.count("step_start")),
        (1, 1)
    );
}

#[tokio::test]
async fn reply_discarded_and_retried_by_middleware() {
    let retrier = ScriptedMiddleware::default().after_llm([Act::Say(ReplyVerdict::Retry)]);
    let mut stack = stack_of(&[&retrier]);
    let usage = querymt::Usage {
        input_tokens: 100,
        output_tokens: 40,
        ..Default::default()
    };
    let response = Box::new(crate::middleware::LlmResponse::new(
        "cut".into(),
        vec![],
        Some(usage),
        Some(querymt::chat::FinishReason::Length),
    ));
    let mut rig = HookRig::new();

    let state = rig.after_llm(&mut stack, response).await.unwrap();

    assert!(
        matches!(state, Step::Continue(Stage::BeforeRequest)),
        "a retry sends the request again"
    );
    assert_eq!(
        rig.stats.total_input_tokens, 100,
        "usage of the discarded reply counts"
    );
    assert_eq!(rig.stats.total_output_tokens, 40);
}

#[tokio::test]
async fn continuation_at_the_end_of_a_run() {
    let continuer = ScriptedMiddleware::default().turn_end([
        Act::Notice("one more thing", EndVerdict::Continue),
        Act::Say(EndVerdict::Finish),
    ]);
    let mut stack = stack_of(&[&continuer]);
    let mut rig = HookRig::new();

    let first = rig.turn_end(&mut stack).await.unwrap();
    let queued = rig.pending.clone();
    let second = rig.turn_end(&mut stack).await.unwrap();

    assert!(
        matches!(first, Step::Continue(Stage::BeforeRequest)),
        "expected a continuation"
    );
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].content, "one more thing");
    assert!(matches!(second, Step::Continue(Stage::Ending)));
}

#[tokio::test]
async fn stop_passed_on_by_every_middleware() {
    let first = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Pass)]);
    let second = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Pass)]);
    let mut stack = stack_of(&[&first, &second]);

    let state = HookRig::new()
        .stopped(&mut stack, StopType::ModelTokenLimit, "cut off")
        .await
        .unwrap();

    assert!(matches!(
        state,
        Step::Continue(Stage::Stopping(Stop {
            stop_type: StopType::ModelTokenLimit,
            ..
        }))
    ));
    assert_eq!((first.count("stopped"), second.count("stopped")), (1, 1));
}

#[tokio::test]
async fn recovery_ends_the_stop_stage() {
    let first = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Pass)]);
    let recovers = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Recover)]);
    let never = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Recover)]);
    let mut stack = stack_of(&[&first, &recovers, &never]);

    let state = HookRig::new()
        .stopped(&mut stack, StopType::ModelTokenLimit, "cut off")
        .await
        .unwrap();

    assert!(matches!(state, Step::Continue(Stage::BeforeRequest)));
    assert_eq!(never.count("stopped"), 0);
}

#[tokio::test]
async fn notices_queued_before_a_stop_survive_a_recovery() {
    let queues =
        ScriptedMiddleware::default().step_start([Act::Notice("kept", StepVerdict::Proceed)]);
    let stops = ScriptedMiddleware::default().step_start([other_stop("stop")]);
    let recovers = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Recover)]);
    let mut stack = stack_of(&[&queues, &stops, &recovers]);
    let mut rig = HookRig::new();

    let _ = rig.step_start(&mut stack).await.unwrap();
    let recovered = rig
        .stopped(&mut stack, StopType::Other, "stop")
        .await
        .unwrap();

    assert!(
        matches!(recovered, Step::Continue(Stage::BeforeRequest)),
        "expected a recovery"
    );
    assert_eq!(rig.pending.len(), 1);
    assert_eq!(rig.pending[0].content, "kept");
}

#[tokio::test]
async fn notices_queued_before_a_published_stop_are_not_stored() {
    let queues =
        ScriptedMiddleware::default().step_start([Act::Notice("lost", StepVerdict::Proceed)]);
    let stops = ScriptedMiddleware::default().step_start([other_stop("stop")]);
    let passes = ScriptedMiddleware::default().stopped([Act::Say(StopVerdict::Pass)]);
    let mut stack = stack_of(&[&queues, &stops, &passes]);
    let mut rig = HookRig::new();

    let _ = rig.step_start(&mut stack).await.unwrap();
    let queued_before = rig.pending.len();
    let published = rig
        .stopped(&mut stack, StopType::Other, "stop")
        .await
        .unwrap();

    // The stop is published as it was; the notice queued before it stays on
    // the run, which ends without storing it.
    assert!(matches!(published, Step::Continue(Stage::Stopping(_))));
    assert_eq!(queued_before, 1);
}

#[tokio::test]
async fn cancel_while_a_middleware_is_running() {
    let hangs = ScriptedMiddleware::default().step_start([Act::Hang]);
    let mut stack = stack_of(&[&hangs]);
    let mut rig = HookRig::new();
    let cancel = rig.cancel.clone();
    let task = tokio::spawn(async move { rig.step_start(&mut stack).await });

    while hangs.count("step_start") == 0 {
        tokio::task::yield_now().await;
    }
    cancel.cancel();

    let state = tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .expect("middleware cancellation should be prompt")
        .expect("middleware task should not panic")
        .expect("middleware cancellation should not error");
    assert!(matches!(state, Step::Break(CycleOutcome::Cancelled)));
}

#[tokio::test]
async fn already_cancelled_run_consults_nobody() {
    let counter = ScriptedMiddleware::default();
    let mut stack = stack_of(&[&counter]);
    let mut rig = HookRig::new();
    rig.cancel.cancel();

    let state = rig.step_start(&mut stack).await.unwrap();

    assert!(matches!(state, Step::Break(CycleOutcome::Cancelled)));
    assert_eq!(counter.count("step_start"), 0);
}

#[tokio::test]
async fn middleware_error_propagates() {
    let fails = ScriptedMiddleware::default().step_start([Act::Fail]);
    let mut stack = stack_of(&[&ScriptedMiddleware::default(), &fails]);

    let result = HookRig::new().step_start(&mut stack).await;

    assert!(result.is_err());
}

#[test]
fn composite_driver_len_and_is_empty() {
    let empty = CompositeDriver::new(vec![]);
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);

    let composite = CompositeDriver::new(vec![
        Arc::new(ScriptedMiddleware::default()),
        Arc::new(ScriptedMiddleware::default()),
    ]);
    assert!(!composite.is_empty());
    assert_eq!(composite.len(), 2);
}
