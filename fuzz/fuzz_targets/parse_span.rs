//! `parse_span` never panics and stays within (0, a year].
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|s: &str| {
    if let Some(d) = t3z_model::snooze::parse_span(s) {
        assert!(d.num_seconds() >= 0 && d.num_days() <= 365);
    }
});
