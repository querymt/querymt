//! Accounting value types: the payloads of `LlmAttemptStarted` and
//! `LlmRequestEnd`, plus the billing basis bound at dispatch.
//!
//! Plain data only. Pricing lookups and the reducer live in `accounting`.

mod snapshot;
mod totals;

pub use snapshot::{
    ACCOUNTING_SNAPSHOT_VERSION, AccountingBillingScope, AccountingBudgetSnapshot,
    AccountingCycleSnapshot, AccountingScopeSnapshot, AccountingSnapshot,
};
pub use totals::{ComponentSums, ScopeTotals, TokenSums};

use querymt::Usage;
use querymt::providers::{BillingClass, IncompleteReason, ModelPricing, UsageValuation};
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Billing class plus the pricing snapshot bound at dispatch.
#[derive(Debug, Clone)]
pub struct BillingBasis {
    pub billing: BillingClass,
    pub pricing: Option<ModelPricing>,
}

/// Why an attempt was dispatched.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptPurpose {
    /// The main assistant response for a prompt.
    MainResponse,
    /// A context-compaction summary.
    Compaction,
    /// A delegation summary generated for a parent.
    DelegationSummary,
    /// A session title. Sent as `compaction` with `service: "session_title"`,
    /// because earlier readers reject a purpose they do not know.
    #[typeshare(skip)]
    SessionTitle,
    /// A temporary side question. Stored as `compaction` with `service: "btw"`.
    #[typeshare(skip)]
    Btw,
}

/// How the attempt was dispatched.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchMode {
    Streaming,
    NonStreaming,
}

/// Identity and ownership of one attempt, shared by start and settlement.
///
/// `attempt_id` is the idempotency key: it is unique per dispatched attempt,
/// stable across settlement re-appends, and distinct for each retry.
/// `operation_id` groups the attempts of one logical operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "AttemptRefWire", into = "AttemptRefWire")]
pub struct AttemptRef {
    pub operation_id: String,
    pub attempt_id: String,
    /// Zero-based position of this attempt within its operation.
    pub attempt_index: u32,
    /// Session that initiated (and is charged for) the attempt.
    pub session_id: String,
    /// Execution cycle that initiated the attempt. Retained even if the
    /// attempt settles after a newer cycle has begun.
    pub cycle_id: String,
    pub purpose: AttemptPurpose,
}

/// [`AttemptRef`] as it is stored and sent.
#[typeshare]
#[derive(Serialize, Deserialize)]
#[serde(rename = "AttemptRef")]
struct AttemptRefWire {
    operation_id: String,
    attempt_id: String,
    /// Zero-based position of this attempt within its operation.
    attempt_index: u32,
    /// Session that initiated (and is charged for) the attempt.
    session_id: String,
    /// Execution cycle that initiated the attempt. Retained even if the
    /// attempt settles after a newer cycle has begun.
    cycle_id: String,
    /// Why the attempt was dispatched. If `service` is set, this is only the
    /// closest purpose that readers without `service` know.
    purpose: AttemptPurpose,
    /// Optional attribution for a maintenance attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service: Option<String>,
}

const SESSION_TITLE_SERVICE: &str = "session_title";
const BTW_SERVICE: &str = "btw";

impl From<AttemptRef> for AttemptRefWire {
    fn from(attempt: AttemptRef) -> Self {
        let (purpose, service) = match attempt.purpose {
            // Like a compaction outside a prompt: a summary of the conversation
            // in a maintenance cycle, not a step of the chat.
            AttemptPurpose::SessionTitle => (
                AttemptPurpose::Compaction,
                Some(SESSION_TITLE_SERVICE.to_owned()),
            ),
            AttemptPurpose::Btw => (AttemptPurpose::Compaction, Some(BTW_SERVICE.to_owned())),
            purpose => (purpose, None),
        };
        Self {
            operation_id: attempt.operation_id,
            attempt_id: attempt.attempt_id,
            attempt_index: attempt.attempt_index,
            session_id: attempt.session_id,
            cycle_id: attempt.cycle_id,
            purpose,
            service,
        }
    }
}

impl From<AttemptRefWire> for AttemptRef {
    fn from(attempt: AttemptRefWire) -> Self {
        let purpose = match attempt.service.as_deref() {
            Some(SESSION_TITLE_SERVICE) => AttemptPurpose::SessionTitle,
            Some(BTW_SERVICE) => AttemptPurpose::Btw,
            _ => attempt.purpose,
        };
        Self {
            operation_id: attempt.operation_id,
            attempt_id: attempt.attempt_id,
            attempt_index: attempt.attempt_index,
            session_id: attempt.session_id,
            cycle_id: attempt.cycle_id,
            purpose,
        }
    }
}

/// Appended durably before the attempt is dispatched.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttemptStart {
    pub attempt: AttemptRef,
    pub mode: DispatchMode,
    /// Requested provider.
    pub provider: String,
    /// Requested model.
    pub model: String,
    /// Scheme and host of the endpoint, when known. See [`non_secret_route`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// Billing class bound at dispatch. `Excluded` attempts (subscription or
    /// OAuth-backed) never acquire catalog charges.
    #[typeshare(serialized_as = "string")]
    pub billing: BillingClass,
    /// Catalog/API pricing snapshot bound at dispatch, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub pricing: Option<ModelPricing>,
    /// Separate manual budget pricing snapshot, when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub budget_pricing: Option<ModelPricing>,
}

/// What is known about the usage reported for an attempt.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageDisposition {
    /// The provider reported its final usage.
    Final,
    /// The attempt was interrupted; the usage is what had arrived.
    Partial,
    /// Dispatched, but no usage is available and billing is unknown.
    Unavailable,
    /// The provider confirmed a rejection that is not billed.
    NotBillable,
    /// Abandoned before any network dispatch.
    NotSent,
}

/// How the attempt ended.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Succeeded,
    Cancelled,
    ProviderRejected,
    TransportFailure,
    /// The provider responded, but the output failed validation (for example
    /// an empty or refused summary). Its usage is still accountable.
    OutputRejected,
    /// Rejected locally before anything was sent to the provider.
    LocalFailure,
}

/// Which pricing the catalog valuation used.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PricingApplicability {
    /// The pricing bound at dispatch applied.
    Selected,
    /// The provider reported a different effective model and a trustworthy
    /// applicable pricing basis was bound instead.
    Rebound,
    /// The reported effective model makes the selected pricing inapplicable
    /// and no other basis is available; the valuation is incomplete.
    Inapplicable,
}

/// Appended durably once the attempt's accounting is known.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttemptSettlement {
    pub attempt: AttemptRef,
    pub disposition: UsageDisposition,
    pub outcome: AttemptOutcome,
    /// Usage as reported; `None` when unavailable. Never fabricated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub usage: Option<Usage>,
    /// Effective provider/model reported by provenance, when it differs from
    /// or confirms the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_model: Option<String>,
    pub pricing_applicability: PricingApplicability,
    /// The pricing the catalog valuation actually used (differs from the
    /// start snapshot only when `Rebound`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub pricing: Option<ModelPricing>,
    /// Catalog/API-spend valuation, recorded so replay never reprices.
    #[typeshare(serialized_as = "any")]
    pub valuation: UsageValuation,
    /// Manual budget valuation using the start's budget snapshot, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "any")]
    pub budget_valuation: Option<UsageValuation>,
}

/// Accounting detail accompanying a derived `LlmRequestEnd`.
///
/// `LlmRequestEnd.cost_usd` is a presentation figure: the complete supported
/// cost of the whole logical operation (every attempt, retries included), or
/// `None`. This record carries the identifiers consumers need to deduplicate
/// against the durable attempt records, and the known subtotal and
/// completeness when the complete figure is unavailable. It is never an
/// additional ledger entry.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestAccounting {
    pub operation_id: String,
    /// Every attempt of the operation, in dispatch order.
    pub attempt_ids: Vec<String>,
    /// Known charges across the operation's attempts.
    pub known_subtotal_usd: f64,
    /// True only when `LlmRequestEnd.cost_usd` is a complete total.
    pub complete: bool,
    #[typeshare(serialized_as = "any")]
    pub reasons: Vec<AccountingReason>,
}

/// Reduce an endpoint to `scheme://host[:port]`, dropping userinfo, path,
/// query and fragment (any of which may carry credentials or tenant secrets).
/// Returns `None` for anything that is not an `http(s)` URL.
pub fn non_secret_route(endpoint: &str) -> Option<String> {
    let (scheme, rest) = endpoint.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    // Everything up to the last '@' is userinfo.
    let host = authority.rsplit('@').next()?;
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{}", host.to_ascii_lowercase()))
}

/// Why a scope cannot claim a complete total.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountingReason {
    /// An attempt was started but no settlement has been recorded.
    UnresolvedAttempt,
    /// An interrupted attempt reported only part of its usage.
    PartialUsage,
    /// A dispatched attempt has no usage.
    UsageUnavailable,
    /// The valuation of a settled attempt was incomplete.
    Valuation { reason: IncompleteReason },
    /// A settlement was internally inconsistent (bad amounts or a complete
    /// claim its own fields contradict); it is never trusted as complete.
    InvalidSettlement,
    /// Retained history contains local generation records written before
    /// accounting existed. Their cost is unknown: old cumulative amounts are
    /// not trusted and no historical rate is applied.
    UnaccountedHistory,
    /// A remote session's older history has not been transferred to this
    /// agent yet, so the totals cover only the events held locally. Never
    /// produced by the reducer; added to a load snapshot while history fills.
    UntransferredHistory,
}

#[cfg(test)]
#[test]
fn count_a_concurrent_answer_once() {
    #[derive(Deserialize)]
    struct EarlierRef {
        #[serde(rename = "purpose")]
        purpose: EarlierPurpose,
    }
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum EarlierPurpose {
        MainResponse,
        Compaction,
        DelegationSummary,
    }
    let mut attempt = samples::sample_ref();
    attempt.purpose = AttemptPurpose::Btw;
    let encoded = serde_json::to_value(&attempt).unwrap();
    let old: EarlierRef = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(old.purpose, EarlierPurpose::Compaction);
    assert_eq!(encoded["service"], "btw");
    assert_eq!(
        serde_json::from_value::<AttemptRef>(encoded).unwrap(),
        attempt
    );
}

/// Sample values for tests in this layer and the layers above it.
#[cfg(any(test, feature = "test-support"))]
pub mod samples {
    use super::*;
    use querymt::providers::value_usage;

    pub fn sample_ref() -> AttemptRef {
        AttemptRef {
            operation_id: "op-1".into(),
            attempt_id: "att-1".into(),
            attempt_index: 0,
            session_id: "sess-1".into(),
            cycle_id: "cycle-1".into(),
            purpose: AttemptPurpose::MainResponse,
        }
    }

    pub fn sample_pricing() -> ModelPricing {
        ModelPricing {
            input: Some(3.0),
            output: Some(15.0),
            cache_read: Some(0.3),
            cache_write: Some(3.75),
            ..Default::default()
        }
    }

    /// Usage with `input` and `output` tokens and nothing else.
    pub fn sample_usage(input: u32, output: u32) -> Usage {
        Usage {
            input_tokens: input,
            output_tokens: output,
            reasoning_tokens: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_tiers: None,
        }
    }

    /// The start of a metered main-response attempt with the given identity.
    pub fn start_for(attempt: AttemptRef, provider: &str, model: &str) -> AttemptStart {
        AttemptStart {
            attempt,
            mode: DispatchMode::Streaming,
            provider: provider.into(),
            model: model.into(),
            route: None,
            billing: BillingClass::Metered,
            pricing: Some(sample_pricing()),
            budget_pricing: None,
        }
    }

    /// A succeeded attempt: final usage when given, otherwise an attempt
    /// that reported none (its valuation is incomplete).
    pub fn settlement_for(attempt: AttemptRef, usage: Option<Usage>) -> AttemptSettlement {
        let pricing = sample_pricing();
        AttemptSettlement {
            attempt,
            disposition: if usage.is_some() {
                UsageDisposition::Final
            } else {
                UsageDisposition::Unavailable
            },
            outcome: AttemptOutcome::Succeeded,
            valuation: value_usage(Some(&pricing), usage.as_ref()),
            usage,
            effective_provider: None,
            effective_model: None,
            pricing_applicability: PricingApplicability::Selected,
            pricing: Some(pricing),
            budget_valuation: None,
        }
    }

    pub fn sample_start() -> AttemptStart {
        AttemptStart {
            attempt: sample_ref(),
            mode: DispatchMode::Streaming,
            provider: "anthropic".into(),
            model: "claude-sonnet".into(),
            route: non_secret_route("https://user:pw@api.example.com/v1/x?key=secret"),
            billing: BillingClass::Metered,
            pricing: Some(sample_pricing()),
            budget_pricing: None,
        }
    }

    pub fn sample_settlement() -> AttemptSettlement {
        let usage = Usage {
            input_tokens: 100,
            output_tokens: 10,
            reasoning_tokens: 5,
            cache_read: 50,
            cache_write: 20,
            cache_write_tiers: None,
        };
        let pricing = sample_pricing();
        AttemptSettlement {
            attempt: sample_ref(),
            disposition: UsageDisposition::Final,
            outcome: AttemptOutcome::Succeeded,
            valuation: value_usage(Some(&pricing), Some(&usage)),
            usage: Some(usage),
            effective_provider: None,
            effective_model: Some("claude-sonnet".into()),
            pricing_applicability: PricingApplicability::Selected,
            pricing: Some(pricing),
            budget_valuation: None,
        }
    }
}
