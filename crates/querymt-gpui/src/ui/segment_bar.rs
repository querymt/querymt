//! The segmented progress bar: one capsule cut into sections, rounded only at
//! its two ends, with small gaps between the sections. The quick panel's
//! session bar and the stepped question card draw it.

use super::kit::rpx;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{Div, Styled};

/// Gap between the sections of a bar of `n` sections: tighter when there are many.
const fn gap(n: usize) -> f32 {
    if n <= 12 { 2. } else { 1. }
}

/// The row that holds a bar of `n` sections, as wide as its parent.
pub(crate) fn track(n: usize) -> Div {
    h_flex().w_full().gap(rpx(gap(n)))
}

/// Round section `i` of `n` where it ends the bar: the first on the left, the
/// last on the right, so the sections read as one capsule.
pub(crate) fn round_ends<E: Styled + FluentBuilder>(el: E, i: usize, n: usize) -> E {
    el.when(i == 0, Styled::rounded_l_full)
        .when(i + 1 == n, Styled::rounded_r_full)
}
