//! The semantics of the `calendar` module's primitives on `date`
//! (ADR 0061 decision 8), on the canonical `YYYY-MM-DD` text storage
//! holds.  `date_in` needs the time zone database, so it lives in the
//! runtime; these need nothing but the proleptic Gregorian calendar.

use mensura_syntax::temporal::{civil_date, date_parts, date_to_days, days_to_date, month_length};

use crate::math::Outcome;

/// Why `function`'s result is unrepresentable.
fn out_of_range(function: &str) -> String {
    format!("`calendar.{function}` leaves the representable dates (years 0001-9999)")
}

/// The year, month (1 to 12), and day of the month of a canonical date.
pub fn parts(date: &str) -> Result<(i64, i64, i64), String> {
    date_parts(date)
}

/// `n` days after `date` (before, for a negative `n`).
pub fn add_days(n: i64, date: &str) -> Result<Outcome<String>, String> {
    let days = date_to_days(date)?;
    Ok(match days.checked_add(n).and_then(days_to_date) {
        Some(d) => Outcome::Value(d),
        None => Outcome::Unrepresentable(out_of_range("add_days")),
    })
}

/// `n` months after `date`, the day clamped to the target month's last:
/// January 31 plus one month is February 28 or 29.
pub fn add_months(n: i64, date: &str) -> Result<Outcome<String>, String> {
    let (y, m, d) = date_parts(date)?;
    let Some(total) = (y * 12 + m - 1).checked_add(n) else {
        return Ok(Outcome::Unrepresentable(out_of_range("add_months")));
    };
    let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) + 1);
    if !(1..=9999).contains(&ny) {
        return Ok(Outcome::Unrepresentable(out_of_range("add_months")));
    }
    let nd = d.min(month_length(ny, nm));
    Ok(match civil_date(ny, nm, nd) {
        Some(s) => Outcome::Value(s),
        None => Outcome::Unrepresentable(out_of_range("add_months")),
    })
}

/// The days from `a` to `b`, negative when `b` is earlier (ADR 0073): the
/// inverse of [`add_days`].  The date range bounds it far inside `int`.
pub fn days_between(a: &str, b: &str) -> Result<i64, String> {
    Ok(date_to_days(b)? - date_to_days(a)?)
}

/// The hour (0 to 23), minute, and second (0 to 59) of a canonical
/// `datetime`, and its day as a canonical date.
pub fn clock_parts(datetime: &str) -> Result<(i64, i64, i64, String), String> {
    let c = mensura_syntax::temporal::datetime_parts(datetime)?;
    let day = civil_date(c.year, c.month, c.day).ok_or("a datetime's day is a date")?;
    Ok((c.hour, c.minute, c.second, day))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_between_inverts_add_days() {
        for (a, b, n) in [
            ("2024-02-28", "2024-03-01", 2),
            ("2023-02-28", "2023-03-01", 1),
            ("2000-02-28", "2000-03-01", 2),
            ("1900-02-28", "1900-03-01", 1),
            ("2026-03-14", "2026-03-14", 0),
            ("2026-03-14", "2025-03-14", -365),
            ("0001-01-01", "9999-12-31", 3_652_058),
        ] {
            assert_eq!(days_between(a, b), Ok(n), "{a} {b}");
            assert_eq!(add_days(n, a), Ok(Outcome::Value(b.to_string())), "{a} {n}");
        }
    }

    #[test]
    fn a_datetime_has_a_clock_and_a_day() {
        assert_eq!(
            clock_parts("2024-02-29T23:07:05.999"),
            Ok((23, 7, 5, "2024-02-29".to_string()))
        );
        assert!(clock_parts("2024-02-29").is_err());
    }

    #[test]
    fn day_and_month_arithmetic() {
        let v = |s: &str| Ok(Outcome::Value(s.to_string()));
        assert_eq!(add_days(1, "2024-02-28"), v("2024-02-29"));
        assert_eq!(add_days(-1, "2024-03-01"), v("2024-02-29"));
        assert_eq!(add_days(366, "2024-01-01"), v("2025-01-01"));
        assert_eq!(add_months(1, "2025-01-31"), v("2025-02-28"));
        assert_eq!(add_months(1, "2024-01-31"), v("2024-02-29"));
        assert_eq!(add_months(-13, "2024-03-15"), v("2023-02-15"));
        assert_eq!(add_months(12, "2024-02-29"), v("2025-02-28"));
        for out in [
            add_days(1, "9999-12-31"),
            add_days(-1, "0001-01-01"),
            add_days(i64::MAX, "2024-01-01"),
            add_months(1, "9999-12-01"),
            add_months(i64::MIN, "2024-01-01"),
        ] {
            assert!(matches!(out, Ok(Outcome::Unrepresentable(_))), "{out:?}");
        }
    }
}
