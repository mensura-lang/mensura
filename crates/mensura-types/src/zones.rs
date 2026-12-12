//! Time zones for the `calendar` module (ADR 0061 decision 8, ADR 0073).
//!
//! The zone database is the one the toolchain bundles (`jiff-tzdb`), never
//! the machine's, so the checker and the evaluator read the same table: a
//! const zone the checker accepts is one the evaluator finds.

use mensura_syntax::temporal::{WallClock, datetime_parts, instant_to_ms, ms_to_instant};

use crate::math::Outcome;

/// The bundled zone a name denotes, matched as the database matches it
/// (ASCII case-insensitively): its canonical name and its TZif data.
pub fn lookup(name: &str) -> Option<(&'static str, &'static [u8])> {
    jiff_tzdb::get(name)
}

/// Every zone name the bundled database knows, for suggestions.
pub fn names() -> impl Iterator<Item = &'static str> {
    jiff_tzdb::available()
}

/// Whether a zone's offset is fixed by definition, so that every wall
/// clock reading names exactly one moment in it: `UTC`, `GMT`, and the
/// `Etc/` zones.  Not "a zone with no clock change in the database": a
/// later database may give a real region clock changes (ADR 0073).
pub fn is_fixed_offset(canonical: &str) -> bool {
    matches!(canonical, "UTC" | "GMT") || canonical.starts_with("Etc/")
}

fn zone(name: &str) -> Result<Option<jiff::tz::TimeZone>, String> {
    let Some((canonical, tzif)) = lookup(name) else {
        return Ok(None);
    };
    jiff::tz::TimeZone::tzif(canonical, tzif)
        .map(Some)
        .map_err(|e| format!("the bundled zone `{canonical}` is unreadable: {e}"))
}

fn timestamp(instant: &str) -> Result<jiff::Timestamp, String> {
    let ms = instant_to_ms(instant)?;
    jiff::Timestamp::from_millisecond(ms).map_err(|e| format!("instant out of range: {e}"))
}

/// The wall clock at a canonical instant in a zone, as a canonical
/// `datetime`.  Undefined for an unknown zone; unrepresentable outside
/// years 0001-9999.
pub fn datetime_in(name: &str, instant: &str) -> Result<Outcome<String>, String> {
    let Some(tz) = zone(name)? else {
        return Ok(Outcome::Undefined(format!(
            "`{name}` is not a known time zone"
        )));
    };
    // The zone database's range ends a day short of 9999-12-31, so an
    // instant past it has no wall clock this toolchain can compute.
    let Ok(ts) = timestamp(instant) else {
        return Ok(Outcome::Unrepresentable(
            "`calendar.datetime_in` leaves the years the zone database covers".into(),
        ));
    };
    let offset_ms = i64::from(tz.to_offset(ts).seconds()) * 1000;
    Ok(match WallClock::from_ms(ts.as_millisecond() + offset_ms) {
        Some(clock) => Outcome::Value(clock.canonical()),
        None => Outcome::Unrepresentable(
            "`calendar.datetime_in` leaves the representable years 0001-9999".into(),
        ),
    })
}

/// The moment a zone's clock reads a canonical `datetime`.  Undefined for
/// an unknown zone, and for a reading the clock skips (a gap) or shows
/// twice (a fold): one has no moment and the other two.
pub fn instant_in(name: &str, datetime: &str) -> Result<Outcome<String>, String> {
    let Some(tz) = zone(name)? else {
        return Ok(Outcome::Undefined(format!(
            "`{name}` is not a known time zone"
        )));
    };
    let clock = datetime_parts(datetime)?;
    let narrow = |v: i64| i8::try_from(v).map_err(|_| format!("`{datetime}` is out of range"));
    let civil = jiff::civil::DateTime::new(
        i16::try_from(clock.year).map_err(|_| format!("`{datetime}` is out of range"))?,
        narrow(clock.month)?,
        narrow(clock.day)?,
        narrow(clock.hour)?,
        narrow(clock.minute)?,
        narrow(clock.second)?,
        i32::try_from(clock.milli * 1_000_000).expect("under a second"),
    )
    .map_err(|e| format!("`{datetime}` is not a civil date-time: {e}"))?;
    let offset = match tz.to_ambiguous_timestamp(civil).offset() {
        jiff::tz::AmbiguousOffset::Unambiguous { offset } => offset,
        jiff::tz::AmbiguousOffset::Gap { .. } => {
            return Ok(Outcome::Undefined(format!(
                "`{datetime}` does not occur in `{name}`: its clocks skip it"
            )));
        }
        jiff::tz::AmbiguousOffset::Fold { .. } => {
            return Ok(Outcome::Undefined(format!(
                "`{datetime}` occurs twice in `{name}`: its clocks repeat it"
            )));
        }
    };
    let ms = clock.to_ms() - i64::from(offset.seconds()) * 1000;
    Ok(match ms_to_instant(ms) {
        Ok(text) => Outcome::Value(text),
        Err(_) => Outcome::Unrepresentable(
            "`calendar.instant_in` leaves the representable years 0001-9999".into(),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(o: Result<Outcome<String>, String>) -> Option<String> {
        match o.expect("no internal error") {
            Outcome::Value(v) => Some(v),
            _ => None,
        }
    }

    #[test]
    fn a_wall_clock_crosses_to_a_moment_only_where_it_names_one() {
        // Berlin: clocks go forward at 02:00 on 2026-03-29 and back at
        // 03:00 on 2026-10-25.
        let berlin = |dt: &str| value(instant_in("Europe/Berlin", dt));
        assert_eq!(
            berlin("2026-03-29T01:59:59.999").as_deref(),
            Some("2026-03-29T00:59:59.999Z")
        );
        assert_eq!(berlin("2026-03-29T02:30:00.000"), None);
        assert_eq!(
            berlin("2026-03-29T03:00:00.000").as_deref(),
            Some("2026-03-29T01:00:00.000Z")
        );
        assert_eq!(berlin("2026-10-25T02:30:00.000"), None);
        assert_eq!(
            berlin("2026-10-25T03:30:00.000").as_deref(),
            Some("2026-10-25T02:30:00.000Z")
        );
        assert_eq!(
            berlin("2024-02-29T12:00:00.000").as_deref(),
            Some("2024-02-29T11:00:00.000Z")
        );
        // Fixed offsets never skip or repeat; `Etc/GMT+3` is three hours
        // behind UTC, the database's inverted sign.
        assert_eq!(
            value(instant_in("UTC", "2026-03-29T02:30:00.000")).as_deref(),
            Some("2026-03-29T02:30:00.000Z")
        );
        assert_eq!(
            value(instant_in("Etc/GMT+3", "2026-03-29T02:30:00.000")).as_deref(),
            Some("2026-03-29T05:30:00.000Z")
        );
        assert!(matches!(
            instant_in("Mars/Olympus", "2026-03-29T02:30:00.000"),
            Ok(Outcome::Undefined(_))
        ));
    }

    #[test]
    fn a_moment_reads_as_the_zones_wall_clock() {
        let at = |zone: &str, t: &str| value(datetime_in(zone, t));
        assert_eq!(
            at("Europe/Berlin", "2026-03-29T01:00:00.000Z").as_deref(),
            Some("2026-03-29T03:00:00.000")
        );
        assert_eq!(
            at("Europe/Berlin", "2026-10-25T00:30:00.000Z").as_deref(),
            Some("2026-10-25T02:30:00.000")
        );
        assert_eq!(
            at("Europe/Berlin", "2026-10-25T01:30:00.000Z").as_deref(),
            Some("2026-10-25T02:30:00.000")
        );
        assert_eq!(
            at("america/sao_paulo", "2024-03-01T02:30:00.000Z").as_deref(),
            Some("2024-02-29T23:30:00.000")
        );
        assert!(matches!(
            datetime_in("Asia/Tokyo", "9999-12-31T23:00:00.000Z"),
            Ok(Outcome::Unrepresentable(_))
        ));
        assert!(matches!(
            instant_in("Asia/Tokyo", "0001-01-01T00:00:00.000"),
            Ok(Outcome::Unrepresentable(_))
        ));
    }

    #[test]
    fn only_zones_fixed_by_definition_have_a_fixed_offset() {
        for (name, fixed) in [
            ("UTC", true),
            ("utc", true),
            ("Etc/GMT+3", true),
            ("Etc/GMT-14", true),
            ("Europe/Berlin", false),
            ("Asia/Tokyo", false),
        ] {
            let (canonical, _) = lookup(name).expect(name);
            assert_eq!(is_fixed_offset(canonical), fixed, "{name}");
        }
        assert!(lookup("Mars/Olympus").is_none());
    }
}
