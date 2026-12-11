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

#[cfg(test)]
mod tests {
    use super::*;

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
