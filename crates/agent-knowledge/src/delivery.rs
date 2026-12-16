//! Delivery eligibility shared by both automatic stages.
//!
//! Selection ([`orient`](super::orientation), [`path_knowledge`](super::path_knowledge))
//! decides what is *relevant*; this module decides what may be *delivered
//! unasked* and how it must be labeled:
//!
//! * **Lifecycle.** `draft` and `deprecated` documents never become automatic
//!   cards. They are filtered before any card cap applies, so an ineligible
//!   document cannot occupy a slot. They remain fully available to explicit
//!   retrieval (`query`, `get`, `list`), which never consults this module.
//! * **Evidence.** Evidence is evaluated per cited record (a section or a
//!   File/Purpose row) against current sources, never inferred from the
//!   lifecycle label.
//!   * `unchanged` - delivered as authored.
//!   * `unverified` - delivered, labeled: no acknowledgement vouches for it.
//!     (Most repositories have no evidence files, so this must stay
//!     deliverable.)
//!   * `changed` - delivered, labeled: a supporting source differs from its
//!     last acknowledgement. This is not a claim that the note is false.
//!   * `missing` - a supporting source vanished or cannot be resolved. Only a
//!     cautionary pointer is delivered: the citation and the label, with the
//!     authored text withheld so it cannot be read as a current invariant.
//! * Any failure to evaluate evidence reads as `unverified`, the state that
//!   never overclaims.

use super::document::Lifecycle;
use super::evidence::DocumentEvidence;
use super::manifest::{ManifestOutcome, SourceSelection, load_manifest};
use super::orientation::SummarySource;
use super::service::RepositoryService;
use super::signals::EvidenceState;
use querymt_agent_core::HookContextContribution;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Whether a document with this `status` label may become an automatic card.
pub fn eligible(status: Option<&str>) -> bool {
    Lifecycle::from_status(status).allows_automatic_delivery()
}

/// Documents the manifest keeps retrieval-only (`[orientation]
/// retrieval_only`): explicit retrieval serves them, automatic delivery never
/// attaches them. An unreadable or absent manifest holds nothing back.
pub(super) fn retrieval_only(service: &RepositoryService) -> SourceSelection {
    match load_manifest(service.root().root()) {
        Ok(ManifestOutcome::Loaded(manifest)) => manifest.retrieval_only,
        _ => SourceSelection::default(),
    }
}

/// The explicit label a card with this evidence state must carry, if any.
/// `unchanged` evidence needs none.
pub fn evidence_caution(state: EvidenceState) -> Option<&'static str> {
    match state {
        EvidenceState::Unchanged => None,
        EvidenceState::Unverified => {
            Some("unverified: no acknowledgement vouches for this against current sources")
        }
        EvidenceState::Changed => Some(
            "changed evidence: a supporting source differs from its last acknowledgement; verify against the current source",
        ),
        EvidenceState::Missing => Some(
            "missing evidence: a supporting source is gone or unresolvable; a pointer only, not a current invariant",
        ),
    }
}

/// Whether the authored text must be withheld, leaving a cautionary pointer.
pub fn withholds_text(state: EvidenceState) -> bool {
    state == EvidenceState::Missing
}

/// Apply the evidence presentation rule to a card's summary.
pub(super) fn apply_evidence(
    state: EvidenceState,
    summary: &mut String,
    source: &mut SummarySource,
) {
    if withholds_text(state) {
        summary.clear();
        *source = SummarySource::Withheld;
    }
}

/// Per-document evidence, evaluated at most once per selection.
#[derive(Default)]
pub(super) struct EvidenceLookup {
    documents: BTreeMap<String, Option<DocumentEvidence>>,
}

impl EvidenceLookup {
    /// The evidence state of record `key` of `doc_path`; `unverified` when the
    /// document or record cannot be evaluated.
    pub(super) fn state(
        &mut self,
        service: &RepositoryService,
        doc_path: &str,
        key: &str,
    ) -> EvidenceState {
        self.documents
            .entry(doc_path.to_owned())
            .or_insert_with(|| service.document_evidence(doc_path).ok())
            .as_ref()
            .and_then(|evidence| evidence.records.iter().find(|record| record.key == key))
            .map_or(EvidenceState::Unverified, |record| record.state)
    }
}

/// Longest automatic delivery may delay a prompt or a tool result. Selection is
/// local and normally takes milliseconds; a cold index or a busy refresh that
/// exceeds this skips the context instead of delaying the turn. Abandoned
/// blocking work finishes in the background and never touches the result.
pub const DELIVERY_TIMEOUT: Duration = Duration::from_millis(1500);
/// Minimum spacing between host diagnostics about skipped delivery.
const DIAGNOSTIC_INTERVAL: Duration = Duration::from_secs(30);

static LAST_DIAGNOSTIC: Mutex<Option<Instant>> = Mutex::new(None);

/// Log a skipped delivery at most once per interval so a persistently
/// unavailable index cannot flood the log on every tool call.
fn diagnose(reason: &str) {
    let mut last = LAST_DIAGNOSTIC
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if last.is_some_and(|at| now.duration_since(at) < DIAGNOSTIC_INTERVAL) {
        tracing::debug!("repository knowledge delivery skipped: {reason}");
        return;
    }
    *last = Some(now);
    tracing::warn!("repository knowledge delivery skipped: {reason}");
}

/// Run selection off the executor and give up at `deadline`. A selection that
/// finds a refresh already running waits for it only until the same deadline
/// (a parallel call's warm reconcile ends in milliseconds); a cold index
/// still being built by an earlier, abandoned pass makes it yield nothing instead of
/// queueing behind it, so abandoned work cannot pile up. Every failure
/// mode (unbound or unavailable checkout, selector error, panic, timeout)
/// yields no contribution; none can fail the turn or the tool call.
pub async fn run_bounded<F>(deadline: tokio::time::Instant, work: F) -> Vec<HookContextContribution>
where
    F: FnOnce() -> Option<Vec<HookContextContribution>> + Send + 'static,
{
    let task = tokio::task::spawn_blocking(work);
    match tokio::time::timeout_at(deadline, task).await {
        Ok(Ok(Some(contributions))) => contributions,
        Ok(Ok(None)) => {
            diagnose("repository knowledge is unavailable for this checkout");
            Vec::new()
        }
        Ok(Err(error)) => {
            diagnose(&format!("task failed: {error}"));
            Vec::new()
        }
        Err(_) => {
            diagnose("timed out");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> HookContextContribution {
        HookContextContribution {
            event_name: "post_tool_use".into(),
            handler_id: "h".into(),
            tool_use_id: None,
            content: "c".into(),
        }
    }

    #[tokio::test]
    async fn slow_selection_is_abandoned_at_the_deadline() {
        let started = Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(30);
        let out = run_bounded(deadline, || {
            std::thread::sleep(Duration::from_millis(400));
            Some(vec![card()])
        })
        .await;
        assert!(out.is_empty(), "late work must not contribute");
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "the caller must not wait for the slow work"
        );
    }

    #[tokio::test]
    async fn timely_selection_is_delivered_and_failures_yield_nothing() {
        let deadline = || tokio::time::Instant::now() + Duration::from_secs(5);
        assert_eq!(
            run_bounded(deadline(), || Some(vec![card()])).await.len(),
            1
        );
        assert!(run_bounded(deadline(), || None).await.is_empty());
        assert!(
            run_bounded(deadline(), || -> Option<Vec<_>> { panic!("selector bug") })
                .await
                .is_empty()
        );
    }

    #[test]
    fn only_draft_and_deprecated_are_ineligible_whatever_their_case() {
        for ok in [
            None,
            Some("usable"),
            Some("stable"),
            Some("reviewed"),
            Some(""),
        ] {
            assert!(eligible(ok), "{ok:?}");
        }
        for no in [Some("draft"), Some("Deprecated"), Some(" DRAFT ")] {
            assert!(!eligible(no), "{no:?}");
        }
    }

    #[test]
    fn labels_follow_the_evidence_state() {
        assert_eq!(evidence_caution(EvidenceState::Unchanged), None);
        for state in [
            EvidenceState::Unverified,
            EvidenceState::Changed,
            EvidenceState::Missing,
        ] {
            assert!(evidence_caution(state).is_some(), "{state:?}");
        }
        assert!(
            evidence_caution(EvidenceState::Changed)
                .unwrap()
                .contains("changed")
        );
        assert!(withholds_text(EvidenceState::Missing));
        for state in [
            EvidenceState::Unchanged,
            EvidenceState::Unverified,
            EvidenceState::Changed,
        ] {
            assert!(!withholds_text(state));
        }
    }
}
