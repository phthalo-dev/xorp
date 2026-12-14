//! A drawn usage bar: a rounded track with its used part filled, for the
//! storage and server pages' rows.

use gpui::{Div, Hsla, ParentElement, Styled, div, px, relative};

/// The bar's thickness.
pub const METER_HEIGHT: f32 = 6.;

/// The part of `total` that `used` is, in 0–1; `None` without both
/// figures or with a zero total.
pub fn fraction(used: Option<u64>, total: Option<u64>) -> Option<f32> {
    let (used, total) = (used?, total.filter(|t| *t > 0)?);
    Some((used as f64 / total as f64).clamp(0., 1.) as f32)
}

/// A `width`-wide bar on `track`, its first `fraction` (clamped to 0–1)
/// filled with `fill`. Any use above zero shows at least a sliver.
pub fn meter(fraction: f32, width: f32, fill: Hsla, track: Hsla) -> Div {
    let fraction = fraction.clamp(0., 1.);
    let bar = div().h_full().rounded_full().bg(fill);
    let bar = if fraction > 0. {
        bar.w(relative(fraction)).min_w(px(METER_HEIGHT))
    } else {
        bar.w(px(0.))
    };
    div()
        .flex_none()
        .w(px(width))
        .h(px(METER_HEIGHT))
        .rounded_full()
        .bg(track)
        .overflow_hidden()
        .child(bar)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_of_total() {
        assert_eq!(fraction(Some(1), Some(4)), Some(0.25));
        assert_eq!(fraction(Some(5), Some(4)), Some(1.));
        assert_eq!(fraction(Some(1), Some(0)), None);
        assert_eq!(fraction(None, Some(4)), None);
        assert_eq!(fraction(Some(1), None), None);
    }
}
