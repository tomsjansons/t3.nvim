//! Snooze: T3's `snoozePresets` resolved to instants, and custom spans.
//!
//! The semantics follow the T3 0.1.13 web client (`threadSettled-*.js` in
//! `~/.t3/runtime/versions/0.1.13/client/assets/`, functions `x`, `w`, `S` and `T` there):
//!
//! - `{kind:"after", minutes}` resolves to `now + minutes`.
//! - `{kind:"at", day, time}` resolves to `time` (local wall clock) on a day `n` days ahead:
//!   `today` = 0, `tomorrow` = 1, a weekday = the next one *after* today, so 1..=7 days ahead
//!   (`(weekday - today + 7) % 7 || 7`; on a Monday, `at monday` is a week away).
//!   The day is added on the local calendar, then the hours and minutes are set (JS
//!   `setDate` + `setHours`), so DST changes don't shift the wall-clock time.
//! - **A resolved time at or before `now` is dropped, not rolled over.** `at today 18:00` after
//!   18:00 simply isn't offered (`if (c.getTime() <= n.getTime()) return null`). t3code-nvim does the
//!   same: [`resolve`] returns `None` and [`resolve_all`] leaves it out.
//! - The menu ([`resolve_all`]) is sorted by wake time and de-duplicated by the minute, so
//!   `at tomorrow 09:00` and `at monday 09:00` on a Sunday show once.
//! - Local times in a DST gap move forward, ones in a DST overlap take the earlier instant
//!   (what JS `Date#setHours` does).
use chrono::{DateTime, Datelike, Duration, LocalResult, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// T3's limit on the number of presets.
pub const MAX_PRESETS: usize = 8;
/// T3's limit on an `after` preset (30 days).
pub const MAX_MINUTES: u32 = 43_200;

/// Which day an `at` preset means.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Day {
    Today,
    Tomorrow,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Day {
    fn weekday(self) -> Option<Weekday> {
        Some(match self {
            Day::Today | Day::Tomorrow => return None,
            Day::Monday => Weekday::Mon,
            Day::Tuesday => Weekday::Tue,
            Day::Wednesday => Weekday::Wed,
            Day::Thursday => Weekday::Thu,
            Day::Friday => Weekday::Fri,
            Day::Saturday => Weekday::Sat,
            Day::Sunday => Weekday::Sun,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Day::Today => "today",
            Day::Tomorrow => "tomorrow",
            Day::Monday => "monday",
            Day::Tuesday => "tuesday",
            Day::Wednesday => "wednesday",
            Day::Thursday => "thursday",
            Day::Friday => "friday",
            Day::Saturday => "saturday",
            Day::Sunday => "sunday",
        }
    }

    /// Days from the local date of `today` (T3's `x`).
    fn days_ahead(self, today: Weekday) -> i64 {
        match self.weekday() {
            None if self == Day::Today => 0,
            None => 1,
            Some(w) => {
                let n = (w.num_days_from_sunday() as i64 - today.num_days_from_sunday() as i64 + 7) % 7;
                if n == 0 {
                    7
                } else {
                    n
                }
            }
        }
    }
}

/// One entry of T3's `snoozePresets` setting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Preset {
    /// `minutes` from now.
    After { minutes: u32 },
    /// At `time` (`"HH:MM"`, 24-hour, local) on `day`.
    At { day: Day, time: String },
}

impl Preset {
    /// T3's id for the preset: `after:60`, `at:today:18:00`.
    pub fn id(&self) -> String {
        match self {
            Preset::After { minutes } => format!("after:{minutes}"),
            Preset::At { day, time } => format!("at:{}:{time}", day.name()),
        }
    }

    /// Within T3's schema: 1..=43200 minutes, or a `HH:MM` time.
    pub fn is_valid(&self) -> bool {
        match self {
            Preset::After { minutes } => (1..=MAX_MINUTES).contains(minutes),
            Preset::At { time, .. } => parse_hhmm(time).is_some(),
        }
    }
}

/// `"HH:MM"` exactly as T3's schema takes it (`^([01]\d|2[0-3]):[0-5]\d$`).
fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    let b = s.as_bytes();
    if b.len() != 5 || b[2] != b':' || !b.iter().enumerate().all(|(i, c)| i == 2 || c.is_ascii_digit()) {
        return None;
    }
    let (h, m) = (s[..2].parse::<u32>().ok()?, s[3..].parse::<u32>().ok()?);
    (h < 24 && m < 60).then(|| NaiveTime::from_hms_opt(h, m, 0)).flatten()
}

/// T3's default presets: in 1 hour, in 3 hours, today 18:00, tomorrow 09:00, Monday 09:00.
pub fn default_presets() -> Vec<Preset> {
    let at = |day, time: &str| Preset::At { day, time: time.into() };
    vec![
        Preset::After { minutes: 60 },
        Preset::After { minutes: 180 },
        at(Day::Today, "18:00"),
        at(Day::Tomorrow, "09:00"),
        at(Day::Monday, "09:00"),
    ]
}

/// The presets in a T3 settings object (`settings.json`): its `snoozePresets` when present and
/// within T3's schema, else [`default_presets`].
///
/// Falling back to the defaults on an *invalid* value is a guess: T3's schema only shows a
/// decoding default for a missing key, and what it does with a malformed stored value wasn't
/// checked.
pub fn presets_from_settings(settings: &Value) -> Vec<Preset> {
    settings
        .get("snoozePresets")
        .and_then(|v| serde_json::from_value::<Vec<Preset>>(v.clone()).ok())
        .filter(|p| p.len() <= MAX_PRESETS && p.iter().all(Preset::is_valid))
        .unwrap_or_else(default_presets)
}

/// A preset resolved against a clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Resolved {
    /// [`Preset::id`].
    pub id: String,
    /// The label, an English approximation of T3's: `In 3 hours`, `This evening`, `Tomorrow`,
    /// `Next week`, `Friday`.
    pub label: String,
    /// When, next to the label: `18:00`, or `Tue 01:00` on another day (a 24-hour English
    /// approximation of T3's locale-formatted labels).
    pub when_label: String,
    /// The `snoozedUntil` to send. Serializes the way T3 writes it (`2026-11-29T09:00:00.000Z`).
    #[serde(serialize_with = "iso_millis")]
    pub until: DateTime<Utc>,
}

fn iso_millis<S: serde::Serializer>(t: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(&t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// A local wall-clock time in `tz` as an instant, the way JS `Date#setHours` picks one: the
/// earlier instant in an overlap, and in a gap the offset from before the transition (which
/// moves the time forward by the gap).
fn local_instant<Tz: TimeZone>(tz: &Tz, naive: NaiveDateTime) -> Option<DateTime<Tz>> {
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(t) => Some(t),
        LocalResult::Ambiguous(a, b) => Some(if a <= b { a } else { b }),
        LocalResult::None => {
            // the last valid local time before the gap gives the offset in force before it
            let before = (1..=48).find_map(|h| tz.from_local_datetime(&(naive - Duration::hours(h))).earliest())?;
            let off = chrono::Offset::fix(before.offset());
            let utc = naive.checked_sub_signed(Duration::seconds(off.local_minus_utc() as i64))?;
            Some(tz.from_utc_datetime(&utc))
        }
    }
}

fn plural(n: u32, unit: &str) -> String {
    format!("In {n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// One preset at `now` (in `now`'s time zone). `None` when it would wake at or before `now`
/// (T3 hides those) or is outside T3's schema.
pub fn resolve<Tz: TimeZone>(p: &Preset, now: &DateTime<Tz>) -> Option<Resolved> {
    if !p.is_valid() {
        return None;
    }
    let tz = now.timezone();
    let local_now = now.naive_local();
    let fmt_time = |t: &DateTime<Tz>| t.naive_local().format("%H:%M").to_string();
    let (until, label, same_style) = match p {
        Preset::After { minutes } => {
            let until = now.clone() + Duration::minutes(*minutes as i64);
            let label = if minutes % 1440 == 0 {
                plural(minutes / 1440, "day")
            } else if minutes % 60 == 0 {
                plural(minutes / 60, "hour")
            } else {
                plural(*minutes, "minute")
            };
            (until, label, false)
        }
        Preset::At { day, time } => {
            let hm = parse_hhmm(time)?;
            let n = day.days_ahead(local_now.weekday());
            let date = local_now.date().checked_add_signed(Duration::days(n))?;
            let until = local_instant(&tz, date.and_time(hm))?;
            let label = match (n, day) {
                (0, _) => match hm.format("%H").to_string().parse::<u32>().unwrap_or(0) {
                    h if h < 12 => "This morning".to_string(),
                    h if h < 17 => "This afternoon".to_string(),
                    _ => "This evening".to_string(),
                },
                (1, _) => "Tomorrow".into(),
                (_, Day::Monday) => "Next week".into(),
                (7, d) => format!("Next {}", capitalize(d.name())),
                (_, d) => capitalize(d.name()),
            };
            // T3 shows only the time for `at` presets, except `monday` more than a day out
            (until, label, !(n > 1 && *day == Day::Monday))
        }
    };
    if until <= *now {
        return None;
    }
    let same_day = until.naive_local().date() == local_now.date();
    let when_label = if same_style || same_day {
        fmt_time(&until)
    } else {
        format!("{} {}", until.naive_local().format("%a"), fmt_time(&until))
    };
    Some(Resolved { id: p.id(), label, when_label, until: until.with_timezone(&Utc) })
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The snooze menu: every preset that is still ahead of `now`, soonest first, one per minute.
pub fn resolve_all<Tz: TimeZone>(presets: &[Preset], now: &DateTime<Tz>) -> Vec<Resolved> {
    let mut out: Vec<Resolved> = presets.iter().filter_map(|p| resolve(p, now)).collect();
    let minute = |r: &Resolved| r.until.timestamp().div_euclid(60);
    out.sort_by_key(minute); // stable, like JS's sort
    let mut seen = std::collections::HashSet::new();
    out.retain(|r| seen.insert(minute(r)));
    out
}

/// How long until a snoozed thread wakes, T3-style: `now`, `25m`, `3h`, `2d` (rounded up).
pub fn wake_label(until: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if until <= now {
        return "now".into();
    }
    let mins = (until.timestamp().div_euclid(60) - now.timestamp().div_euclid(60)).max(1);
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 1440 {
        format!("{}h", (mins + 59) / 60)
    } else {
        format!("{}d", (mins + 1439) / 1440)
    }
}

/// `"2"`, `"1.5"`, `"2h"`, `"90m"`, `"2d"` → a span of time (a bare number is hours). Longer than
/// zero (after rounding to whole seconds) and at most a year.
pub fn parse_span(s: &str) -> Option<Duration> {
    let s = s.trim().to_lowercase().replace(' ', "");
    let (num, unit) = match s.char_indices().find(|(_, ch)| ch.is_ascii_alphabetic()) {
        Some((i, _)) => (&s[..i], &s[i..]),
        None => (s.as_str(), "h"),
    };
    let n: f64 = num.replace(',', ".").parse().ok().filter(|n: &f64| *n > 0.0 && n.is_finite())?;
    let mins = match unit {
        "m" | "min" | "mins" | "minute" | "minutes" => n,
        "h" | "hr" | "hrs" | "hour" | "hours" => n * 60.0,
        "d" | "day" | "days" => n * 1440.0,
        _ => return None,
    };
    let secs = (mins * 60.0).round() as i64;
    (mins <= 60.0 * 24.0 * 365.0 && secs > 0).then(|| Duration::seconds(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use proptest::prelude::*;
    use serde_json::json;

    fn at(day: Day, time: &str) -> Preset {
        Preset::At { day, time: time.into() }
    }

    fn riga(s: &str) -> DateTime<chrono_tz::Tz> {
        let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        chrono_tz::Europe::Riga.from_local_datetime(&n).earliest().unwrap()
    }

    #[test]
    fn spans() {
        assert_eq!(parse_span("2"), Some(Duration::hours(2)));
        assert_eq!(parse_span("1.5"), Some(Duration::minutes(90)));
        assert_eq!(parse_span("1,5"), Some(Duration::minutes(90)));
        assert_eq!(parse_span(" 90m "), Some(Duration::minutes(90)));
        assert_eq!(parse_span("2d"), Some(Duration::days(2)));
        assert_eq!(parse_span("3 hours"), Some(Duration::hours(3)));
        assert_eq!(parse_span("soon"), None);
        assert_eq!(parse_span("0"), None);
        assert_eq!(parse_span("0.001m"), None); // rounds to 0 s
        assert_eq!(parse_span("366d"), None);
        assert_eq!(parse_span("2w"), None);
    }

    #[test]
    fn settings_schema() {
        assert_eq!(default_presets().len(), 5);
        assert_eq!(presets_from_settings(&json!({})), default_presets());
        let custom = json!({"snoozePresets": [{"kind": "after", "minutes": 30}, {"kind": "at", "day": "friday", "time": "17:30"}]});
        assert_eq!(presets_from_settings(&custom), vec![Preset::After { minutes: 30 }, at(Day::Friday, "17:30")]);
        assert_eq!(presets_from_settings(&json!({"snoozePresets": []})), vec![]);
        for bad in [
            json!([{"kind": "after", "minutes": 0}]),
            json!([{"kind": "after", "minutes": 43201}]),
            json!([{"kind": "at", "day": "today", "time": "24:00"}]),
            json!([{"kind": "at", "day": "today", "time": "9:00"}]),
            json!([{"kind": "at", "day": "someday", "time": "09:00"}]),
            json!([{"kind": "after", "minutes": 1}, {"kind": "after", "minutes": 2}, {"kind": "after", "minutes": 3},
                   {"kind": "after", "minutes": 4}, {"kind": "after", "minutes": 5}, {"kind": "after", "minutes": 6},
                   {"kind": "after", "minutes": 7}, {"kind": "after", "minutes": 8}, {"kind": "after", "minutes": 9}]),
        ] {
            assert_eq!(presets_from_settings(&json!({"snoozePresets": bad})), default_presets(), "{bad}");
        }
        let p = at(Day::Today, "18:00");
        assert_eq!(serde_json::to_value(&p).unwrap(), json!({"kind": "at", "day": "today", "time": "18:00"}));
        assert_eq!(p.id(), "at:today:18:00");
        assert_eq!(Preset::After { minutes: 60 }.id(), "after:60");
    }

    fn menu(now: &DateTime<chrono_tz::Tz>) -> Vec<(String, String)> {
        resolve_all(&default_presets(), now).into_iter().map(|r| (r.label, r.when_label)).collect()
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn defaults_on_a_wednesday_afternoon() {
        let now = riga("2026-11-25 15:10"); // a Wednesday
        assert_eq!(
            menu(&now),
            pairs(&[
                ("In 1 hour", "16:10"),
                ("This evening", "18:00"),
                ("In 3 hours", "18:10"),
                ("Tomorrow", "09:00"),
                ("Next week", "Mon 09:00"),
            ])
        );
    }

    #[test]
    fn today_after_its_time_is_dropped() {
        // T3 hides `at today 18:00` once 18:00 has passed (it does not roll to tomorrow)
        let now = riga("2026-11-25 18:00");
        assert_eq!(resolve(&at(Day::Today, "18:00"), &now), None);
        assert!(!menu(&now).iter().any(|(l, _)| l.starts_with("This")));
        let late = riga("2026-11-25 23:00");
        assert_eq!(menu(&late)[1], ("In 3 hours".to_string(), "Thu 02:00".to_string()));
    }

    #[test]
    fn sunday_dedups_monday() {
        // Sunday: tomorrow 09:00 and monday 09:00 are the same minute; the first one stays
        let now = riga("2026-11-29 10:00");
        assert_eq!(menu(&now).iter().filter(|(_, w)| w == "09:00").count(), 1);
        assert!(menu(&now).iter().any(|(l, _)| l == "Tomorrow"));
        assert!(!menu(&now).iter().any(|(l, _)| l == "Next week"));
    }

    #[test]
    fn weekday_labels() {
        let wed = riga("2026-11-25 08:00");
        let r = |d| resolve(&at(d, "07:00"), &wed).unwrap();
        assert_eq!(r(Day::Wednesday).label, "Next Wednesday"); // a week ahead
        assert_eq!(r(Day::Wednesday).when_label, "07:00");
        assert_eq!(r(Day::Friday).label, "Friday");
        assert_eq!(r(Day::Thursday).label, "Tomorrow");
        assert_eq!(r(Day::Monday).label, "Next week");
        assert_eq!(resolve(&at(Day::Today, "11:59"), &wed).unwrap().label, "This morning");
        assert_eq!(resolve(&at(Day::Today, "16:59"), &wed).unwrap().label, "This afternoon");
        assert_eq!(resolve(&Preset::After { minutes: 2880 }, &wed).unwrap().label, "In 2 days");
        assert_eq!(resolve(&Preset::After { minutes: 90 }, &wed).unwrap().label, "In 90 minutes");
        assert_eq!(resolve(&Preset::After { minutes: 1 }, &wed).unwrap().label, "In 1 minute");
    }

    #[test]
    fn dst() {
        // Riga springs forward 2026-03-29 03:00 -> 04:00 and falls back 2026-10-25 04:00 -> 03:00
        let sat = riga("2026-03-28 12:00");
        let gap = resolve(&at(Day::Tomorrow, "03:30"), &sat).unwrap();
        assert_eq!(gap.until.with_timezone(&chrono_tz::Europe::Riga).naive_local().to_string(), "2026-03-29 04:30:00");
        let nine = resolve(&at(Day::Tomorrow, "09:00"), &sat).unwrap();
        assert_eq!(nine.until.to_rfc3339(), "2026-03-29T06:00:00+00:00"); // 09:00 EEST
        let sat = riga("2026-10-24 12:00");
        let overlap = resolve(&at(Day::Tomorrow, "03:30"), &sat).unwrap();
        assert_eq!(overlap.until.to_rfc3339(), "2026-10-25T00:30:00+00:00"); // the earlier 03:30 (EEST)
                                                                             // `after` is plain elapsed time
        let hour = resolve(&Preset::After { minutes: 60 }, &riga("2026-03-29 02:30")).unwrap();
        assert_eq!(hour.until.with_timezone(&chrono_tz::Europe::Riga).naive_local().to_string(), "2026-03-29 04:30:00");
    }

    #[test]
    fn resolved_serializes_like_t3() {
        let r = resolve(&at(Day::Tomorrow, "09:00"), &riga("2026-11-25 15:10")).unwrap();
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"id": "at:tomorrow:09:00", "label": "Tomorrow", "when_label": "09:00", "until": "2026-11-26T07:00:00.000Z"})
        );
    }

    #[test]
    fn wake_labels() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T12:00:30Z").unwrap().with_timezone(&Utc);
        assert_eq!(wake_label(now, now), "now");
        assert_eq!(wake_label(now + Duration::seconds(10), now), "1m");
        assert_eq!(wake_label(now + Duration::minutes(59), now), "59m");
        assert_eq!(wake_label(now + Duration::minutes(61), now), "2h");
        assert_eq!(wake_label(now + Duration::days(1), now), "1d");
        assert_eq!(wake_label(now + Duration::minutes(1441), now), "2d");
    }

    fn arb_preset() -> impl Strategy<Value = Preset> {
        let day = prop_oneof![
            Just(Day::Today),
            Just(Day::Tomorrow),
            Just(Day::Monday),
            Just(Day::Tuesday),
            Just(Day::Wednesday),
            Just(Day::Thursday),
            Just(Day::Friday),
            Just(Day::Saturday),
            Just(Day::Sunday)
        ];
        prop_oneof![
            (1u32..=MAX_MINUTES).prop_map(|minutes| Preset::After { minutes }),
            (day, 0u32..24, 0u32..60).prop_map(|(day, h, m)| Preset::At { day, time: format!("{h:02}:{m:02}") }),
        ]
    }

    fn check<Tz: TimeZone>(p: &Preset, now: &DateTime<Tz>) -> Result<(), TestCaseError> {
        let Some(r) = resolve(p, now) else {
            // only `today` at an earlier time is ever dropped
            let today = matches!(p, Preset::At { day: Day::Today, .. });
            prop_assert!(today, "dropped {:?}", p);
            return Ok(());
        };
        prop_assert!(r.until > now.with_timezone(&Utc));
        let local = r.until.with_timezone(&now.timezone()).naive_local();
        let today = now.naive_local().date();
        match p {
            Preset::After { minutes } => {
                prop_assert_eq!(r.until, now.with_timezone(&Utc) + Duration::minutes(*minutes as i64))
            }
            Preset::At { day, time } => {
                let hm = parse_hhmm(time).unwrap();
                let wall = local.time();
                // the wall-clock time is kept, except in a DST gap where it moves forward (< 3h)
                if wall != hm {
                    let ahead = (wall - hm).num_minutes();
                    prop_assert!(ahead > 0 && ahead <= 180, "{} vs {}", wall, hm);
                    prop_assert!(now.timezone().from_local_datetime(&local.date().and_time(hm)).single().is_none());
                }
                let days = (local.date() - today).num_days();
                match day.weekday() {
                    Some(w) => {
                        prop_assert_eq!(local.weekday(), w);
                        prop_assert!((1..=7).contains(&days));
                    }
                    None if *day == Day::Today => prop_assert_eq!(days, 0),
                    None => prop_assert_eq!(days, 1),
                }
            }
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn resolves_after_now_on_the_right_day(
            p in arb_preset(),
            secs in 1_600_000_000i64..2_100_000_000,
            tz in prop_oneof![Just(chrono_tz::Europe::Riga), Just(chrono_tz::America::New_York),
                              Just(chrono_tz::Australia::Lord_Howe), Just(chrono_tz::UTC)],
            off in -14 * 3600i32..=14 * 3600,
        ) {
            let utc = DateTime::from_timestamp(secs, 0).unwrap();
            check(&p, &utc.with_timezone(&tz))?;
            check(&p, &utc.with_timezone(&FixedOffset::east_opt(off).unwrap()))?;
        }

        #[test]
        fn menu_is_sorted_unique_and_ahead(secs in 1_600_000_000i64..2_100_000_000, presets in prop::collection::vec(arb_preset(), 0..8)) {
            let now = DateTime::from_timestamp(secs, 0).unwrap().with_timezone(&chrono_tz::Europe::Riga);
            let menu = resolve_all(&presets, &now);
            for w in menu.windows(2) {
                prop_assert!(w[0].until.timestamp() / 60 < w[1].until.timestamp() / 60);
            }
            prop_assert!(menu.iter().all(|r| r.until > now));
        }

        #[test]
        fn spans_are_positive(s in ".{0,12}") {
            if let Some(d) = parse_span(&s) {
                prop_assert!(d > Duration::zero() && d <= Duration::days(365));
            }
        }
    }
}
