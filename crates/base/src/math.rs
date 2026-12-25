//! Scalar maths that every crate routes through.
//!
//! `sin`, `cos`, `ln` and friends in std differ in the last bit between platforms and Rust
//! versions, and golden hashes depend on them. Module crates may not call the std methods
//! (clippy bans them there); they call these, so one edit here can switch the whole stack to
//! a bit-identical implementation. `sqrt`, `abs`, `floor` and plain arithmetic are exact
//! everywhere and are called directly.

pub use core::f32::consts::{FRAC_PI_2, PI, TAU};

#[inline]
pub fn sin(x: f32) -> f32 {
    x.sin()
}
#[inline]
pub fn cos(x: f32) -> f32 {
    x.cos()
}
/// `(sin, cos)`.
#[inline]
pub fn sin_cos(x: f32) -> (f32, f32) {
    x.sin_cos()
}
#[inline]
pub fn tan(x: f32) -> f32 {
    x.tan()
}
#[inline]
pub fn asin(x: f32) -> f32 {
    x.asin()
}
#[inline]
pub fn acos(x: f32) -> f32 {
    x.acos()
}
#[inline]
pub fn atan2(y: f32, x: f32) -> f32 {
    y.atan2(x)
}
#[inline]
pub fn exp(x: f32) -> f32 {
    x.exp()
}
#[inline]
pub fn ln(x: f32) -> f32 {
    x.ln()
}
#[inline]
pub fn powf(x: f32, y: f32) -> f32 {
    x.powf(y)
}

/// The same functions for `f64` (vision's filters and fits).
pub mod f64 {
    #[inline]
    pub fn sin(x: f64) -> f64 {
        x.sin()
    }
    #[inline]
    pub fn cos(x: f64) -> f64 {
        x.cos()
    }
    #[inline]
    pub fn sin_cos(x: f64) -> (f64, f64) {
        x.sin_cos()
    }
    #[inline]
    pub fn tan(x: f64) -> f64 {
        x.tan()
    }
    #[inline]
    pub fn asin(x: f64) -> f64 {
        x.asin()
    }
    #[inline]
    pub fn acos(x: f64) -> f64 {
        x.acos()
    }
    #[inline]
    pub fn atan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }
    #[inline]
    pub fn exp(x: f64) -> f64 {
        x.exp()
    }
    #[inline]
    pub fn ln(x: f64) -> f64 {
        x.ln()
    }
    #[inline]
    pub fn powf(x: f64, y: f64) -> f64 {
        x.powf(y)
    }
}
