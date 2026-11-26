//! Per-model daily request counters and exhausted-key marks, persisted as JSON.
//!
//! The quota day follows the provider's reset at midnight America/Los_Angeles,
//! computed with the fixed US daylight-saving rule (no timezone database).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc, Weekday};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    /// Requests that started a stream today.
    pub requests: u64,
    /// Ids (short key hashes, never the keys) out of daily quota for this model.
    pub exhausted: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Quota day, `YYYY-MM-DD` in Pacific time.
    pub day: String,
    pub models: BTreeMap<String, ModelUsage>,
}

/// Default location: `%LOCALAPPDATA%\nirukta\usage.json` (`~/.local/share` elsewhere).
pub fn default_usage_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))?;
    Some(base.join("nirukta").join("usage.json"))
}

/// The quota day (Pacific date) of a Unix time in seconds.
pub fn quota_day(unix_secs: i64) -> String {
    let utc: DateTime<Utc> = Utc.timestamp_opt(unix_secs, 0).single().unwrap_or_default();
    let y = utc.year();
    let nth = |m, n| NaiveDate::from_weekday_of_month_opt(y, m, Weekday::Sun, n).expect("valid date");
    // DST: second Sunday of March 02:00 PST (10:00 UTC) to first Sunday of November 02:00 PDT (09:00 UTC).
    let start = nth(3, 2).and_hms_opt(10, 0, 0).expect("valid time").and_utc();
    let end = nth(11, 1).and_hms_opt(9, 0, 0).expect("valid time").and_utc();
    let offset = if utc >= start && utc < end { -7 } else { -8 };
    (utc + chrono::Duration::hours(offset)).date_naive().to_string()
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[derive(Debug)]
pub struct UsageStore {
    path: Option<PathBuf>,
    data: Usage,
}

impl UsageStore {
    /// Loads the file when present and valid; starts empty otherwise.
    pub fn load(path: Option<PathBuf>) -> Self {
        let data = path.as_deref().and_then(read).unwrap_or_default();
        let mut store = Self { path, data };
        store.roll(now_secs());
        store
    }

    /// Starts a new quota day when `now` is past the stored one.
    pub fn roll(&mut self, now: i64) {
        let day = quota_day(now);
        if self.data.day != day {
            self.data = Usage { day, models: BTreeMap::new() };
        }
    }

    pub fn snapshot(&self) -> Usage {
        self.data.clone()
    }

    pub fn is_exhausted(&self, model: &str, key_id: &str) -> bool {
        self.data.models.get(model).is_some_and(|m| m.exhausted.contains(key_id))
    }

    pub fn record_request(&mut self, model: &str) {
        self.roll(now_secs());
        self.data.models.entry(model.to_string()).or_default().requests += 1;
        self.save();
    }

    pub fn mark_exhausted(&mut self, model: &str, key_id: &str) {
        self.roll(now_secs());
        self.data.models.entry(model.to_string()).or_default().exhausted.insert(key_id.to_string());
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Err(e) = write(path, &self.data) {
            tracing::warn!("cannot save usage file {}: {e}", path.display());
        }
    }
}

fn read(path: &Path) -> Option<Usage> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write(path: &Path, data: &Usage) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(data).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> i64 {
        DateTime::parse_from_rfc3339(s).unwrap().timestamp()
    }

    #[test]
    fn quota_day_follows_pacific_midnight() {
        // Winter (PST, UTC-8): 07:59 UTC is still the previous day.
        assert_eq!(quota_day(at("2026-01-15T07:59:00Z")), "2026-01-14");
        assert_eq!(quota_day(at("2026-01-15T08:00:00Z")), "2026-01-15");
        // Summer (PDT, UTC-7).
        assert_eq!(quota_day(at("2026-07-15T06:59:00Z")), "2026-07-14");
        assert_eq!(quota_day(at("2026-07-15T07:00:00Z")), "2026-07-15");
        // Switch days: 2026-03-08 and 2026-11-01.
        assert_eq!(quota_day(at("2026-03-08T09:59:00Z")), "2026-03-08");
        assert_eq!(quota_day(at("2026-03-09T06:59:00Z")), "2026-03-08");
        assert_eq!(quota_day(at("2026-11-01T08:59:00Z")), "2026-11-01");
        assert_eq!(quota_day(at("2026-11-02T07:59:00Z")), "2026-11-01");
    }

    #[test]
    fn persists_and_resets_on_new_day() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("usage.json");
        let mut s = UsageStore::load(Some(path.clone()));
        s.record_request("m");
        s.mark_exhausted("m", "abc");
        let again = UsageStore::load(Some(path.clone()));
        assert_eq!(again.snapshot().models["m"].requests, 1);
        assert!(again.is_exhausted("m", "abc") && !again.is_exhausted("m", "x"));

        let mut old = again;
        old.data.day = "2000-01-01".into();
        old.save();
        assert!(UsageStore::load(Some(path)).snapshot().models.is_empty());
    }
}
