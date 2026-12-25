//! Plotting values over time.
//!
//! ```
//! # use base::Vec2;
//! use record::plot;
//!
//! plot!("ball velocity", Vec2::new(1.0, 2.0));
//! for robot in 0..11 {
//!     plot!("robot speed"[robot], 0.5);
//! }
//! ```

use crate::item::{KIND_PLOT, PlotValue, SiteKind, plot_aux, write_plot};
use crate::sink::{self, Token};

/// `plot!("name", value)` adds a sample to the series `name`, and `plot!("name"[index],
/// value)` to one of a family of series, such as one per robot. The value is a number, a
/// `bool`, a `Vec2` or a `Vec3`, and is evaluated only while the call site is on, so it must be
/// free of side effects.
///
/// The name is a literal and belongs to the call site, so a sample carries no text. Call
/// sites that use the same name feed the same series; within one file they are one site.
#[macro_export]
macro_rules! plot {
    ($name:literal, $value:expr $(,)?) => {
        if let Some(site) = $crate::plot::site($name) {
            $crate::plot::sample(site, None, $value.into());
        }
    };
    ($name:literal [$index:expr], $value:expr $(,)?) => {
        if let Some(site) = $crate::plot::site($name) {
            $crate::plot::sample(site, Some($index), $value.into());
        }
    };
}

#[doc(hidden)]
#[inline]
#[track_caller]
pub fn site(name: &'static str) -> Option<Token> {
    sink::site(SiteKind::Plot, name)
}

#[doc(hidden)]
pub fn sample(site: Token, index: Option<usize>, value: PlotValue) {
    sink::push(KIND_PLOT, plot_aux(value), site, |out| write_plot(out, index, value));
}
