//! Timestamps. The clock is always passed in.
use chrono::{DateTime, Utc};

/// An RFC 3339 timestamp, as T3 writes them.
pub fn parse_iso(s: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s?).ok().map(|d| d.with_timezone(&Utc))
}

/// How long before `now` that was: `5s`, `3m`, `2h`, `4d`; empty when it doesn't parse.
pub fn ago(s: Option<&str>, now: DateTime<Utc>) -> String {
    let Some(d) = parse_iso(s) else { return String::new() };
    let secs = (now - d).num_seconds();
    for (unit, n) in [("d", 86400), ("h", 3600), ("m", 60)] {
        if secs >= n {
            return format!("{}{unit}", secs / n);
        }
    }
    format!("{}s", secs.max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agos() {
        let now = parse_iso(Some("2026-01-02T00:00:00Z")).unwrap();
        assert_eq!(ago(Some("2026-01-01T00:00:00.000Z"), now), "1d");
        assert_eq!(ago(Some("2026-01-01T22:59:00Z"), now), "1h");
        assert_eq!(ago(Some("2026-01-01T23:59:30Z"), now), "30s");
        assert_eq!(ago(Some("2026-01-03T00:00:00Z"), now), "0s");
        assert_eq!(ago(Some("nope"), now), "");
    }
}
