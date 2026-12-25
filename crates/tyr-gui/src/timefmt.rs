//! How the viewer writes times. Every pane uses these, so a moment reads the same everywhere.

use base::{Duration, Timestamp};

/// `1:05.250`: time since the session started. This is what the timeline, the logs and the
/// plots show.
pub fn session(time: Timestamp, start: Timestamp) -> String {
    let ms = (time - start).as_nanos().div_euclid(1_000_000);
    let (sign, ms) = if ms < 0 { ("-", -ms) } else { ("", ms) };
    let (minutes, seconds, ms) = (ms / 60_000, ms / 1000 % 60, ms % 1000);
    if minutes >= 60 {
        format!("{sign}{}:{:02}:{seconds:02}.{ms:03}", minutes / 60, minutes % 60)
    } else {
        format!("{sign}{minutes}:{seconds:02}.{ms:03}")
    }
}

/// `08:24:02.250`: the time of day in UTC, for a timestamp on the stack's live clock, which
/// counts from 1970.
pub fn clock(time: Timestamp) -> String {
    let ms = time.as_nanos().div_euclid(1_000_000);
    let day_ms = ms.rem_euclid(86_400_000);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        day_ms / 3_600_000,
        day_ms / 60_000 % 60,
        day_ms / 1000 % 60,
        day_ms % 1000
    )
}

/// `2026-12-25 08:24`: date and time in UTC, to the minute.
pub fn date(time: Timestamp) -> String {
    let seconds = time.as_nanos().div_euclid(1_000_000_000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let second = seconds.rem_euclid(86_400);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", second / 3600, second / 60 % 60)
}

/// A length of time with a unit that fits it: `850 us`, `16.7 ms`, `120 ms`, `3.4 s`,
/// `2 min 05 s`.
pub fn span(duration: Duration) -> String {
    let ns = duration.as_nanos();
    let abs = ns.unsigned_abs();
    let sign = if ns < 0 { "-" } else { "" };
    match abs {
        0..1_000_000 => format!("{sign}{} us", abs / 1000),
        // Tick periods and durations live here, and 16.7 ms is not 16 ms.
        1_000_000..100_000_000 => format!("{sign}{:.1} ms", abs as f64 / 1e6),
        100_000_000..1_000_000_000 => format!("{sign}{} ms", abs / 1_000_000),
        1_000_000_000..60_000_000_000 => format!("{sign}{:.1} s", abs as f64 / 1e9),
        _ => format!("{sign}{} min {:02} s", abs / 60_000_000_000, abs / 1_000_000_000 % 60),
    }
}

/// `1.2 GB`, in powers of 1000 as file managers show them.
pub fn bytes(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.1} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

/// Year, month and day of a number of days since 1970-01-01, in the Gregorian calendar.
///
/// Counts years from March, so that the leap day is the last of its year, and in cycles of
/// 400 years, which all have the same length.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    const CYCLE: i64 = 400 * 365 + 97;
    /// From 0000-03-01 to 1970-01-01.
    const TO_1970: i64 = 719_468;
    let days = days + TO_1970;
    let day_of_cycle = days.rem_euclid(CYCLE);
    let year_of_cycle =
        (day_of_cycle - day_of_cycle / 1460 + day_of_cycle / 36_524 - day_of_cycle / (CYCLE - 1)) / 365;
    let day_of_year = day_of_cycle - (365 * year_of_cycle + year_of_cycle / 4 - year_of_cycle / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let (month, next_year) = if month < 10 { (month + 3, 0) } else { (month - 9, 1) };
    (days.div_euclid(CYCLE) * 400 + year_of_cycle + next_year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_time_counts_from_the_start() {
        let start = Timestamp::from_nanos(5_000_000_000);
        let at = |ms: i64| start + Duration::from_millis(ms);
        assert_eq!(session(at(0), start), "0:00.000");
        assert_eq!(session(at(65_250), start), "1:05.250");
        assert_eq!(session(at(3_600_000 + 61_001), start), "1:01:01.001");
        assert_eq!(session(at(-1500), start), "-0:01.500");
    }

    #[test]
    fn the_clock_and_the_date_are_in_utc() {
        // Checked with `date -u -d @1798187042`.
        let time = Timestamp::from_nanos(1_798_187_042_250_000_000);
        assert_eq!(clock(time), "08:24:02.250");
        assert_eq!(date(time), "2026-12-25 08:24");
        assert_eq!(date(Timestamp::from_nanos(951_782_400_000_000_000)), "2000-02-29 00:00");
        assert_eq!(date(Timestamp::from_nanos(-1)), "1969-12-31 23:59");
    }

    #[test]
    fn a_span_has_the_unit_that_fits_it() {
        assert_eq!(span(Duration::from_micros(850)), "850 us");
        assert_eq!(span(Duration::from_micros(16_667)), "16.7 ms");
        assert_eq!(span(Duration::from_millis(120)), "120 ms");
        assert_eq!(span(Duration::from_millis(3400)), "3.4 s");
        assert_eq!(span(Duration::from_secs(125)), "2 min 05 s");
        assert_eq!(span(-Duration::from_millis(12)), "-12.0 ms");
    }

    #[test]
    fn a_size_is_in_powers_of_1000() {
        assert_eq!(bytes(999), "999 B");
        assert_eq!(bytes(1_200_000_000), "1.2 GB");
    }
}
