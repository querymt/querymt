//! Sizing a model request against the model's context window.
//!
//! Automatic compaction has to decide, before a request is sent, whether that
//! request will fit. Three numbers matter and none of them is the usage the
//! previous reply reported:
//!
//! - the **prompt** of the request about to go out, which also holds every
//!   tool result added since that reply;
//! - the **output reservation** some providers make up front (a local engine
//!   sizes its context to prompt plus `max_tokens` and rejects a request whose
//!   sum is over the window);
//! - the **error of our own token estimate**, which counts characters and runs
//!   low on code.
//!
//! [`PromptSize`] combines the provider's own count of the last request with an
//! estimate of only what was appended since, and [`Calibration`] learns how far
//! the estimate runs low in this session. [`ceiling`] is the prompt size at
//! which a request must be compacted first. Agent services also provides
//! [`fit_output`](querymt_agent_services::session::context_budget::fit_output)
//! to lower the output cap to the room that is left.

use crate::middleware::{ContextPolicy, ModelProfile};
use querymt::chat::GenerationOptions;
use querymt_agent_protocol_types::events::CompactAtRecord;

use querymt_agent_services::session::context_budget::ceiling;

/// Lowest margin put on the estimated part of a prompt. Characters per token
/// run low on code, so even an uncalibrated session gets this much.
pub(crate) const MARGIN_MIN: f64 = 1.15;

/// Highest margin calibration may ask for. A larger gap means the estimate is
/// broken, and a margin that large would compact constantly.
pub(crate) const MARGIN_MAX: f64 = 1.5;

/// Estimates below this are too small to calibrate on: a fixed template
/// overhead dominates them and says nothing about the content.
const CALIBRATION_MIN_ESTIMATE: usize = 2_000;

/// After each "too long" rejection of a summary request, the next attempt aims
/// at this share of the first rejected request's size.
pub(crate) const SHRINK_STEPS: [f64; 4] = [0.85, 0.7, 0.5, 0.35];

/// How far the provider's token counts run above our estimates in one session.
///
/// Goes up at once and comes down slowly: an estimate that runs low is what
/// makes a request overflow, one that runs high only compacts a little early.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Calibration {
    /// Smoothed `provider count / our estimate`, once a request has been seen.
    ratio: Option<f64>,
}

impl Calibration {
    /// The factor put on the estimated part of a prompt, within
    /// [`MARGIN_MIN`]`..=`[`MARGIN_MAX`].
    pub(crate) fn margin(&self) -> f64 {
        self.ratio
            .map_or(MARGIN_MIN, |ratio| ratio.clamp(MARGIN_MIN, MARGIN_MAX))
    }

    /// A request was refused as too long although our estimate said it fit:
    /// the estimate runs lower than the margin allowed for. Raise the margin
    /// a step, within its range.
    pub(crate) fn note_overflow(&mut self) {
        self.ratio = Some((self.margin() * 1.15).min(MARGIN_MAX));
    }

    /// Learn from a request the provider counted: `estimated` is what we
    /// estimated for it, `measured` the prompt tokens the provider reported.
    pub(crate) fn observe(&mut self, estimated: usize, measured: usize) {
        if estimated < CALIBRATION_MIN_ESTIMATE || measured == 0 {
            return;
        }
        let seen = measured as f64 / estimated as f64;
        if !seen.is_finite() {
            return;
        }
        self.ratio = Some(match self.ratio {
            Some(known) if seen < known => 0.7 * known + 0.3 * seen,
            _ => seen,
        });
    }
}

/// What the provider said about the last request of a run, and what we
/// estimated for the same request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PromptBasis {
    /// Prompt tokens the provider reported: input plus cache reads and writes.
    pub measured: usize,
    /// Our estimate for that same request.
    pub estimated: usize,
}

/// The size of the next request's prompt: the provider's count of the last
/// request, plus an estimate of what was appended since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PromptSize {
    /// Counted by the provider; `0` when no request of this run has been
    /// counted (the first request, or the first after a compaction).
    pub measured: usize,
    /// Estimated by us: everything not covered by `measured`.
    pub estimated: usize,
}

impl PromptSize {
    /// The size of a request estimated at `estimated_now` tokens, given the
    /// last counted request of the run, if any.
    ///
    /// The estimate of the request that was counted is taken out of the new
    /// one, leaving the reply, the tool results and the notices that came
    /// after it. A request that shrank (a context hook dropped or replaced
    /// messages) no longer holds what was counted, so it is all estimated,
    /// with the calibrated margin, instead of keeping a count that no longer
    /// applies.
    pub(crate) fn new(basis: Option<PromptBasis>, estimated_now: usize) -> Self {
        match basis.filter(|basis| estimated_now >= basis.estimated) {
            Some(basis) => Self {
                measured: basis.measured,
                estimated: estimated_now - basis.estimated,
            },
            None => Self {
                measured: 0,
                estimated: estimated_now,
            },
        }
    }

    /// Prompt tokens to plan with: the counted part as is, the estimated part
    /// scaled by `margin`.
    pub(crate) fn tokens(&self, margin: f64) -> usize {
        let estimated = (self.estimated as f64 * margin).ceil();
        self.measured.saturating_add(estimated as usize)
    }
}

/// Output tokens the request will make the provider set aside: a per-request
/// override the provider honours, else the session's initial cap. `0` when
/// neither is known, which is also what a provider that decides for itself
/// reports.
fn output_reserve(options: GenerationOptions, profile: &ModelProfile) -> u32 {
    options
        .max_tokens
        .filter(|_| profile.capabilities.options.max_tokens)
        .or(profile.caps.map(|caps| caps.initial))
        .unwrap_or(0)
}

/// Shared inputs for request admission and the session's reported marker.
pub(crate) struct RequestBudget {
    pub(crate) window: Option<u64>,
    pub(crate) fit_window: Option<u64>,
    pub(crate) reserve: u32,
    compact_at_percent: Option<u32>,
}

impl RequestBudget {
    pub(crate) fn new(
        published: Option<u64>,
        policy: Option<&ContextPolicy>,
        options: GenerationOptions,
        profile: &ModelProfile,
    ) -> Self {
        let real_window = policy
            .and_then(|p| p.manual_window)
            .map(|w| w as u64)
            .filter(|&w| w > 0)
            .or(published.filter(|&w| w > 0));
        // A fallback is a planning limit, not a basis for fitting a reply.
        let window =
            real_window.or_else(|| policy.map(|p| p.fallback_window as u64).filter(|&w| w > 0));
        Self {
            window,
            fit_window: real_window.filter(|_| profile.capabilities.options.max_tokens),
            reserve: output_reserve(options, profile),
            compact_at_percent: policy.and_then(|p| p.compact_at_percent),
        }
    }

    pub(crate) fn ceiling(&self, can_compact: bool) -> Option<u64> {
        let percent = self.compact_at_percent.filter(|_| can_compact);
        let fixed_reserve = if self.fit_window.is_some() {
            0
        } else {
            self.reserve
        };
        Some(ceiling(self.window?, percent, self.reserve, fixed_reserve))
    }
}

pub(crate) fn compact_at_tokens(
    auto: bool,
    published: Option<u64>,
    policy: Option<&ContextPolicy>,
    profile: Option<&ModelProfile>,
) -> Option<CompactAtRecord> {
    if !auto {
        return Some(CompactAtRecord::Disabled);
    }
    let budget = RequestBudget::new(published, policy, GenerationOptions::default(), profile?);
    let tokens = budget.ceiling(true)?;
    (tokens > 0).then_some(CompactAtRecord::At { tokens })
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_agent_protocol_types::replay::CompactAtTokens;

    #[test]
    fn margin_is_the_minimum_until_a_request_is_seen() {
        assert_eq!(Calibration::default().margin(), MARGIN_MIN);
    }

    #[test]
    fn calibration_learns_an_underestimate_at_once() {
        let mut calibration = Calibration::default();
        calibration.observe(100_000, 130_000);
        assert!((calibration.margin() - 1.3).abs() < 1e-9);
    }

    #[test]
    fn calibration_is_clamped_to_its_range() {
        let mut calibration = Calibration::default();
        calibration.observe(100_000, 400_000);
        assert_eq!(calibration.margin(), MARGIN_MAX);

        let mut calibration = Calibration::default();
        calibration.observe(100_000, 80_000);
        assert_eq!(calibration.margin(), MARGIN_MIN);
    }

    #[test]
    fn calibration_comes_down_slowly() {
        let mut calibration = Calibration::default();
        calibration.observe(100_000, 140_000);
        calibration.observe(100_000, 100_000);
        // 0.7 * 1.4 + 0.3 * 1.0
        assert!((calibration.margin() - 1.28).abs() < 1e-9);
    }

    #[test]
    fn an_overflow_raises_the_margin_within_its_range() {
        let mut calibration = Calibration::default();
        calibration.note_overflow();
        assert!((calibration.margin() - MARGIN_MIN * 1.15).abs() < 1e-9);
        for _ in 0..10 {
            calibration.note_overflow();
        }
        assert_eq!(calibration.margin(), MARGIN_MAX);
    }

    #[test]
    fn calibration_ignores_small_or_empty_samples() {
        let mut calibration = Calibration::default();
        calibration.observe(500, 5_000);
        calibration.observe(100_000, 0);
        assert_eq!(calibration, Calibration::default());
    }

    #[test]
    fn a_first_request_is_all_estimate() {
        let size = PromptSize::new(None, 50_000);
        assert_eq!(
            size,
            PromptSize {
                measured: 0,
                estimated: 50_000
            }
        );
        assert_eq!(size.tokens(1.2), 60_000);
    }

    #[test]
    fn a_later_request_estimates_only_what_was_appended() {
        let basis = PromptBasis {
            measured: 200_000,
            estimated: 150_000,
        };
        let size = PromptSize::new(Some(basis), 180_000);
        assert_eq!(size.measured, 200_000);
        assert_eq!(size.estimated, 30_000);
        assert_eq!(size.tokens(1.15), 200_000 + 34_500);
    }

    #[test]
    fn a_request_that_shrank_is_estimated_whole() {
        let basis = PromptBasis {
            measured: 200_000,
            estimated: 150_000,
        };
        assert_eq!(
            PromptSize::new(Some(basis), 100_000),
            PromptSize {
                measured: 0,
                estimated: 100_000
            }
        );
        assert_eq!(PromptSize::new(Some(basis), 100_000).tokens(1.5), 150_000);
    }

    /// The five failures of session 01a27f4b: the prompt the next request
    /// carried, against the 85% ceiling, with a 32,768 reservation. Every one
    /// is over its ceiling and so compacts before it is sent.
    #[test]
    fn the_failed_requests_of_the_recorded_session_all_compact_first() {
        // (window, last counted prompt + context growth since it)
        let cases: [(u64, u64); 5] = [
            (262_144, 228_735),
            (262_144, 233_000),
            (262_144, 229_131),
            (262_144, 230_000),
            (340_992, 301_000),
        ];
        for (window, prompt) in cases {
            assert!(
                prompt >= ceiling(window, Some(85), 32_768, 0),
                "{prompt} should be past the ceiling of a {window} window"
            );
        }
    }

    fn policy(percent: Option<u32>, fallback: usize, manual: Option<usize>) -> ContextPolicy {
        ContextPolicy {
            compact_at_percent: percent,
            fallback_window: fallback,
            manual_window: manual,
        }
    }

    fn point(
        auto: bool,
        window: Option<u64>,
        policy: Option<&ContextPolicy>,
        profile: Option<&ModelProfile>,
    ) -> querymt_agent_protocol_types::replay::CompactAtTokens {
        compact_at_tokens(auto, window, policy, profile)
            .map(Into::into)
            .unwrap_or_default()
    }

    fn profile(max_tokens: bool, cap: u32) -> ModelProfile {
        let support = if max_tokens {
            querymt::chat::GenerationOptionSupport::ALL
        } else {
            querymt::chat::GenerationOptionSupport::NONE
        };
        ModelProfile {
            caps: Some(querymt_agent_services::model_heuristics::OutputCaps {
                initial: cap,
                ceiling: cap,
            }),
            capabilities: querymt::chat::ChatCapabilities::NONE.with_options(support),
            ..Default::default()
        }
    }

    #[test]
    fn compact_at_is_75_percent_when_the_reservation_is_fitted() {
        // 200k window, 85%, 64k reserve, fitted output: 150,000 = 75%.
        assert_eq!(ceiling(200_000, Some(85), 64_000, 0), 150_000);
        assert_eq!(
            point(
                true,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                Some(&profile(true, 64_000)),
            ),
            CompactAtTokens::At(150_000)
        );
    }

    #[test]
    fn compact_at_is_74_percent_when_the_reservation_cannot_be_fitted() {
        // Same numbers, unfitted reserve: 148,000 = 74%.
        assert_eq!(ceiling(200_000, Some(85), 64_000, 64_000), 148_000);
        assert_eq!(
            point(
                true,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                Some(&profile(false, 64_000)),
            ),
            CompactAtTokens::At(148_000)
        );
    }

    #[test]
    fn compact_at_million_window_keeps_the_percentage() {
        assert_eq!(ceiling(1_000_000, Some(85), 64_000, 0), 850_000);
        assert_eq!(
            point(
                true,
                Some(1_000_000),
                Some(&policy(Some(85), 1_000_000, None)),
                Some(&profile(true, 64_000)),
            ),
            CompactAtTokens::At(850_000)
        );
    }

    #[test]
    fn compact_at_is_disabled_when_auto_is_off() {
        assert_eq!(
            point(
                false,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                None
            ),
            CompactAtTokens::Disabled
        );
        assert_eq!(
            compact_at_tokens(false, None, None, None),
            Some(CompactAtRecord::Disabled)
        );
    }

    #[test]
    fn compact_at_is_unknown_without_a_window_or_profile() {
        assert_eq!(
            point(true, None, None, Some(&profile(true, 64_000))),
            CompactAtTokens::Unknown
        );
        assert_eq!(
            point(true, Some(0), None, Some(&profile(true, 64_000))),
            CompactAtTokens::Unknown
        );
        assert_eq!(
            point(
                true,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                None
            ),
            CompactAtTokens::Unknown
        );
        assert_eq!(compact_at_tokens(true, Some(200_000), None, None), None);
    }

    #[test]
    fn a_smaller_reserve_raises_the_point() {
        assert_eq!(ceiling(200_000, Some(85), 16_000, 0), 170_000);
        assert_eq!(
            point(
                true,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                Some(&profile(true, 16_000)),
            ),
            CompactAtTokens::At(170_000)
        );
    }

    #[test]
    fn published_point_matches_a_normal_turn_and_ignores_request_overrides() {
        let policy = policy(Some(85), 200_000, None);
        let profile = profile(true, 64_000);
        // A normal turn: no per-request max_tokens, same reserve as the session cap.
        let session_reserve = output_reserve(GenerationOptions::default(), &profile);
        assert_eq!(
            session_reserve,
            output_reserve(querymt::chat::GenerationOptions::NONE, &profile)
        );
        assert_eq!(session_reserve, 64_000);
        let published = point(true, Some(200_000), Some(&policy), Some(&profile));
        assert_eq!(
            published,
            CompactAtTokens::At(ceiling(200_000, Some(85), session_reserve, 0,))
        );
        assert_eq!(published, CompactAtTokens::At(150_000));
        assert_ne!(published.tokens(), Some(200_000 * 85 / 100));
        // A one-off max_tokens would change RequestFit's reserve, not the marker.
        let request = querymt::chat::GenerationOptions::NONE.with_max_tokens(16_000);
        assert_eq!(output_reserve(request, &profile), 16_000);
        assert_eq!(
            point(true, Some(200_000), Some(&policy), Some(&profile)),
            CompactAtTokens::At(150_000)
        );
    }

    #[test]
    fn a_manual_window_can_fit_a_reserve_but_a_fallback_window_cannot() {
        let profile = profile(true, 64_000);
        assert_eq!(
            point(
                true,
                None,
                Some(&policy(Some(85), 200_000, None)),
                Some(&profile)
            ),
            CompactAtTokens::At(148_000)
        );
        assert_eq!(
            point(
                true,
                Some(1_000_000),
                Some(&policy(Some(85), 0, Some(200_000))),
                Some(&profile)
            ),
            CompactAtTokens::At(150_000)
        );
    }

    #[test]
    fn a_restricted_turn_uses_the_hard_limit_but_keeps_the_session_point() {
        let window = Some(200_000);
        let policy = policy(Some(85), 200_000, None);
        let profile = profile(true, 64_000);
        let budget = RequestBudget::new(window, Some(&policy), GenerationOptions::NONE, &profile);
        assert!(187_000 < budget.ceiling(false).unwrap());
        assert_eq!(
            point(true, window, Some(&policy), Some(&profile)),
            CompactAtTokens::At(150_000)
        );
    }
}
