//! Small helpers: time, random tokens and forgiving access to JSON.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const DAY: i64 = 86_400;

/// Seconds since 1970.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::getrandom(&mut buffer).expect("the system has no source of random numbers");
    hex(&buffer)
}

pub fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// Midnight UTC of the day that `seconds` falls on, as `2026-12-27T00:00:00Z`.
pub fn iso_day(seconds: i64) -> String {
    // Days to a calendar date, after Howard Hinnant's civil_from_days.
    let z = seconds.div_euclid(DAY) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T00:00:00Z")
}

/// Reads fields from API answers without failing when one is missing or has another type, so that a
/// Radarr or Sonarr update that changes one field doesn't take a whole page down.
pub trait Json {
    fn text(&self, key: &str) -> &str;
    fn int(&self, key: &str) -> i64;
    fn num(&self, key: &str) -> f64;
    fn flag(&self, key: &str) -> bool;
    fn list(&self, key: &str) -> &[Value];
}

impl Json for Value {
    fn text(&self, key: &str) -> &str {
        self[key].as_str().unwrap_or("")
    }
    fn int(&self, key: &str) -> i64 {
        let value = &self[key];
        value
            .as_i64()
            .or_else(|| value.as_f64().map(|f| f as i64))
            .unwrap_or(0)
    }
    fn num(&self, key: &str) -> f64 {
        self[key].as_f64().unwrap_or(0.0)
    }
    fn flag(&self, key: &str) -> bool {
        self[key].as_bool().unwrap_or(false)
    }
    fn list(&self, key: &str) -> &[Value] {
        self[key].as_array().map(Vec::as_slice).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn days() {
        assert_eq!(iso_day(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_day(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso_day(951_782_400 + DAY), "2000-03-01T00:00:00Z");
        assert_eq!(iso_day(1_798_329_599), "2026-12-26T00:00:00Z");
        assert_eq!(iso_day(1_798_329_600), "2026-12-27T00:00:00Z");
    }

    #[test]
    fn json_is_forgiving() {
        let value = json!({"a": "x", "n": 3.7, "l": [1]});
        assert_eq!(value.text("a"), "x");
        assert_eq!(value.text("n"), "");
        assert_eq!(value.int("n"), 3);
        assert_eq!(value.int("missing"), 0);
        assert_eq!(value.list("l").len(), 1);
        assert!(value.list("a").is_empty());
        assert!(!Value::Null.flag("a"));
    }

    #[test]
    fn tokens_differ() {
        assert_eq!(random_hex(32).len(), 64);
        assert_ne!(random_hex(32), random_hex(32));
        assert!(sha256_hex("abc").starts_with("ba7816bf"));
    }
}
