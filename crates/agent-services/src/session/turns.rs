//! Run-based turn boundaries, shared by remote chunk transfer and windowed
//! session loads.
//!
//! A turn is one agent run. It starts at the run's `RunStarted` event and
//! continues, including any queued-input, prompt-block and steering
//! `PromptReceived` events, until the next `RunStarted`. History written
//! before run events existed (no `RunStarted` seen yet) falls back to prompt
//! events: a turn starts at a `UserPromptBlock` / `PromptReceived` that does
//! not directly follow another prompt event.

use querymt_agent_core::events::{AgentEventKind, DurableEvent};
use querymt_agent_core::session::{
    error::SessionResult, projection::EventJournal, reference::TurnPreview,
};

/// Read the compact status and completed turn without attaching to a session.
pub async fn session_glance(
    store: &dyn querymt_agent_core::session::store::SessionStore,
    views: Option<&dyn querymt_agent_core::session::projection::ViewStore>,
    journal: &dyn EventJournal,
    id: &str,
) -> querymt_agent_core::session::reference::SessionGlance {
    use querymt_agent_core::session::reference::{
        GlanceLifecycle, GlanceStatus, GlanceTasks, SessionGlance,
    };
    let lifecycle = store
        .get_session_lifecycle(id)
        .await
        .ok()
        .map(|state| GlanceLifecycle {
            archived: state.archived,
            resolved: state.resolved,
        });
    let pinned = if store.supports_session_pins() {
        store
            .get_session_pins(&[id.to_owned()])
            .await
            .ok()
            .and_then(|mut pins| pins.remove(id))
            .map(|pin| pin.pinned)
    } else {
        None
    };
    let plans = match views {
        Some(views) => views.get_session_todo_plans(&[id.to_owned()]).await.ok(),
        None => None,
    };
    let tasks = plans.map(|mut plans| {
        let mut tasks = GlanceTasks::default();
        for entry in plans.remove(id).into_iter().flatten() {
            use querymt_agent_core::protocol::PlanEntryStatus;
            tasks.total = tasks.total.saturating_add(1);
            match entry.status {
                PlanEntryStatus::Completed => tasks.done = tasks.done.saturating_add(1),
                PlanEntryStatus::InProgress => tasks.active = tasks.active.saturating_add(1),
                _ => {}
            }
        }
        tasks
    });
    SessionGlance {
        status: GlanceStatus {
            lifecycle,
            pinned,
            tasks,
        },
        last_turn: last_turn_preview(journal, id).await.ok().flatten(),
    }
}

/// Read an excerpt without opening a session or replaying its history.
pub async fn last_turn_preview(
    journal: &dyn EventJournal,
    id: &str,
) -> SessionResult<Option<TurnPreview>> {
    let epoch = journal.history_epoch(id).await?;
    let Some((events, undo)) = journal.preview_tail(id).await? else {
        return Ok(None);
    };
    let preview = project_preview(&events, undo.as_deref());
    if journal.history_epoch(id).await? != epoch {
        return Ok(None);
    }
    Ok(preview)
}

fn project_preview(events: &[DurableEvent], undo: Option<&str>) -> Option<TurnPreview> {
    use AgentEventKind::*;
    let starts = turn_start_indices(events.iter().map(|event| &event.kind));
    let mut end = events.len();
    let mut found_frontier = undo.is_none();
    for &start in starts.iter().rev() {
        let run = &events[start..end];
        end = start;
        let RunStarted { run_id, .. } = &run.first()?.kind else {
            continue;
        };
        if !found_frontier {
            found_frontier = run.iter().any(|e| match &e.kind {
                PromptReceived { message_id, .. } | AssistantMessageStored { message_id, .. } => {
                    message_id.as_deref() == undo
                }
                _ => false,
            });
            // Undo hides the target turn itself as well as everything after it.
            continue;
        }
        let Some(completed) = run
            .iter()
            .find(|e| matches!(&e.kind, RunCompleted { run_id: id, .. } if id == run_id))
        else {
            continue;
        };
        if !matches!(&completed.kind, RunCompleted { outcome, .. } if outcome == "completed") {
            continue;
        }
        let mut prompt = None;
        let mut reply = None;
        for event in run
            .iter()
            .take_while(|e| e.stream_seq != completed.stream_seq)
        {
            match &event.kind {
                PromptReceived { content, .. } => {
                    prompt.get_or_insert(content.as_str());
                }
                AssistantMessageStored { content, .. } => reply = Some(content.as_str()),
                ToolCallStart { .. } => reply = None,
                _ => {}
            }
        }
        if prompt.is_none() && reply.is_none() {
            continue;
        }
        let prompt_excerpt = prompt.and_then(|s| excerpt(s, 140));
        let reply_excerpt = reply.and_then(|s| excerpt(s, 280));
        if prompt_excerpt.is_none() && reply_excerpt.is_none() {
            return None;
        }
        let completed_at = time::OffsetDateTime::from_unix_timestamp(completed.timestamp)
            .ok()?
            .format(&time::format_description::well_known::Rfc3339)
            .ok()?;
        return Some(TurnPreview {
            completed_at,
            prompt_excerpt,
            reply_excerpt,
        });
    }
    None
}

fn excerpt(text: &str, max: usize) -> Option<String> {
    let mut chars = text
        .split_whitespace()
        .enumerate()
        .flat_map(|(i, word)| (i != 0).then_some(' ').into_iter().chain(word.chars()));
    let mut excerpt: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        let available = max.checked_sub(1)?;
        let head = available.div_ceil(2);
        let tail = available / 2;
        if let Some((end, _)) = excerpt.char_indices().nth(head) {
            excerpt.truncate(end);
        }
        excerpt.push('\u{2026}');
        let suffix: Vec<_> = text
            .split_whitespace()
            .rev()
            .enumerate()
            .flat_map(|(i, word)| {
                (i != 0)
                    .then_some(' ')
                    .into_iter()
                    .chain(word.chars().rev())
            })
            .take(tail)
            .collect();
        excerpt.extend(suffix.into_iter().rev());
    }
    (!excerpt.is_empty()).then_some(excerpt)
}

/// Indices (into the iterated sequence) at which a turn starts.
///
/// Events before the first start belong to an implicit leading turn; callers
/// treat position 0 as a boundary for that reason.
pub fn turn_start_indices<'a, I>(kinds: I) -> Vec<usize>
where
    I: IntoIterator<Item = &'a AgentEventKind>,
{
    let mut starts = Vec::new();
    let mut in_runs = false;
    let mut previous_was_prompt = false;
    for (index, kind) in kinds.into_iter().enumerate() {
        match kind {
            AgentEventKind::RunStarted { .. } => {
                starts.push(index);
                in_runs = true;
                previous_was_prompt = false;
            }
            AgentEventKind::UserPromptBlock { .. } | AgentEventKind::PromptReceived { .. }
                if !in_runs =>
            {
                if !previous_was_prompt {
                    starts.push(index);
                }
                previous_was_prompt = true;
            }
            // Stored after the prompt it belongs to; never a boundary itself.
            AgentEventKind::UserMessageStored { .. } => {}
            _ => previous_was_prompt = false,
        }
    }
    starts
}

/// Index of the first turn start in the sequence, if any.
pub fn first_turn_start<'a, I>(kinds: I) -> Option<usize>
where
    I: IntoIterator<Item = &'a AgentEventKind>,
{
    turn_start_indices(kinds).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str) -> AgentEventKind {
        AgentEventKind::RunStarted {
            run_id: id.into(),
            origin: "interactive".into(),
        }
    }
    fn prompt() -> AgentEventKind {
        AgentEventKind::PromptReceived {
            slash_command: None,
            content: "p".into(),
            message_id: None,
        }
    }
    fn block() -> AgentEventKind {
        AgentEventKind::UserPromptBlock {
            slash_command: None,
            message_id: "m".into(),
            client_prompt_id: None,
            block: serde_json::from_value(serde_json::json!({"type":"text","text":"x"})).unwrap(),
        }
    }
    fn other() -> AgentEventKind {
        AgentEventKind::Cancelled
    }

    #[test]
    fn excerpt_preserves_an_exact_fit_after_collapsing_whitespace() {
        assert_eq!(excerpt("  one\n\ttwo  ", 7).as_deref(), Some("one two"));
    }

    #[test]
    fn excerpt_omits_the_middle_when_one_scalar_over() {
        assert_eq!(excerpt("abcdefg", 6).as_deref(), Some("abc\u{2026}fg"));
    }

    #[test]
    fn excerpt_keeps_both_ends_of_long_text() {
        let text = format!("head\n {} \ttail", "middle ".repeat(300));
        assert_eq!(excerpt(&text, 9).as_deref(), Some("head\u{2026}tail"));
    }

    #[test]
    fn excerpt_splits_on_unicode_scalar_boundaries() {
        let text = "\u{e9}\u{6c34}\u{1f642}middle\u{1f680}\u{f8}";
        let got = excerpt(text, 6).unwrap();
        assert_eq!(got, "\u{e9}\u{6c34}\u{1f642}\u{2026}\u{1f680}\u{f8}");
        assert_eq!(got.chars().count(), 6);
    }

    #[test]
    fn steering_inside_a_run_is_one_turn() {
        let kinds = [run("r1"), block(), prompt(), other(), prompt(), other()];
        assert_eq!(turn_start_indices(&kinds), vec![0]);
    }

    #[test]
    fn each_run_is_a_turn_and_queued_input_stays_with_its_run() {
        let kinds = [
            run("r1"),
            prompt(),
            AgentEventKind::QueuedInputStarted {
                input_id: "i".into(),
                run_id: "r1".into(),
            },
            run("r2"),
            prompt(),
        ];
        assert_eq!(turn_start_indices(&kinds), vec![0, 3]);
    }

    #[test]
    fn prompt_blocks_before_prompt_received_do_not_split_a_run() {
        let kinds = [other(), run("r1"), block(), block(), prompt(), other()];
        assert_eq!(turn_start_indices(&kinds), vec![1]);
        assert_eq!(first_turn_start(&kinds), Some(1));
    }

    #[test]
    fn legacy_history_without_runs_starts_at_prompts() {
        let kinds = [
            block(),
            block(),
            prompt(),
            other(),
            block(),
            prompt(),
            other(),
        ];
        assert_eq!(turn_start_indices(&kinds), vec![0, 4]);
    }

    #[test]
    fn no_boundary_when_sequence_has_no_prompt_or_run() {
        assert_eq!(turn_start_indices(&[other(), other()]), Vec::<usize>::new());
        assert_eq!(first_turn_start(&[other()]), None);
    }
}
