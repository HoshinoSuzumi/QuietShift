//! 30-day daily-bucketed power/duration statistics and last update check stamp.
use crate::{Mode, power::Level, system};
use qs_common::{Res, err, save};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

pub const STATS_RETENTION_DAYS: i64 = 30;
pub const MAX_VALID_WATTS: f64 = 2000.0;
const STATS_VERSION: u32 = 1;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Bucket {
    #[serde(default)]
    pub cpu_ms: u64,
    #[serde(default)]
    pub gpu_ms: u64,
    #[serde(default)]
    pub cpu_wh: f64,
    #[serde(default)]
    pub gpu_wh: f64,
}

impl Bucket {
    pub fn merge(&mut self, other: &Self) {
        self.cpu_ms = self.cpu_ms.saturating_add(other.cpu_ms);
        self.gpu_ms = self.gpu_ms.saturating_add(other.gpu_ms);
        self.cpu_wh += sanitize_nonneg(other.cpu_wh);
        self.gpu_wh += sanitize_nonneg(other.gpu_wh);
    }

    pub fn sanitize(&mut self) -> bool {
        let mut changed = false;
        let cpu_wh = sanitize_nonneg(self.cpu_wh);
        if cpu_wh != self.cpu_wh {
            self.cpu_wh = cpu_wh;
            changed = true;
        }
        let gpu_wh = sanitize_nonneg(self.gpu_wh);
        if gpu_wh != self.gpu_wh {
            self.gpu_wh = gpu_wh;
            changed = true;
        }
        changed
    }

    pub fn cpu_avg_w(&self) -> Option<f64> {
        (self.cpu_ms > 0).then(|| self.cpu_wh * 3_600_000.0 / self.cpu_ms as f64)
    }

    pub fn gpu_avg_w(&self) -> Option<f64> {
        (self.gpu_ms > 0).then(|| self.gpu_wh * 3_600_000.0 / self.gpu_ms as f64)
    }

    pub fn avg_w(&self) -> Option<f64> {
        combine_opt_sum(self.cpu_avg_w(), self.gpu_avg_w())
    }

    pub fn total_ms(&self) -> u64 {
        self.cpu_ms.max(self.gpu_ms)
    }

    pub fn total_wh(&self) -> f64 {
        self.cpu_wh + self.gpu_wh
    }

    pub fn to_json(&self) -> Value {
        json!({
            "seconds": self.total_ms() / 1000,
            "avg_w": self.avg_w().map(round1),
            "cpu_avg_w": self.cpu_avg_w().map(round1),
            "gpu_avg_w": self.gpu_avg_w().map(round1),
            "wh": round3(self.total_wh()),
            "cpu_wh": round3(self.cpu_wh),
            "gpu_wh": round3(self.gpu_wh),
        })
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DayRecord {
    #[serde(default)]
    pub level_ms: [u64; 3],
    #[serde(default)]
    pub total: Bucket,
    #[serde(default)]
    pub by_level: [Bucket; 3],
    #[serde(default)]
    pub by_mode: [Bucket; 4],
    #[serde(default)]
    pub cpu_peak_w: Option<f64>,
    #[serde(default)]
    pub gpu_peak_w: Option<f64>,
    #[serde(default)]
    pub peak_w: Option<f64>,
}

impl DayRecord {
    fn sanitize(&mut self) -> bool {
        let mut changed = self.total.sanitize();
        for b in &mut self.by_level {
            changed |= b.sanitize();
        }
        for b in &mut self.by_mode {
            changed |= b.sanitize();
        }
        for p in [&mut self.cpu_peak_w, &mut self.gpu_peak_w, &mut self.peak_w] {
            let next = p.filter(|v| v.is_finite() && (0.0..=MAX_VALID_WATTS).contains(v));
            if next != *p {
                *p = next;
                changed = true;
            }
        }
        changed
    }

    fn is_active(&self) -> bool {
        self.level_ms.iter().any(|&v| v > 0) || self.total.total_ms() > 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckStamp {
    pub ts: u64,
    pub date: String,
    pub time: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct StatsFile {
    version: u32,
    #[serde(default)]
    days: BTreeMap<String, DayRecord>,
    #[serde(default)]
    last_update_check: Option<CheckStamp>,
}

#[derive(Debug, Default, Clone)]
pub struct RangeAggregate {
    pub days: usize,
    pub level_ms: [u64; 3],
    pub total: Bucket,
    pub by_level: [Bucket; 3],
    pub by_mode: [Bucket; 4],
    pub cpu_peak_w: Option<f64>,
    pub gpu_peak_w: Option<f64>,
    pub peak_w: Option<f64>,
}

impl RangeAggregate {
    pub fn to_json(&self) -> Value {
        json!({
            "days": self.days,
            "eco_seconds": self.level_ms[Level::Eco as usize] / 1000,
            "burst_seconds": self.level_ms[Level::Burst as usize] / 1000,
            "cpu_avg_w": self.total.cpu_avg_w().map(round1),
            "gpu_avg_w": self.total.gpu_avg_w().map(round1),
            "avg_w": self.total.avg_w().map(round1),
            "cpu_peak_w": self.cpu_peak_w.map(round1),
            "gpu_peak_w": self.gpu_peak_w.map(round1),
            "peak_w": self.peak_w.map(round1),
            "cpu_wh": round3(self.total.cpu_wh),
            "gpu_wh": round3(self.total.gpu_wh),
            "total_wh": round3(self.total.total_wh()),
            "sample_seconds": self.total.total_ms() / 1000,
            "by_level": {
                "original": self.by_level[Level::Original as usize].to_json(),
                "eco": self.by_level[Level::Eco as usize].to_json(),
                "burst": self.by_level[Level::Burst as usize].to_json(),
            },
            "by_mode": {
                "daily": self.by_mode[Mode::Daily as usize].to_json(),
                "away": self.by_mode[Mode::Away as usize].to_json(),
                "work": self.by_mode[Mode::Work as usize].to_json(),
                "game": self.by_mode[Mode::Game as usize].to_json(),
            },
        })
    }
}

#[derive(Default)]
pub struct StatsLedger {
    days: BTreeMap<String, DayRecord>,
    last_update_check: Option<CheckStamp>,
    dirty: bool,
    last_pruned_day: Option<String>,
}

impl StatsLedger {
    pub fn load(path: &Path, today: &str) -> (Self, Option<String>) {
        if !path.exists() {
            return (Self::default(), None);
        }
        let parsed = fs::read(path)
            .map_err(err)
            .and_then(|bytes| serde_json::from_slice::<StatsFile>(&bytes).map_err(err))
            .and_then(|file| {
                if file.version != STATS_VERSION {
                    Err(format!("不支持的统计版本 {}", file.version))
                } else {
                    Ok(file)
                }
            });
        match parsed {
            Ok(file) => {
                let mut changed = false;
                let mut days = BTreeMap::new();
                for (date, mut rec) in file.days {
                    if system::parse_date_days(&date).is_none() {
                        changed = true;
                        continue;
                    }
                    changed |= rec.sanitize();
                    days.insert(date, rec);
                }
                let had_update_check = file.last_update_check.is_some();
                let last_update_check = file
                    .last_update_check
                    .filter(|c| system::parse_date_days(&c.date).is_some());
                if last_update_check.is_none() && had_update_check {
                    changed = true;
                }
                let mut ledger = Self {
                    days,
                    last_update_check,
                    dirty: changed,
                    last_pruned_day: None,
                };
                if ledger.prune(today) {
                    ledger.dirty = true;
                }
                (ledger, None)
            }
            Err(_) => {
                let backup = path.with_file_name(format!("stats-{}.damaged", std::process::id()));
                let _ = fs::rename(path, backup);
                (
                    Self::default(),
                    Some("统计数据不可读，已备份并重新累计".into()),
                )
            }
        }
    }

    pub fn save(&mut self, path: &Path) -> Res<()> {
        if !self.dirty {
            return Ok(());
        }
        let file = StatsFile {
            version: STATS_VERSION,
            days: self.days.clone(),
            last_update_check: self.last_update_check.clone(),
        };
        save(path, &file)?;
        self.dirty = false;
        Ok(())
    }

    pub fn prune(&mut self, today: &str) -> bool {
        if self.last_pruned_day.as_deref() == Some(today) {
            return false;
        }
        let Some(today_num) = system::parse_date_days(today) else {
            return false;
        };
        let min_day = today_num - (STATS_RETENTION_DAYS - 1);
        let before = self.days.len();
        self.days
            .retain(|date, _| system::parse_date_days(date).is_some_and(|d| d >= min_day));
        self.last_pruned_day = Some(today.to_owned());
        if self.days.len() != before {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    fn day_mut(&mut self, today: &str) -> &mut DayRecord {
        self.prune(today);
        if !self.days.contains_key(today) {
            self.days.insert(today.to_owned(), DayRecord::default());
        }
        self.days.get_mut(today).unwrap()
    }

    pub fn record_level_ms(&mut self, today: &str, level: Level, dt_ms: u64) {
        if dt_ms == 0 {
            self.prune(today);
            return;
        }
        let rec = self.day_mut(today);
        let idx = level as usize;
        rec.level_ms[idx] = rec.level_ms[idx].saturating_add(dt_ms);
        self.dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_power(
        &mut self,
        today: &str,
        level: Level,
        mode: Mode,
        cpu: Option<(f64, f64, u64)>,
        gpu_w: Option<f64>,
        prev_gpu_w: Option<f64>,
        gpu_dt_ms: Option<u64>,
        total_w: Option<f64>,
    ) {
        let level_idx = level as usize;
        let mode_idx = mode as usize;
        let has_update = cpu.is_some() || gpu_w.is_some() || total_w.is_some();
        if !has_update {
            self.prune(today);
            return;
        }
        let rec = self.day_mut(today);
        let mut changed = false;

        if let Some((w, wh, dt_ms)) = cpu {
            if w.is_finite() && (0.0..=MAX_VALID_WATTS).contains(&w) {
                rec.cpu_peak_w = Some(rec.cpu_peak_w.map_or(w, |p| p.max(w)));
                changed = true;
            }
            let wh = sanitize_nonneg(wh);
            if dt_ms > 0 || wh > 0.0 {
                rec.total.cpu_ms = rec.total.cpu_ms.saturating_add(dt_ms);
                rec.total.cpu_wh += wh;
                rec.by_level[level_idx].cpu_ms =
                    rec.by_level[level_idx].cpu_ms.saturating_add(dt_ms);
                rec.by_level[level_idx].cpu_wh += wh;
                rec.by_mode[mode_idx].cpu_ms = rec.by_mode[mode_idx].cpu_ms.saturating_add(dt_ms);
                rec.by_mode[mode_idx].cpu_wh += wh;
                changed = true;
            }
        }

        if let Some(w) = gpu_w {
            if w.is_finite() && (0.0..=MAX_VALID_WATTS).contains(&w) {
                rec.gpu_peak_w = Some(rec.gpu_peak_w.map_or(w, |p| p.max(w)));
                changed = true;
            }
            if let (Some(prev), Some(dt_ms)) = (prev_gpu_w, gpu_dt_ms)
                && dt_ms > 0
                && prev.is_finite()
                && w.is_finite()
            {
                let wh = sanitize_nonneg(0.5 * (prev + w) * (dt_ms as f64 / 3_600_000.0));
                rec.total.gpu_ms = rec.total.gpu_ms.saturating_add(dt_ms);
                rec.total.gpu_wh += wh;
                rec.by_level[level_idx].gpu_ms =
                    rec.by_level[level_idx].gpu_ms.saturating_add(dt_ms);
                rec.by_level[level_idx].gpu_wh += wh;
                rec.by_mode[mode_idx].gpu_ms = rec.by_mode[mode_idx].gpu_ms.saturating_add(dt_ms);
                rec.by_mode[mode_idx].gpu_wh += wh;
                changed = true;
            }
        }

        if let Some(w) = total_w
            && w.is_finite()
            && (0.0..=MAX_VALID_WATTS * 2.0).contains(&w)
        {
            rec.peak_w = Some(rec.peak_w.map_or(w, |p| p.max(w)));
            changed = true;
        }

        if changed {
            self.dirty = true;
        }
    }

    pub fn aggregate(&self, today: &str, window_days: i64) -> RangeAggregate {
        let mut out = RangeAggregate::default();
        let Some(today_num) = system::parse_date_days(today) else {
            return out;
        };
        let window = window_days.max(1);
        let min_day = today_num - (window - 1);
        for (date, rec) in &self.days {
            let Some(day_num) = system::parse_date_days(date) else {
                continue;
            };
            if day_num < min_day || day_num > today_num {
                continue;
            }
            if rec.is_active() {
                out.days += 1;
            }
            for i in 0..3 {
                out.level_ms[i] = out.level_ms[i].saturating_add(rec.level_ms[i]);
                out.by_level[i].merge(&rec.by_level[i]);
            }
            for i in 0..4 {
                out.by_mode[i].merge(&rec.by_mode[i]);
            }
            out.total.merge(&rec.total);
            if let Some(p) = rec.cpu_peak_w {
                out.cpu_peak_w = Some(out.cpu_peak_w.map_or(p, |cur| cur.max(p)));
            }
            if let Some(p) = rec.gpu_peak_w {
                out.gpu_peak_w = Some(out.gpu_peak_w.map_or(p, |cur| cur.max(p)));
            }
            if let Some(p) = rec.peak_w {
                out.peak_w = Some(out.peak_w.map_or(p, |cur| cur.max(p)));
            }
        }
        out
    }

    pub fn reset(&mut self) {
        self.days.clear();
        self.dirty = true;
    }

    pub fn set_last_update_check(&mut self, stamp: CheckStamp) {
        self.last_update_check = Some(stamp);
        self.dirty = true;
    }

    pub fn last_update_check_display(&self, today: &str) -> Option<String> {
        self.last_update_check
            .as_ref()
            .map(|c| system::format_display_time(&c.date, &c.time, today, true))
    }
}

pub fn combine_opt_sum(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x + y),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

pub fn round1(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

pub fn round3(v: f64) -> f64 {
    let r = (v * 1000.0).round() / 1000.0;
    if r == 0.0 { 0.0 } else { r }
}

fn sanitize_nonneg(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 { v } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qs-stats-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("stats.json")
    }

    #[test]
    fn roundtrip_rolling_prune_and_range_aggregation() {
        let path = temp_path("ranges");
        let today = "2024-03-01";
        let today_num = system::parse_date_days(today).unwrap();
        let day_str = |ago: i64| system::format_days_date(today_num - ago);

        let mut ledger = StatsLedger::default();
        // 30 days ago (outside 30-day inclusive window [today-29, today])
        ledger.record_level_ms(&day_str(30), Level::Eco, 10_000);
        // 29 days ago (inside 30d window, outside 7d)
        ledger.record_level_ms(&day_str(29), Level::Eco, 60_000);
        ledger.record_power(
            &day_str(29),
            Level::Eco,
            Mode::Away,
            Some((20.0, 20.0 * 10.0 / 3600.0, 10_000)),
            Some(10.0),
            Some(10.0),
            Some(10_000),
            Some(30.0),
        );
        // 6 days ago (inside 7d window, outside today)
        ledger.record_level_ms(&day_str(6), Level::Burst, 30_000);
        ledger.record_power(
            &day_str(6),
            Level::Burst,
            Mode::Game,
            Some((50.0, 50.0 * 10.0 / 3600.0, 10_000)),
            Some(100.0),
            Some(100.0),
            Some(10_000),
            Some(150.0),
        );
        // Leap day (yesterday relative to 2024-03-01)
        assert_eq!(day_str(1), "2024-02-29");
        ledger.record_level_ms("2024-02-29", Level::Eco, 5_000);
        // Today
        ledger.record_level_ms(today, Level::Eco, 120_000);
        ledger.record_power(
            today,
            Level::Eco,
            Mode::Away,
            Some((40.0, 40.0 * 20.0 / 3600.0, 20_000)),
            Some(20.0),
            Some(20.0),
            Some(20_000),
            Some(60.0),
        );
        ledger.set_last_update_check(CheckStamp {
            ts: 1_709_251_200,
            date: "2024-02-29".into(),
            time: "23:45:10".into(),
        });

        ledger.save(&path).unwrap();
        let (mut loaded, notice) = StatsLedger::load(&path, today);
        assert!(notice.is_none());
        assert_eq!(
            loaded.last_update_check_display(today).as_deref(),
            Some("02-29 23:45")
        );
        assert_eq!(
            loaded.last_update_check_display("2024-02-29").as_deref(),
            Some("23:45:10")
        );

        let a_today = loaded.aggregate(today, 1);
        assert_eq!(a_today.days, 1);
        assert_eq!(a_today.level_ms[Level::Eco as usize], 120_000);
        assert_eq!(a_today.peak_w, Some(60.0));
        assert!((a_today.total.cpu_avg_w().unwrap() - 40.0).abs() < 1e-6);

        let a_7d = loaded.aggregate(today, 7);
        assert_eq!(a_7d.days, 3);
        assert_eq!(a_7d.level_ms[Level::Eco as usize], 125_000);
        assert_eq!(a_7d.level_ms[Level::Burst as usize], 30_000);
        assert_eq!(a_7d.peak_w, Some(150.0));
        // Time-weighted CPU avg: (50*10 + 40*20) / 30 = 43.333...
        assert!((a_7d.total.cpu_avg_w().unwrap() - 1300.0 / 30.0).abs() < 1e-6);

        let a_30d = loaded.aggregate(today, 30);
        assert_eq!(a_30d.days, 4);
        assert_eq!(a_30d.level_ms[Level::Eco as usize], 185_000);
        assert_eq!(a_30d.peak_w, Some(150.0));

        // Reset clears days but preserves last_update_check.
        loaded.reset();
        assert_eq!(loaded.aggregate(today, 30).days, 0);
        assert_eq!(
            loaded.last_update_check_display(today).as_deref(),
            Some("02-29 23:45")
        );

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn sanitizes_invalid_values_and_quarantines_corrupt_file() {
        let path = temp_path("sanitize");
        let raw = r#"{
            "version": 1,
            "days": {
                "bad-date": { "level_ms": [1000, 0, 0] },
                "2026-12-19": {
                    "level_ms": [1000, 2000, 3000],
                    "total": { "cpu_ms": 1000, "gpu_ms": 0, "cpu_wh": -5.0, "gpu_wh": 0.0 },
                    "cpu_peak_w": 9999.0,
                    "gpu_peak_w": 45.5,
                    "peak_w": -1.0
                }
            },
            "last_update_check": { "ts": 100, "date": "2026-12-19", "time": "08:00:00" }
        }"#;
        fs::write(&path, raw).unwrap();
        let (loaded, notice) = StatsLedger::load(&path, "2026-12-19");
        assert!(notice.is_none());
        let agg = loaded.aggregate("2026-12-19", 1);
        assert_eq!(agg.days, 1);
        assert_eq!(agg.total.cpu_wh, 0.0);
        assert_eq!(agg.cpu_peak_w, None);
        assert_eq!(agg.gpu_peak_w, Some(45.5));
        assert_eq!(agg.peak_w, None);

        let corrupt = temp_path("corrupt");
        fs::write(&corrupt, b"corrupted").unwrap();
        let (recovered, notice) = StatsLedger::load(&corrupt, "2026-12-19");
        assert!(notice.is_some());
        assert_eq!(recovered.aggregate("2026-12-19", 30).days, 0);
        assert!(!corrupt.exists());
        assert!(
            corrupt
                .with_file_name(format!("stats-{}.damaged", std::process::id()))
                .exists()
        );

        let _ = fs::remove_dir_all(path.parent().unwrap());
        let _ = fs::remove_dir_all(corrupt.parent().unwrap());
    }
}
