//! Host glue for native repository-knowledge delivery.
//!
//! Resolves the session's effective checkout through the host registry and runs
//! the in-process adapters from
//! [`crate::knowledge::repository::adapters`]. Everything here is additive and
//! fail-open: a disabled stage, an unbound checkout, a blocking-task failure or
//! any selector error yields no contribution and never an error for the turn or
//! the tool call.

use crate::agent::agent_config::KernelContext;
use crate::agent::execution::turn::{Turn, TurnEnv};
use crate::extension::SessionToolsCx;
use crate::extension::hook_stages::{UserPromptSubmitRequest, UserPromptSubmitResult};
use querymt_agent_core::HookContextContribution;
use querymt_agent_core::stage::StageError;
use serde_json::Value;

use querymt_agent_knowledge::delivery::{DELIVERY_TIMEOUT, run_bounded};
use querymt_agent_knowledge::policy::GET_TOOL;

/// Whether cards may name `repo_knowledge_get`: the tool is registered for
/// this agent and allowed by the session's tool policy. Otherwise cards keep
/// navigable relative citations without suggesting an unavailable call.
fn fetch_available(config: &KernelContext, tool_config: &crate::agent::core::ToolConfig) -> bool {
    config.tool_registry.find(GET_TOOL).is_some()
        && tool_config.allows(crate::config::ToolRef::builtin(GET_TOOL))
}

/// Rebuild the turn budget's duplicate-suppression state from persisted card
/// provenance: cards still in the effective history (after the last
/// compaction) count as represented, and the compaction epoch is the number of
/// compactions so far. Nothing here depends on a diagnostics cache, so losing
/// one never causes reinjection. A history failure leaves the state as it was.
pub(crate) async fn restore_state(config: &KernelContext, env: &TurnEnv, turn: &mut Turn) {
    restore_state_of(config, &env.session_id, turn).await;
}

/// [`restore_state`] for a caller that has the session's id and no
/// [`TurnEnv`] yet.
async fn restore_state_of(config: &KernelContext, session_id: &str, turn: &mut Turn) {
    use querymt_agent_core::model::MessagePart;
    let Some(delivery) = config.repository_delivery() else {
        return;
    };
    if !delivery.any_enabled() {
        return;
    }
    // History is read once per budget lifetime. Cards admitted afterwards are
    // tracked by the budget itself; compaction resets the budget, which
    // makes the next call rebuild it from the surviving history.
    if turn
        .delivery_budget
        .as_ref()
        .is_some_and(|budget| budget.is_restored())
    {
        return;
    }
    let Ok(Ok(history)) =
        tokio::time::timeout(DELIVERY_TIMEOUT, turn.state.store.get_history(session_id)).await
    else {
        return;
    };
    let epoch = history
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter(|p| matches!(p, MessagePart::CompactionRequest { .. }))
        .count() as u64;
    let effective = crate::session::compaction::filter_to_effective_history(history);
    let contents: Vec<&str> = effective
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            // Only native cards count as represented: a foreign hook that
            // imitates a card marker must not suppress real cards.
            MessagePart::HookContext {
                handler_id,
                content,
                ..
            } if crate::knowledge::repository::budget::is_native_handler(handler_id) => {
                Some(content.as_str())
            }
            _ => None,
        })
        .collect();
    turn.delivery_budget
        .get_or_insert_with(|| crate::knowledge::repository::budget::DeliveryBudget::new(delivery))
        .restore(contents, epoch);
}

/// Charge native contributions against the turn's shared budget, in the given
/// order. Contributions that do not fit are dropped whole (and so never count
/// as delivered); foreign hook context passes through untouched.
pub(crate) fn allocate(
    config: &KernelContext,
    turn: &mut Turn,
    contributions: Vec<HookContextContribution>,
) -> Vec<HookContextContribution> {
    let (Some(registry), Some(delivery)) =
        (config.repository_knowledge(), config.repository_delivery())
    else {
        return contributions;
    };
    let budget = turn
        .delivery_budget
        .get_or_insert_with(|| crate::knowledge::repository::budget::DeliveryBudget::new(delivery));
    // Counts matched/delivered/suppressed per stage; no card text is kept.
    crate::knowledge::repository::diagnostics::allocate_recorded(
        budget,
        registry.diagnostics(),
        contributions,
    )
}

/// Raises `UserPromptSubmit` for a prompt of a turn, with the turn's view of
/// its session, and charges what the handlers returned to the turn's budget.
///
/// The kernel admits what the extension selects: it restores the budget
/// before the raise (a prompt that is going to get orientation cards), and
/// charges every contribution after it, in the order the raise returned them,
/// so orientation is charged first, ahead of any index card of the turn. A
/// blocked prompt is returned as it is.
///
/// # Errors
///
/// The error of a `Decide` handler.
pub async fn raise_prompt_submit(
    config: &KernelContext,
    runtime: &crate::agent::core::SessionRuntime,
    tool_config: &crate::agent::core::ToolConfig,
    turn: &mut Turn,
    request: UserPromptSubmitRequest,
) -> Result<UserPromptSubmitResult, StageError> {
    if config.repository_knowledge().is_some()
        && config
            .repository_delivery()
            .is_some_and(|delivery| delivery.orientation)
    {
        restore_state_of(config, &request.session_id, turn).await;
    }
    let session_id = request.session_id.clone();
    let cx = SessionToolsCx::of_runtime(config, runtime, &session_id, Some(tool_config));
    let mut out = config.raise_with(&cx, request).await?;
    if !out.should_block {
        let selected = std::mem::take(&mut out.context_contributions);
        out.context_contributions = allocate(config, turn, selected);
    }
    Ok(out)
}

/// Drops from `added` a native card whose mark is already in `attached`,
/// whatever the handler id of the attached one: a pre-tool hook that
/// attached a card to a call keeps the call from getting it a second time.
pub(crate) fn drop_attached_cards(
    added: &mut Vec<HookContextContribution>,
    attached: &[HookContextContribution],
) {
    use crate::knowledge::repository::adapters::parse_mark;
    added.retain(|card| {
        if !crate::knowledge::repository::budget::is_native_handler(&card.handler_id) {
            return true;
        }
        let Some(mark) = parse_mark(&card.content) else {
            return true;
        };
        !attached
            .iter()
            .filter_map(|other| parse_mark(&other.content))
            .any(|other| other.key() == mark.key())
    });
}

/// Most recently indexed files re-evaluated after a compaction.
const RECENT_PATHS: usize = 3;

/// Cards to re-establish after a compaction, already charged to the new
/// epoch's budget. Call after the compaction boundary is stored: the
/// effective history then holds exactly what survived, so a retained card is
/// never duplicated and dropped ones are re-selected from current sources
/// (never from their old text). `before` is the pre-compaction effective
/// history, used only to find the active task and recently indexed paths.
pub(crate) async fn post_compaction_contexts(
    config: &KernelContext,
    env: &TurnEnv,
    turn: &mut Turn,
    before: &[querymt_agent_core::model::AgentMessage],
) -> Vec<HookContextContribution> {
    use querymt_agent_core::model::MessagePart;
    let (Some(registry), Some(delivery)) =
        (config.repository_knowledge(), config.repository_delivery())
    else {
        return Vec::new();
    };
    if !delivery.any_enabled() {
        return Vec::new();
    }
    let prompt = before
        .iter()
        .rev()
        .filter(|m| m.role == querymt::chat::ChatRole::User)
        .flat_map(|m| m.parts.iter())
        .find_map(|part| match part {
            MessagePart::Prompt { blocks } => {
                let text = crate::agent::utils::format_prompt_user_text_only(blocks);
                (!text.trim().is_empty()).then_some(text)
            }
            _ => None,
        });
    let mut recent_args: Vec<Value> = Vec::new();
    if delivery.index_context {
        // Only calls that the live stage itself enriched are re-evaluated:
        // their persisted index-context cards name the call. That keeps the
        // built-in-only and not-suppressed eligibility decided at delivery
        // time, which raw tool results cannot show (a foreign `index` tool,
        // or a result a hook redacted, never received a card).
        let enriched_calls: std::collections::BTreeSet<&str> = before
            .iter()
            .flat_map(|m| m.parts.iter())
            .filter_map(|part| match part {
                MessagePart::HookContext {
                    handler_id,
                    tool_use_id: Some(tool_use_id),
                    ..
                } if handler_id
                    == crate::knowledge::repository::adapters::INDEX_CONTEXT_HANDLER_ID =>
                {
                    Some(tool_use_id.as_str())
                }
                _ => None,
            })
            .collect();
        for part in before.iter().rev().flat_map(|m| m.parts.iter().rev()) {
            if let MessagePart::ToolResult {
                call_id,
                tool_name: Some(name),
                tool_arguments: Some(arguments),
                is_error: false,
                ..
            } = part
                && name == crate::knowledge::repository::adapters::INDEX_TOOL_NAME
                && enriched_calls.contains(call_id.as_str())
                && let Ok(args) = serde_json::from_str::<Value>(arguments)
            {
                recent_args.push(args);
                if recent_args.len() >= RECENT_PATHS * 2 {
                    break;
                }
            }
        }
    }
    // The new epoch starts with an empty allowance and the surviving history.
    turn.delivery_budget = None;
    restore_state(config, env, turn).await;
    let surviving: Vec<HookContextContribution> =
        match turn.state.store.get_history(&env.session_id).await {
            Ok(history) => crate::session::compaction::filter_to_effective_history(history)
                .iter()
                .flat_map(|m| m.parts.iter())
                .filter_map(|p| match p {
                    MessagePart::HookContext {
                        event_name,
                        handler_id,
                        tool_use_id,
                        content,
                    } => Some(HookContextContribution {
                        event_name: event_name.clone(),
                        handler_id: handler_id.clone(),
                        tool_use_id: tool_use_id.clone(),
                        content: content.clone(),
                    }),
                    _ => None,
                })
                .collect(),
            Err(_) => Vec::new(),
        };

    let orientation = delivery.orientation;
    let index = delivery.index_context;
    let max_cards = delivery.effective_max_cards();
    let fetch = fetch_available(config, &env.tool_config);
    let cwd = env.cwd().map(|path| path.to_path_buf());
    let deadline = tokio::time::Instant::now() + DELIVERY_TIMEOUT;
    let until = deadline.into_std();
    let selected = run_bounded(deadline, move || {
        let service = registry.service_for(cwd.as_deref()).ok()?;
        if !service.wait_until_idle(until) {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        if orientation && let Some(prompt) = prompt.as_deref() {
            out.extend(
                crate::knowledge::repository::adapters::recent_task_contributions(
                    &service, prompt, max_cards, fetch, &surviving,
                ),
            );
        }
        if index {
            let mut existing = surviving.clone();
            existing.extend(out.iter().cloned());
            out.extend(
                crate::knowledge::repository::adapters::recent_path_contributions(
                    &service,
                    &recent_args,
                    cwd.as_deref(),
                    max_cards,
                    fetch,
                    &existing,
                ),
            );
        }
        Some(out)
    })
    .await;
    allocate(config, turn, selected)
}
