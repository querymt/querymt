//! Times as the chat shows them: by calendar day, in the time zone of the
//! machine the app runs on, whichever machine the session is on.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, Zoned};

/// Today and the local time zone: what the words for a time depend on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Clock {
    today: Date,
    zone: TimeZone,
}

/// The clock tests set instead of the machine's.
#[cfg(test)]
pub(crate) struct TestClock(pub(crate) Clock);

#[cfg(test)]
impl gpui_kit::Global for TestClock {}

impl Clock {
    #[cfg_attr(
        not(test),
        expect(unused_variables, reason = "tests read their clock from it")
    )]
    pub(crate) fn now(cx: &gpui_kit::App) -> Self {
        #[cfg(test)]
        if let Some(clock) = cx.try_global::<TestClock>() {
            return clock.0.clone();
        }
        // jiff keeps the zone and reads it again after a few minutes. When
        // it cannot be read the times are UTC and say so.
        let zone = TimeZone::try_system().unwrap_or(TimeZone::UTC);
        Self::at(crate::util::now_ms() as i64, zone)
    }

    pub(crate) fn at(now_ms: i64, zone: TimeZone) -> Self {
        Self {
            today: local(now_ms, &zone).date(),
            zone,
        }
    }

    /// `14:32` today, `yesterday 14:32`, `Mon 14:32` within a week, else with
    /// the date (`Dec 3, 14:32`), of another year with the year.
    pub(crate) fn short(&self, ms: i64) -> String {
        let at = local(ms, &self.zone);
        let days = (self.today - at.date()).get_days();
        let form = match days {
            0 => "%H:%M",
            1 => "yesterday %H:%M",
            2..=6 => "%a %H:%M",
            _ if at.year() == self.today.year() => "%b %-d, %H:%M",
            _ => "%b %-d, %Y, %H:%M",
        };
        at.strftime(form).to_string()
    }

    /// `ms` next to the earlier time `after`, whose day it need not repeat.
    pub(crate) fn short_after(&self, after: Option<i64>, ms: i64) -> String {
        let at = local(ms, &self.zone);
        match after {
            Some(after) if local(after, &self.zone).date() == at.date() => {
                at.strftime("%H:%M").to_string()
            }
            _ => self.short(ms),
        }
    }

    /// `Mon, Dec 14, 2026, 18:05:12`, and on a second line the zone:
    /// `CET (UTC+01:00)`.
    pub(crate) fn exact(&self, ms: i64) -> String {
        let at = local(ms, &self.zone);
        let form = match self.zone.to_offset_info(at.timestamp()).abbreviation() {
            "UTC" => "%a, %b %-d, %Y, %H:%M:%S\nUTC",
            // Many zones have a number for a name.
            name if name.starts_with(['+', '-']) => "%a, %b %-d, %Y, %H:%M:%S\nUTC%:z",
            _ => "%a, %b %-d, %Y, %H:%M:%S\n%Z (UTC%:z)",
        };
        at.strftime(form).to_string()
    }

    /// `2026-12-14 18:05:12`, what a click copies.
    pub(crate) fn plain(&self, ms: i64) -> String {
        let at = local(ms, &self.zone);
        at.strftime("%Y-%m-%d %H:%M:%S").to_string()
    }
}

/// Whether `ms` is a time at all: agents send 0 for one they do not know.
pub(crate) fn valid(ms: &i64) -> bool {
    *ms > 0 && Timestamp::from_millisecond(*ms).is_ok()
}

/// `ms` in `zone`; what is shown was checked with [`valid`].
fn local(ms: i64, zone: &TimeZone) -> Zoned {
    let at = Timestamp::from_millisecond(ms).unwrap_or_default();
    at.to_zoned(zone.clone())
}

/// How long an answer took: as the app writes a duration, from ten minutes to
/// an hour without the seconds (`33s`, `2m 56s`, `47m`, `2h 5m`).
pub(crate) fn took(ms: i64) -> String {
    let minutes = ms / 60_000;
    if (10..60).contains(&minutes) {
        format!("{minutes}m")
    } else {
        crate::usage::format_duration(ms as f64)
    }
}

/// Time left until the next minute begins: every time changes its words (at
/// midnight) at the start of one.
pub(crate) fn to_next_minute() -> std::time::Duration {
    let past = crate::util::now_ms() as u64 % 60_000;
    std::time::Duration::from_millis(60_000 - past)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Central Europe by its rule, so no test reads the machine's zone files.
    pub(crate) fn zone() -> TimeZone {
        TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()
    }

    pub(crate) fn ms(utc: &str) -> i64 {
        utc.parse::<Timestamp>().unwrap().as_millisecond()
    }

    fn clock(utc: &str) -> Clock {
        Clock::at(ms(utc), zone())
    }

    #[test]
    fn a_time_reads_by_calendar_day() {
        // Thursday, 14:40 in the zone.
        let now = clock("2026-12-17T13:40:00Z");
        for (at, words) in [
            ("2026-12-17T13:32:00Z", "14:32"),
            ("2026-12-16T23:00:00Z", "00:00"),
            // Yesterday evening, though less than a day ago.
            ("2026-12-16T22:59:59Z", "yesterday 23:59"),
            ("2026-12-15T23:00:00Z", "yesterday 00:00"),
            ("2026-12-15T22:59:00Z", "Tue 23:59"),
            ("2026-12-14T17:52:00Z", "Mon 18:52"),
            ("2026-12-11T13:32:00Z", "Fri 14:32"),
            // The same weekday a week ago has its date.
            ("2026-12-10T13:32:00Z", "Dec 10, 14:32"),
            ("2026-01-01T13:32:00Z", "Jan 1, 14:32"),
            ("2025-12-31T13:32:00Z", "Dec 31, 2025, 14:32"),
            // A host whose clock is a day ahead.
            ("2026-12-18T13:32:00Z", "Dec 18, 14:32"),
        ] {
            assert_eq!(now.short(ms(at)), words, "{at}");
        }
        // Within a week the weekday is enough, also over New Year.
        let january = clock("2027-01-02T12:00:00Z");
        assert_eq!(january.short(ms("2026-12-30T12:00:00Z")), "Wed 13:00");
    }

    #[test]
    fn at_midnight_today_becomes_yesterday() {
        let at = ms("2026-12-16T22:50:00Z");
        assert_eq!(clock("2026-12-16T22:59:59.999Z").short(at), "23:50");
        assert_eq!(clock("2026-12-16T23:00:00Z").short(at), "yesterday 23:50");
    }

    #[test]
    fn summer_time_moves_the_clock_not_the_day() {
        // March 29: 01:59 CET is followed by 03:00 CEST, a day of 23 hours.
        let after = clock("2026-03-29T21:30:00Z");
        assert_eq!(after.short(ms("2026-03-29T00:59:00Z")), "01:59");
        assert_eq!(after.short(ms("2026-03-29T01:00:00Z")), "03:00");
        assert_eq!(after.short(ms("2026-03-28T22:59:00Z")), "yesterday 23:59");
        // The evening after is 23 hours later and still the next day.
        let next = clock("2026-03-29T22:00:00Z");
        assert_eq!(next.short(ms("2026-03-28T23:00:00Z")), "yesterday 00:00");
        // October 25: the hour from 02:00 comes twice, a day of 25 hours.
        let autumn = clock("2026-10-25T22:30:00Z");
        assert_eq!(autumn.short(ms("2026-10-24T22:00:00Z")), "00:00");
        assert_eq!(autumn.short(ms("2026-10-25T00:30:00Z")), "02:30");
        assert_eq!(autumn.short(ms("2026-10-25T01:30:00Z")), "02:30");
        assert_eq!(
            autumn.exact(ms("2026-10-25T00:30:00Z")),
            "Sun, Oct 25, 2026, 02:30:00\nCEST (UTC+02:00)"
        );
        assert_eq!(
            autumn.exact(ms("2026-10-25T01:30:00Z")),
            "Sun, Oct 25, 2026, 02:30:00\nCET (UTC+01:00)"
        );
    }

    #[test]
    fn the_second_time_repeats_the_day_only_when_it_differs() {
        let now = clock("2026-12-17T13:40:00Z");
        let wrote = Some(ms("2026-12-15T22:58:00Z"));
        let after = |at| now.short_after(wrote, ms(at));
        assert_eq!(after("2026-12-15T22:59:00Z"), "23:59");
        assert_eq!(after("2026-12-15T23:01:00Z"), "yesterday 00:01");
        assert_eq!(now.short_after(None, ms("2026-12-17T13:01:00Z")), "14:01");
    }

    #[test]
    fn the_exact_time_names_its_zone() {
        let at = ms("2026-12-14T17:05:12Z");
        let now = clock("2026-12-17T13:40:00Z");
        assert_eq!(
            now.exact(at),
            "Mon, Dec 14, 2026, 18:05:12\nCET (UTC+01:00)"
        );
        assert_eq!(now.plain(at), "2026-12-14 18:05:12");
        let unnamed = Clock::at(at, TimeZone::posix("<+0530>-5:30").unwrap());
        assert_eq!(unnamed.exact(at), "Mon, Dec 14, 2026, 22:35:12\nUTC+05:30");
        let utc = Clock::at(at, TimeZone::UTC);
        assert_eq!(utc.exact(at), "Mon, Dec 14, 2026, 17:05:12\nUTC");
    }

    #[test]
    fn a_length_is_short() {
        let of = |m: i64, s: i64| took((m * 60 + s) * 1000);
        assert_eq!(of(0, 33), "33s");
        assert_eq!(of(2, 56), "2m 56s");
        assert_eq!(of(9, 59), "9m 59s");
        assert_eq!(of(47, 12), "47m");
        assert_eq!(of(59, 59), "59m");
        assert_eq!(of(125, 0), "2h 5m");
    }
}
