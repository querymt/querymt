//! Pure token-budget arithmetic for fitting model requests and summaries.

/// The minimum reply reservation on a window large enough to spare it.
const RESERVE_MIN: u64 = 16_000;

/// The least room a normal request must leave for a reply.
pub const OUTPUT_MIN: u32 = 1_024;

/// Share of the window, in percent, left unused to allow for provider counting
/// overhead (chat templates, tool schemas, etc.).
const WINDOW_HEADROOM_PERCENT: u64 = 1;

/// Room kept free for the reply: the reservation (at most a quarter of the
/// window, a larger one is fitted down instead) and never less than
/// [`RESERVE_MIN`] on a window that can spare it.
fn output_headroom(window: u64, reserve: u32) -> u64 {
    let floor = if window >= 2 * RESERVE_MIN {
        RESERVE_MIN
    } else {
        0
    };
    floor.max(u64::from(reserve).min(window / 4))
}

/// The window left for prompt and reply after allowing for provider overhead.
pub fn usable_window(window: u64) -> u64 {
    window - window * WINDOW_HEADROOM_PERCENT / 100
}

/// The prompt size at which a request must compact before it is sent.
///
/// The hard ceiling leaves at least [`OUTPUT_MIN`] or the fixed reservation
/// (up to a quarter of the window), whichever is larger. Pass `0` for
/// `fixed_reserve` when the reservation can be fitted down. If the caller
/// supplies a compaction percentage, the ceiling is also bounded by that
/// share of the window and the normal reply headroom.
pub fn ceiling(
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
/// The result can fall below [`OUTPUT_MIN`], and to `0` when the prompt fills
/// the window. Admission ([`ceiling`]) keeps [`OUTPUT_MIN`] free; a caller that
/// gets less has a request it must shorten or refuse.
pub fn fit_output(window: u64, cap: u32, prompt_tokens: usize) -> u32 {
    let room = usable_window(window).saturating_sub(prompt_tokens as u64);
    cap.min(u32::try_from(room).unwrap_or(u32::MAX))
}

/// The largest summary prompt that still leaves room for the summary itself.
/// The output budget is `output`, at most [`RESERVE_MIN`] and a quarter of the
/// usable window, and at least [`OUTPUT_MIN`] (or `output`, when lower).
pub fn summary_room(window: u64, output: u32) -> u64 {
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
}
