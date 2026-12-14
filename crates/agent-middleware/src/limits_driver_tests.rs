//! The limits driver through the kernel's step hooks (moved with `LimitsMiddleware` from
//! the kernel's `middleware/driver_tests.rs`, task 8.8).

use crate::{LimitsConfig, LimitsMiddleware};
use querymt_agent_core::events::StopType;
use querymt_agent_runtime::agent::execution::{Stage, Step};
use querymt_agent_runtime::middleware::Stop;
use querymt_agent_runtime::test_utils::HookRig;

/// One step of `middleware` over the run `rig` holds, as the loop would take it.
async fn step(middleware: &LimitsMiddleware, mut rig: HookRig) -> Step {
    let mut stack = HookRig::stack_of(middleware.clone());
    rig.step_start(&mut stack).await.unwrap()
}

#[tokio::test]
async fn test_max_steps_at_limit_stops() {
    let middleware = LimitsMiddleware::new(LimitsConfig::default().max_steps(5));

    let result = step(&middleware, HookRig::at_step("sess-1", 5)).await;

    assert!(matches!(
        result,
        Step::Continue(Stage::Stopping(Stop {
            stop_type: StopType::StepLimit,
            ..
        }))
    ));
}

#[tokio::test]
async fn test_max_steps_below_limit_continues() {
    let middleware = LimitsMiddleware::new(LimitsConfig::default().max_steps(5));

    let result = step(&middleware, HookRig::at_step("sess-1", 3)).await;

    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
}

#[tokio::test]
async fn test_turn_limit_middleware() {
    let middleware = LimitsMiddleware::new(LimitsConfig::default().max_turns(3));

    // With 2 user messages, should continue (2 < 3)
    let result = step(&middleware, HookRig::with_user_messages("sess-1", 2)).await;
    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));

    // With 3 user messages, should stop (3 >= 3)
    let result = step(&middleware, HookRig::with_user_messages("sess-1", 3)).await;
    assert!(matches!(result, Step::Continue(Stage::Stopping(_))));
}

fn budget_rig(budget_cost_usd: f64) -> HookRig {
    let mut rig = HookRig::at_step("sess-1", 1);
    // Token counters are irrelevant to the check: only recorded cycle
    // charges count.
    rig.stats.total_input_tokens = 1_000_000_000;
    rig.stats.total_output_tokens = 1_000_000_000;
    rig.stats.budget_cost_usd = budget_cost_usd;
    rig
}

fn is_price_stop(state: &Step) -> bool {
    matches!(
        state,
        Step::Continue(Stage::Stopping(Stop {
            stop_type: StopType::PriceLimit,
            ..
        }))
    )
}

#[tokio::test]
async fn test_price_limit_over_budget() {
    let middleware =
        LimitsMiddleware::new(LimitsConfig::with_manual_pricing(3.0, 15.0).max_price_usd(0.10));
    assert!(is_price_stop(&step(&middleware, budget_rig(0.25)).await));
}

#[tokio::test]
async fn test_price_limit_stops_exactly_at_the_cap() {
    let middleware =
        LimitsMiddleware::new(LimitsConfig::with_manual_pricing(3.0, 15.0).max_price_usd(0.10));
    assert!(is_price_stop(&step(&middleware, budget_rig(0.10)).await));
}

#[tokio::test]
async fn test_price_limit_under_budget() {
    let middleware =
        LimitsMiddleware::new(LimitsConfig::with_manual_pricing(3.0, 15.0).max_price_usd(1.0));
    let result = step(&middleware, budget_rig(0.05)).await;
    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
}

#[tokio::test]
async fn test_new_cycle_with_zero_cycle_spend_is_not_exhausted() {
    // Prior-cycle spend never reaches the stats of a new cycle.
    let middleware =
        LimitsMiddleware::new(LimitsConfig::with_manual_pricing(3.0, 15.0).max_price_usd(0.10));
    let result = step(&middleware, budget_rig(0.0)).await;
    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
}

#[tokio::test]
async fn test_limits_middleware_enforces_the_same_cycle_budget() {
    let middleware = LimitsMiddleware::new(LimitsConfig::default().max_price_usd(0.10));
    assert!(is_price_stop(&step(&middleware, budget_rig(0.10)).await));
    let result = step(&middleware, budget_rig(0.09)).await;
    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
}

#[tokio::test]
async fn test_price_limit_without_known_spend_passes_through() {
    // No recorded charge (for example an all-unpriced cycle): nothing to stop on.
    let middleware = LimitsMiddleware::new(LimitsConfig::default().max_price_usd(0.10));
    let result = step(&middleware, budget_rig(0.0)).await;
    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));
}

#[tokio::test]
async fn test_limits_middleware_combined() {
    let config = LimitsConfig::with_manual_pricing(3.0, 15.0)
        .max_steps(10)
        .max_turns(5)
        .max_price_usd(1.0);
    let middleware = LimitsMiddleware::new(config);

    let result = step(&middleware, HookRig::at_step("sess-1", 2)).await;
    assert!(matches!(result, Step::Continue(Stage::BeforeRequest)));

    let result = step(&middleware, HookRig::at_step("sess-1", 10)).await;
    assert!(matches!(result, Step::Continue(Stage::Stopping(_))));
}
