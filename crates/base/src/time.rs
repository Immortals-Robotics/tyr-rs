//! Time as data. Only the shell reads a clock; everything else sees these two types.
//!
//! Arithmetic and conversions saturate at the ends of the `i64` range, so a wire value cannot
//! panic a tick and `now + Duration::MAX` is a deadline that never passes.

use core::fmt;
use core::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

/// A point in time: nanoseconds on the stack's clock.
///
/// The live shell's clock is monotonic and starts at the Unix time of process start, so a
/// value reads as a date but never steps backwards. Replay and the simulator supply their own.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Timestamp(i64);

/// A signed span of time in nanoseconds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Duration(i64);

impl Timestamp {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(i64::MAX);

    pub const fn from_nanos(ns: i64) -> Self {
        Self(ns)
    }
    /// For wire formats that carry seconds as a double (SSL vision capture times).
    pub fn from_secs_f64(s: f64) -> Self {
        Self(secs_to_nanos(s))
    }
    pub const fn as_nanos(self) -> i64 {
        self.0
    }
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 * 1e-9
    }
}

/// Converts whole seconds and the fraction separately. A Unix time in nanoseconds needs 61
/// bits and a double has 53, so `s * 1e9` alone is off by up to 128 ns. NaN gives zero.
fn secs_to_nanos(s: f64) -> i64 {
    let whole = s.trunc();
    // `as` saturates and turns NaN, here also the fraction of an infinity, into zero.
    (whole as i64).saturating_mul(1_000_000_000).saturating_add(((s - whole) * 1e9).round() as i64)
}

impl Duration {
    pub const ZERO: Self = Self(0);
    pub const MAX: Self = Self(i64::MAX);

    pub const fn from_nanos(ns: i64) -> Self {
        Self(ns)
    }
    pub const fn from_micros(us: i64) -> Self {
        Self(us.saturating_mul(1_000))
    }
    pub const fn from_millis(ms: i64) -> Self {
        Self(ms.saturating_mul(1_000_000))
    }
    pub const fn from_secs(s: i64) -> Self {
        Self(s.saturating_mul(1_000_000_000))
    }
    pub fn from_secs_f64(s: f64) -> Self {
        Self(secs_to_nanos(s))
    }
    pub fn from_secs_f32(s: f32) -> Self {
        Self::from_secs_f64(s as f64)
    }
    pub const fn as_nanos(self) -> i64 {
        self.0
    }
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 * 1e-9
    }
    /// Seconds as `f32`, the form control code multiplies speeds by.
    pub fn as_secs_f32(self) -> f32 {
        self.as_secs_f64() as f32
    }
    pub fn as_millis_f32(self) -> f32 {
        (self.0 as f64 * 1e-6) as f32
    }
    pub const fn abs(self) -> Self {
        Self(self.0.saturating_abs())
    }
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    /// Parses `"300ms"`, `"0.3s"`, `"50us"`, `"10ns"`, `"2min"`. A unit is required, so a
    /// config value can never be read in the wrong one. A number without a decimal point is
    /// read exactly; one with it goes through `f64` and is rounded to a nanosecond.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let split = text.find(|c: char| c.is_ascii_alphabetic())?;
        let (number, unit) = text.split_at(split);
        let number = number.trim();
        let nanos_per_unit: i64 = match unit {
            "ns" => 1,
            "us" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "min" => 60_000_000_000,
            _ => return None,
        };
        if !number.contains('.') {
            return number.parse::<i64>().ok()?.checked_mul(nanos_per_unit).map(Self);
        }
        let nanos = number.parse::<f64>().ok()? * nanos_per_unit as f64;
        (nanos.abs() < i64::MAX as f64).then(|| Self(nanos.round() as i64))
    }
}

/// Prints the largest unit that keeps the value a whole number, so `parse` reads it back exactly.
impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ns = self.0;
        match ns {
            0 => write!(f, "0s"),
            _ if ns % 1_000_000_000 == 0 => write!(f, "{}s", ns / 1_000_000_000),
            _ if ns % 1_000_000 == 0 => write!(f, "{}ms", ns / 1_000_000),
            _ if ns % 1_000 == 0 => write!(f, "{}us", ns / 1_000),
            _ => write!(f, "{ns}ns"),
        }
    }
}

impl fmt::Debug for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.6}s", self.as_secs_f64())
    }
}

impl fmt::Debug for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Sub for Timestamp {
    type Output = Duration;
    fn sub(self, rhs: Self) -> Duration {
        Duration(self.0.saturating_sub(rhs.0))
    }
}
impl Add<Duration> for Timestamp {
    type Output = Self;
    fn add(self, rhs: Duration) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }
}
impl Sub<Duration> for Timestamp {
    type Output = Self;
    fn sub(self, rhs: Duration) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}
impl AddAssign<Duration> for Timestamp {
    fn add_assign(&mut self, rhs: Duration) {
        *self = *self + rhs;
    }
}
impl SubAssign<Duration> for Timestamp {
    fn sub_assign(&mut self, rhs: Duration) {
        *self = *self - rhs;
    }
}

impl Add for Duration {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }
}
impl Sub for Duration {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}
impl AddAssign for Duration {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}
impl SubAssign for Duration {
    fn sub_assign(&mut self, rhs: Self) {
        *self = *self - rhs;
    }
}
impl Neg for Duration {
    type Output = Self;
    fn neg(self) -> Self {
        Self(self.0.saturating_neg())
    }
}
impl Mul<f64> for Duration {
    type Output = Self;
    fn mul(self, rhs: f64) -> Self {
        Self((self.0 as f64 * rhs).round() as i64)
    }
}
impl Mul<i64> for Duration {
    type Output = Self;
    fn mul(self, rhs: i64) -> Self {
        Self(self.0.saturating_mul(rhs))
    }
}
impl Div<f64> for Duration {
    type Output = Self;
    fn div(self, rhs: f64) -> Self {
        Self((self.0 as f64 / rhs).round() as i64)
    }
}
/// The ratio of two spans.
impl Div for Duration {
    type Output = f64;
    fn div(self, rhs: Self) -> f64 {
        self.0 as f64 / rhs.0 as f64
    }
}

/// Year, month (1 to 12) and day (1 to 31) of a number of days since 1970-01-01, in UTC and the
/// Gregorian calendar, which also counts for the dates before it was introduced.
///
/// Counts years from March, so that the leap day is the last of its year, and in cycles of
/// 400 years, which all have the same length.
pub const fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let days = days as i64 + TO_1970;
    let day_of_cycle = days.rem_euclid(CYCLE);
    // Takes the leap days out: one every 4 years, but not every 100, but every 400.
    let year_of_cycle =
        (day_of_cycle - day_of_cycle / 1460 + day_of_cycle / 36_524 - day_of_cycle / (CYCLE - 1)) / 365;
    let day_of_year = day_of_cycle - (365 * year_of_cycle + year_of_cycle / 4 - year_of_cycle / 100);
    // March is 0. Five months in a row always have 153 days.
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let (month, next_year) = if month < 10 { (month + 3, 0) } else { (month - 9, 1) };
    let year = days.div_euclid(CYCLE) * 400 + year_of_cycle + next_year;
    (year as i32, month as u32, day as u32)
}

/// The inverse of [`civil_from_days`]. `None` for a date that does not exist, such as
/// 2100-02-29, and for one whose number of days does not fit.
pub fn days_from_civil(year: i32, month: u32, day: u32) -> Option<i32> {
    // March is 0, and January and February belong to the year before.
    let (march_month, last_year) = if month > 2 { (month as i64 - 3, 0) } else { (month as i64 + 9, 1) };
    let march_year = year as i64 - last_year;
    let year_of_cycle = march_year.rem_euclid(400);
    let day_of_year = (153 * march_month + 2) / 5 + day as i64 - 1;
    let day_of_cycle = 365 * year_of_cycle + year_of_cycle / 4 - year_of_cycle / 100 + day_of_year;
    let days = i32::try_from(march_year.div_euclid(400) * CYCLE + day_of_cycle - TO_1970).ok()?;
    // A month or day that is out of range lands on another date.
    (civil_from_days(days) == (year, month, day)).then_some(days)
}

/// Days in 400 years.
const CYCLE: i64 = 400 * 365 + 97;
/// Days from 0000-03-01 to 1970-01-01.
const TO_1970: i64 = 719_468;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_dates() {
        // Checked with `date -u -d <date> +%s`.
        for (days, date) in [
            (0, (1970, 1, 1)),
            (-1, (1969, 12, 31)),
            (-25_509, (1900, 2, 28)),
            (-25_508, (1900, 3, 1)),
            (11_016, (2000, 2, 29)),
            (11_017, (2000, 3, 1)),
            (19_782, (2024, 2, 29)),
            (47_540, (2100, 2, 28)),
            (47_541, (2100, 3, 1)),
        ] {
            assert_eq!(civil_from_days(days), date);
            let (year, month, day) = date;
            assert_eq!(days_from_civil(year, month, day), Some(days));
        }
        let day_of = |time: Timestamp| time.as_nanos().div_euclid(86_400_000_000_000) as i32;
        assert_eq!(civil_from_days(day_of(Timestamp::MAX)), (2262, 4, 11));
        assert_eq!(civil_from_days(day_of(Timestamp::from_nanos(i64::MIN))), (1677, 9, 21));
    }

    #[test]
    fn every_day_follows_the_one_before() {
        let is_leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let (mut year, mut month, mut day) = (1600, 1, 1);
        // 1600-01-01 to beyond 2400, every day.
        for days in -135_140..160_000 {
            assert_eq!(civil_from_days(days), (year, month, day));
            assert_eq!(days_from_civil(year, month, day), Some(days));
            let length = match month {
                2 => 28 + u32::from(is_leap(year)),
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            day += 1;
            if day > length {
                assert_eq!(days_from_civil(year, month, day), None);
                (month, day) = (month + 1, 1);
            }
            if month > 12 {
                (year, month) = (year + 1, 1);
            }
        }
    }

    #[test]
    fn dates_that_do_not_exist_or_do_not_fit() {
        for (year, month, day) in [
            (2100, 2, 29),
            (2024, 2, 30),
            (2024, 4, 31),
            (2024, 0, 1),
            (2024, 13, 1),
            (2024, 1, 0),
            (2024, u32::MAX, u32::MAX),
            (i32::MAX, 1, 1),
            (i32::MIN, 1, 1),
        ] {
            assert_eq!(days_from_civil(year, month, day), None, "{year}-{month}-{day}");
        }
        for days in [i32::MIN, i32::MIN + 1, i32::MAX] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), Some(days));
        }
    }

    #[test]
    fn arithmetic() {
        let t0 = Timestamp::from_nanos(1_000);
        let t1 = t0 + Duration::from_micros(2);
        assert_eq!(t1.as_nanos(), 3_000);
        assert_eq!(t1 - t0, Duration::from_nanos(2_000));
        assert_eq!(t0 - t1, -Duration::from_nanos(2_000));
        assert_eq!(Duration::from_millis(10) / Duration::from_millis(4), 2.5);
        assert_eq!(Duration::from_millis(10) * 0.5, Duration::from_millis(5));
        assert_eq!(Duration::from_secs_f64(0.01).as_secs_f32(), 0.01);
    }

    #[test]
    fn wire_seconds_round_to_the_nearest_nanosecond() {
        let t = Timestamp::from_secs_f64(1_700_000_000.25);
        assert_eq!(t.as_nanos(), 1_700_000_000_250_000_000);
        assert_eq!(Timestamp::from_secs_f64(t.as_secs_f64()), t);
    }

    #[test]
    fn seconds_out_of_range_saturate() {
        for (secs, nanos) in [
            (1e10, i64::MAX),
            (f64::MAX, i64::MAX),
            (f64::INFINITY, i64::MAX),
            (-1e10, i64::MIN),
            (f64::NEG_INFINITY, i64::MIN),
            (f64::NAN, 0),
        ] {
            assert_eq!(Timestamp::from_secs_f64(secs).as_nanos(), nanos, "{secs}");
            assert_eq!(Duration::from_secs_f64(secs).as_nanos(), nanos, "{secs}");
            assert_eq!(Duration::from_secs_f32(secs as f32).as_nanos(), nanos, "{secs}");
        }
        assert_eq!(Timestamp::from_secs_f64(-0.25).as_nanos(), -250_000_000);
    }

    #[test]
    fn arithmetic_saturates() {
        let now = Timestamp::from_nanos(1_700_000_000_000_000_000);
        let (first, lowest) = (Timestamp::from_nanos(i64::MIN), Duration::from_nanos(i64::MIN));
        assert_eq!(now + Duration::MAX, Timestamp::MAX);
        assert_eq!(first - Duration::MAX, first);
        assert_eq!(now - first, Duration::MAX);
        assert_eq!(first - now, lowest);
        let mut time = now;
        time += Duration::MAX;
        assert_eq!(time, Timestamp::MAX);
        time = first;
        time -= Duration::MAX;
        assert_eq!(time, first);

        assert_eq!(Duration::MAX + Duration::MAX, Duration::MAX);
        assert_eq!(lowest - Duration::MAX, lowest);
        let mut span = Duration::MAX;
        span += Duration::MAX;
        assert_eq!(span, Duration::MAX);
        span = lowest;
        span -= Duration::MAX;
        assert_eq!(span, lowest);
        assert_eq!(-lowest, Duration::MAX);
        assert_eq!(lowest.abs(), Duration::MAX);
        assert_eq!(Duration::MAX * 2_i64, Duration::MAX);
        assert_eq!(Duration::MAX * -2.0, lowest);
        assert_eq!(Duration::MAX / 0.5, Duration::MAX);
        for make in [Duration::from_micros, Duration::from_millis, Duration::from_secs] {
            assert_eq!(make(i64::MAX), Duration::MAX);
            assert_eq!(make(i64::MIN), lowest);
        }
    }

    #[test]
    fn parse_and_display_round_trip() {
        for (text, ns) in
            [("0s", 0), ("300ms", 300_000_000), ("2s", 2_000_000_000), ("50us", 50_000), ("7ns", 7)]
        {
            let d = Duration::parse(text).unwrap();
            assert_eq!(d.as_nanos(), ns, "{text}");
            assert_eq!(d.to_string(), text);
        }
        assert_eq!(Duration::parse("0.3s"), Some(Duration::from_millis(300)));
        assert_eq!(Duration::parse(" 1.5 ms "), Some(Duration::from_micros(1500)));
        assert_eq!(Duration::parse("2min"), Some(Duration::from_secs(120)));
        assert_eq!(Duration::parse("-20ms"), Some(-Duration::from_millis(20)));
        // Above 2^53 ns an `f64` cannot hold every value.
        for ns in [(1 << 53) + 1, i64::MAX, i64::MIN] {
            let d = Duration::from_nanos(ns);
            assert_eq!(Duration::parse(&d.to_string()), Some(d));
        }
        let huge = "9".repeat(400);
        let too_long = [format!("{huge}s"), format!("{huge}.0s"), format!("-{huge}.0s")];
        let bad = ["", "12", "ms", ".s", "3 parsecs", "1e400s", "nans", "9223372037s", "9223372037.0s"];
        for bad in bad.into_iter().chain(too_long.iter().map(String::as_str)) {
            assert_eq!(Duration::parse(bad), None, "{bad:?}");
        }
    }
}
