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
//! which a request must be compacted first, [`fit_output`] lowers the output
//! cap to the room that is left. Everything here is a pure function of its
//! arguments.

use crate::middleware::{ContextPolicy, ModelProfile};
use querymt::chat::GenerationOptions;
use querymt_agent_protocol_types::events::CompactAtRecord;
use querymt_agent_protocol_types::replay::CompactAtTokens;

/// The least room kept free of the window for the reply. The window is
/// divided by this only when it is large enough to give it up
/// (see [`output_headroom`]).
pub(crate) const RESERVE_MIN: u64 = 16_000;

/// The least room for the reply a request is admitted with. A prompt that
/// leaves less is compacted (or refused) before it is sent, and a summary
/// request reserves at least this much (see [`summary_room`]).
pub(crate) const OUTPUT_MIN: u32 = 1_024;

/// Share of the window, in percent, left unused when the output cap is fitted.
/// Providers count a few tokens more than we do (chat template, tool schemas)
/// and strict ones reject input plus output past the window.
const WINDOW_HEADROOM_PERCENT: u64 = 1;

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
pub(crate) fn output_reserve(options: GenerationOptions, profile: &ModelProfile) -> u32 {
    options
        .max_tokens
        .filter(|_| profile.capabilities.options.max_tokens)
        .or(profile.caps.map(|caps| caps.initial))
        .unwrap_or(0)
}

/// Room kept free of the window for the reply: the reservation (at most a
/// quarter of the window, a larger one is fitted down instead) and never less
/// than [`RESERVE_MIN`] on a window that can spare it.
pub(crate) fn output_headroom(window: u64, reserve: u32) -> u64 {
    let floor = if window >= 2 * RESERVE_MIN {
        RESERVE_MIN
    } else {
        0
    };
    floor.max(u64::from(reserve).min(window / 4))
}

/// The window less the share left unused for what providers count beyond
/// our estimate. Prompt and reply are both fitted into this.
pub(crate) fn usable_window(window: u64) -> u64 {
    window - window * WINDOW_HEADROOM_PERCENT / 100
}

/// The window a request is fitted to: a limit set by hand, else the model's
/// published window. A zero window is no window.
pub(crate) fn fit_window(published: Option<u64>, policy: Option<&ContextPolicy>) -> Option<u64> {
    policy
        .and_then(|policy| policy.manual_window)
        .map(|window| window as u64)
        .filter(|&window| window > 0)
        .or(published.filter(|&window| window > 0))
}

/// The window compaction is planned against: [`fit_window`], else the
/// middleware fallback for a model that publishes none.
pub(crate) fn planned_window(
    published: Option<u64>,
    policy: Option<&ContextPolicy>,
) -> Option<u64> {
    fit_window(published, policy).or_else(|| {
        policy
            .map(|policy| policy.fallback_window as u64)
            .filter(|&window| window > 0)
    })
}

/// The session-level auto-compact point for clients.
///
/// Auto off is [`CompactAtTokens::Disabled`] even without a window: a
/// restricted turn is not this. A known point is emitted only when the
/// window and model profile are authoritative, using [`ceiling`] with
/// default generation options (no per-request overrides).
pub(crate) fn compact_at_tokens(
    auto: bool,
    published_window: Option<u64>,
    policy: Option<&ContextPolicy>,
    profile: Option<&ModelProfile>,
) -> CompactAtTokens {
    if !auto {
        return CompactAtTokens::Disabled;
    }
    let Some(profile) = profile else {
        return CompactAtTokens::Unknown;
    };
    let Some(window) = planned_window(published_window, policy) else {
        return CompactAtTokens::Unknown;
    };
    let reserve = output_reserve(GenerationOptions::default(), profile);
    let fits_output =
        fit_window(published_window, policy).is_some() && profile.capabilities.options.max_tokens;
    let fixed_reserve = if fits_output { 0 } else { reserve };
    let percent = policy.and_then(|policy| policy.compact_at_percent);
    match ceiling(window, percent, reserve, fixed_reserve) {
        0 => CompactAtTokens::Unknown,
        tokens => CompactAtTokens::At(tokens),
    }
}

/// Journal form of [`compact_at_tokens`]: `None` is unknown (omit the field).
pub(crate) fn compact_at_record(
    auto: bool,
    published_window: Option<u64>,
    policy: Option<&ContextPolicy>,
    profile: Option<&ModelProfile>,
) -> Option<CompactAtRecord> {
    match compact_at_tokens(auto, published_window, policy, profile) {
        CompactAtTokens::Unknown => None,
        CompactAtTokens::Disabled => Some(CompactAtRecord::Disabled),
        CompactAtTokens::At(tokens) => Some(CompactAtRecord::At { tokens }),
    }
}

/// The prompt size at which a request is compacted before it is sent.
///
/// Never more than leaves the reply room in the [`usable_window`]: at least
/// [`OUTPUT_MIN`], and the whole of `fixed_reserve` (at most a quarter of the
/// window), the output the provider will set aside that cannot be fitted
/// down (`0` when the cap is fitted to the room left, [`fit_output`]). With
/// a policy (`compact_at_percent`, which the caller passes only when it can
/// compact) it is also at most that share of the window and the window less
/// [`output_headroom`]. Without one it is only that hard limit, so a request
/// that can be sent is never stopped for a compaction that cannot run.
pub(crate) fn ceiling(
    window: u64,
    compact_at_percent: Option<u32>,
    reserve: u32,
    fixed_reserve: u32,
) -> u64 {
    let reply = u64::from(fixed_reserve)
        .min(window / 4)
        .max(u64::from(OUTPUT_MIN));
    let hard = usable_window(window).saturating_sub(reply);
    match compact_at_percent {
        Some(percent) => {
            let by_percent = window.saturating_mul(u64::from(percent.min(100))) / 100;
            by_percent
                .min(window.saturating_sub(output_headroom(window, reserve)))
                .min(hard)
        }
        None => hard,
    }
}

/// `cap` lowered to the room the prompt leaves in the [`usable_window`]. A
/// cap that already fits is returned as it is.
///
/// The result never makes prompt plus reply exceed the usable window, so it
/// can fall below [`OUTPUT_MIN`], and to `0` when the prompt fills the window.
/// Admission ([`ceiling`]) keeps [`OUTPUT_MIN`] free; a caller that gets less
/// has a request it must shorten or refuse.
pub(crate) fn fit_output(window: u64, cap: u32, prompt_tokens: usize) -> u32 {
    let room = usable_window(window).saturating_sub(prompt_tokens as u64);
    cap.min(u32::try_from(room).unwrap_or(u32::MAX))
}

/// The largest summary request that still leaves room for the summary itself:
/// the [`usable_window`] less the output budget. That budget is `output`, at
/// most [`RESERVE_MIN`] and a quarter of the usable window so a small window
/// still leaves room for the history, and at least [`OUTPUT_MIN`] (or
/// `output`, when lower). A request of this size gets the whole budget from
/// [`fit_output`], and the two together never exceed the window.
pub(crate) fn summary_room(window: u64, output: u32) -> u64 {
    let usable = usable_window(window);
    let output = u64::from(output);
    let reserve = output
        .min(RESERVE_MIN)
        .min(usable / 4)
        .max(output.min(u64::from(OUTPUT_MIN)));
    usable.saturating_sub(reserve)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: u64 = 262_144;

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

    #[test]
    fn headroom_is_the_reservation_but_at_least_the_floor() {
        assert_eq!(output_headroom(WINDOW, 32_768), 32_768);
        assert_eq!(output_headroom(WINDOW, 4_096), RESERVE_MIN);
        assert_eq!(output_headroom(WINDOW, 0), RESERVE_MIN);
    }

    #[test]
    fn headroom_gives_up_at_most_a_quarter_to_the_reservation() {
        assert_eq!(output_headroom(128_000, 64_000), 32_000);
    }

    #[test]
    fn a_small_window_keeps_no_floor() {
        assert_eq!(output_headroom(24_000, 0), 0);
    }

    #[test]
    fn ceiling_is_the_percentage_when_that_leaves_the_reservation() {
        assert_eq!(ceiling(WINDOW, Some(75), 32_768, 0), 196_608);
    }

    #[test]
    fn ceiling_leaves_the_reservation_even_at_a_high_percentage() {
        // 90% would be 235,929; the 32,768 reservation caps it lower.
        assert_eq!(ceiling(WINDOW, Some(90), 32_768, 0), WINDOW - 32_768);
    }

    #[test]
    fn ceiling_without_a_policy_only_keeps_the_minimum_reply() {
        // The reservation is fitted down instead of stopping the request.
        let hard = usable_window(WINDOW) - u64::from(OUTPUT_MIN);
        assert_eq!(ceiling(WINDOW, None, 32_768, 0), hard);
        assert_eq!(ceiling(WINDOW, None, 0, 0), hard);
    }

    #[test]
    fn ceiling_keeps_a_reservation_that_cannot_be_fitted() {
        // A provider that sets aside its configured cap whatever is asked.
        assert_eq!(
            ceiling(WINDOW, None, 32_768, 32_768),
            usable_window(WINDOW) - 32_768
        );
        assert_eq!(
            ceiling(WINDOW, None, u32::MAX, u32::MAX),
            usable_window(WINDOW) - WINDOW / 4
        );
    }

    #[test]
    fn ceiling_always_leaves_the_minimum_reply() {
        let small = 8_192;
        let hard = usable_window(small) - u64::from(OUTPUT_MIN);
        assert_eq!(ceiling(small, Some(100), 0, 0), hard);
        assert_eq!(
            fit_output(small, 4_096, ceiling(small, Some(100), 0, 0) as usize),
            OUTPUT_MIN
        );
    }

    #[test]
    fn a_huge_cap_does_not_empty_the_ceiling() {
        assert_eq!(
            ceiling(WINDOW, None, u32::MAX, 0),
            usable_window(WINDOW) - u64::from(OUTPUT_MIN)
        );
        assert!(ceiling(WINDOW, Some(85), u32::MAX, u32::MAX) > 0);
    }

    #[test]
    fn fit_output_leaves_a_cap_that_fits() {
        assert_eq!(fit_output(WINDOW, 32_768, 100_000), 32_768);
    }

    #[test]
    fn fit_output_lowers_the_cap_to_the_room_left() {
        let usable = WINDOW - WINDOW / 100;
        assert_eq!(
            u64::from(fit_output(WINDOW, 32_768, 240_000)),
            usable - 240_000
        );
    }

    #[test]
    fn fit_output_never_exceeds_the_room_left() {
        let usable = usable_window(WINDOW);
        assert_eq!(
            u64::from(fit_output(WINDOW, 32_768, (usable - 500) as usize)),
            500
        );
        assert_eq!(fit_output(WINDOW, 32_768, 300_000), 0);
    }

    #[test]
    fn summary_room_reserves_the_output_budget_up_to_the_floor() {
        let usable = usable_window(WINDOW);
        assert_eq!(summary_room(WINDOW, 8_192), usable - 8_192);
        assert_eq!(summary_room(WINDOW, 64_000), usable - RESERVE_MIN);
    }

    #[test]
    fn summary_room_never_empties_a_small_window() {
        let usable = usable_window(8_192);
        assert_eq!(summary_room(8_192, 2_048), usable - usable / 4);
        assert_eq!(summary_room(8_192, 1_000), usable - 1_000);
        let usable = usable_window(16_000);
        assert_eq!(summary_room(16_000, 16_000), usable - usable / 4);
    }

    #[test]
    fn summary_room_keeps_the_minimum_reply_on_a_tiny_window() {
        for (window, output) in [(2_048, 16_000), (3_000, 4_096), (1_500, 2_000)] {
            let prompt = summary_room(window, output);
            let reply = fit_output(window, output, prompt as usize);
            assert!(reply >= OUTPUT_MIN, "{window}: reply {reply}");
            assert!(prompt + u64::from(reply) <= window);
        }
        // A model that writes less than the minimum keeps only its own limit.
        let prompt = summary_room(2_048, 512);
        assert_eq!(fit_output(2_048, 512, prompt as usize), 512);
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
        let point = compact_at_tokens(
            true,
            Some(200_000),
            Some(&policy(Some(85), 200_000, None)),
            Some(&profile(true, 64_000)),
        );
        assert_eq!(point, CompactAtTokens::At(150_000));
    }

    #[test]
    fn compact_at_is_74_percent_when_the_reservation_cannot_be_fitted() {
        // Same numbers, unfitted reserve: 148,000 = 74%.
        assert_eq!(ceiling(200_000, Some(85), 64_000, 64_000), 148_000);
        let point = compact_at_tokens(
            true,
            Some(200_000),
            Some(&policy(Some(85), 200_000, None)),
            Some(&profile(false, 64_000)),
        );
        assert_eq!(point, CompactAtTokens::At(148_000));
    }

    #[test]
    fn compact_at_million_window_keeps_the_percentage() {
        assert_eq!(ceiling(1_000_000, Some(85), 64_000, 0), 850_000);
        let point = compact_at_tokens(
            true,
            Some(1_000_000),
            Some(&policy(Some(85), 1_000_000, None)),
            Some(&profile(true, 64_000)),
        );
        assert_eq!(point, CompactAtTokens::At(850_000));
    }

    #[test]
    fn compact_at_is_disabled_when_auto_is_off() {
        assert_eq!(
            compact_at_tokens(
                false,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                None
            ),
            CompactAtTokens::Disabled
        );
        assert_eq!(
            compact_at_record(false, None, None, None),
            Some(CompactAtRecord::Disabled)
        );
    }

    #[test]
    fn compact_at_is_unknown_without_a_window_or_profile() {
        assert_eq!(
            compact_at_tokens(true, None, None, Some(&profile(true, 64_000))),
            CompactAtTokens::Unknown
        );
        assert_eq!(
            compact_at_tokens(true, Some(0), None, Some(&profile(true, 64_000))),
            CompactAtTokens::Unknown
        );
        assert_eq!(
            compact_at_tokens(
                true,
                Some(200_000),
                Some(&policy(Some(85), 200_000, None)),
                None
            ),
            CompactAtTokens::Unknown
        );
        assert_eq!(compact_at_record(true, Some(200_000), None, None), None);
    }

    #[test]
    fn a_smaller_reserve_raises_the_point() {
        assert_eq!(ceiling(200_000, Some(85), 16_000, 0), 170_000);
        let point = compact_at_tokens(
            true,
            Some(200_000),
            Some(&policy(Some(85), 200_000, None)),
            Some(&profile(true, 16_000)),
        );
        assert_eq!(point, CompactAtTokens::At(170_000));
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
        let published = compact_at_tokens(true, Some(200_000), Some(&policy), Some(&profile));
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
            compact_at_tokens(true, Some(200_000), Some(&policy), Some(&profile)),
            CompactAtTokens::At(150_000)
        );
    }

    #[test]
    fn a_restricted_turn_does_not_publish_disabled() {
        let policy = policy(Some(85), 200_000, None);
        let profile = profile(true, 64_000);
        assert_eq!(
            compact_at_tokens(true, Some(200_000), Some(&policy), Some(&profile)),
            CompactAtTokens::At(150_000)
        );
        assert_eq!(
            compact_at_tokens(false, Some(200_000), Some(&policy), Some(&profile)),
            CompactAtTokens::Disabled
        );
    }
}
