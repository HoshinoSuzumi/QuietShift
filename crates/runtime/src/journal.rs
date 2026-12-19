//! Rolling persistent scheduling log (7 days, capped at 2,000 entries).
//! Keep fields separate until presentation.
use crate::system;
use qs_common::{Res, atomic, err};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, fs, path::Path};

pub const RETENTION_DAYS: u64 = 7;
pub const RETENTION_SECS: u64 = RETENTION_DAYS * 86_400;
pub const MAX_ENTRIES: usize = 2_000;
pub const STATUS_PREVIEW_LIMIT: usize = 80;
const JOURNAL_VERSION: u32 = 1;
const MAX_PAGE_BYTES: usize = 240 * 1024;
const MAX_DETAIL_CHARS: usize = 210;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub ts: u64,
    pub date: String,
    pub time: String,
    pub kind: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct EntryView {
    pub time: String,
    pub short_time: String,
    pub date: String,
    pub ts: u64,
    pub kind: String,
    pub title: String,
    pub detail: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct JournalFile {
    version: u32,
    entries: Vec<Entry>,
}

#[derive(Default)]
pub struct Journal {
    entries: VecDeque<Entry>,
    rev: u64,
    dirty: bool,
}

impl Journal {
    pub fn load(path: &Path, now_ts: u64) -> (Self, Option<String>) {
        if !path.exists() {
            return (Self::default(), None);
        }
        let parsed = fs::read(path)
            .map_err(err)
            .and_then(|bytes| serde_json::from_slice::<JournalFile>(&bytes).map_err(err))
            .and_then(|file| {
                if file.version != JOURNAL_VERSION {
                    Err(format!("不支持的日志版本 {}", file.version))
                } else {
                    Ok(file.entries)
                }
            });
        match parsed {
            Ok(raw_entries) => {
                let mut changed = false;
                let mut entries = VecDeque::new();
                for mut e in raw_entries {
                    if e.kind.is_empty()
                        || e.title.is_empty()
                        || system::parse_date_days(&e.date).is_none()
                    {
                        changed = true;
                        continue;
                    }
                    let truncated: String = e.detail.chars().take(MAX_DETAIL_CHARS).collect();
                    if truncated.len() != e.detail.len() {
                        e.detail = truncated;
                        changed = true;
                    }
                    entries.push_back(e);
                }
                let mut journal = Self {
                    entries,
                    rev: 0,
                    dirty: changed,
                };
                if journal.prune_inner(now_ts) {
                    journal.dirty = true;
                }
                if !journal.entries.is_empty() {
                    journal.rev = 1;
                }
                (journal, None)
            }
            Err(_) => {
                let backup = path.with_file_name(format!("history-{}.damaged", std::process::id()));
                let _ = fs::rename(path, backup);
                (
                    Self::default(),
                    Some("历史记录不可读，已备份并重新记录".into()),
                )
            }
        }
    }

    pub fn save(&mut self, path: &Path) -> Res<()> {
        if !self.dirty {
            return Ok(());
        }
        let file = JournalFile {
            version: JOURNAL_VERSION,
            entries: self.entries.iter().cloned().collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(err)?;
        atomic(path, &bytes)?;
        self.dirty = false;
        Ok(())
    }

    pub fn record(&mut self, kind: &str, title: &str, detail: &str) {
        let (ts, date, time) = system::local_stamp();
        self.record_at(ts, date, time, kind, title, detail);
    }

    pub fn record_at(
        &mut self,
        ts: u64,
        date: String,
        time: String,
        kind: &str,
        title: &str,
        detail: &str,
    ) {
        let detail = detail.chars().take(MAX_DETAIL_CHARS).collect::<String>();
        if self.entries.front().is_some_and(|e| {
            e.date == date && e.kind == kind && e.title == title && e.detail == detail
        }) {
            return;
        }
        self.entries.push_front(Entry {
            ts,
            date,
            time,
            kind: kind.to_owned(),
            title: title.to_owned(),
            detail,
        });
        let _ = self.prune_inner(ts);
        self.rev = self.rev.wrapping_add(1).max(1);
        self.dirty = true;
    }

    fn prune_inner(&mut self, now_ts: u64) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|e| now_ts.saturating_sub(e.ts) <= RETENTION_SECS);
        self.entries.truncate(MAX_ENTRIES);
        self.entries.len() != before
    }

    pub fn prune(&mut self, now_ts: u64) -> bool {
        if self.prune_inner(now_ts) {
            self.rev = self.rev.wrapping_add(1).max(1);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    #[cfg(test)]
    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    fn to_view(e: &Entry, today: &str) -> EntryView {
        EntryView {
            time: system::format_display_time(&e.date, &e.time, today, false),
            short_time: system::format_display_time(&e.date, &e.time, today, true),
            date: e.date.clone(),
            ts: e.ts,
            kind: e.kind.clone(),
            title: e.title.clone(),
            detail: e.detail.clone(),
        }
    }

    fn to_line(e: &Entry, today: &str) -> String {
        let display_time = system::format_display_time(&e.date, &e.time, today, false);
        let line = format!("{}   {}   {}   {}", display_time, e.kind, e.title, e.detail);
        line.trim_end().to_owned()
    }

    pub fn preview_views(&self, today: &str) -> Vec<EntryView> {
        self.entries
            .iter()
            .take(STATUS_PREVIEW_LIMIT)
            .map(|e| Self::to_view(e, today))
            .collect()
    }

    // The stable CLI exposes an array of strings for existing integrations.
    pub fn preview_lines(&self, today: &str) -> Vec<String> {
        self.entries
            .iter()
            .take(STATUS_PREVIEW_LIMIT)
            .map(|e| Self::to_line(e, today))
            .collect()
    }

    pub fn query_page(
        &self,
        today: &str,
        query: &str,
        offset: usize,
        limit: usize,
        as_lines: bool,
    ) -> Value {
        let needle = query.trim().to_lowercase();
        let limit = limit.clamp(1, 500);
        let total = self.entries.len();

        let mut matched = 0usize;
        let mut used_bytes = 256usize;
        let mut has_more = false;
        let mut events = Vec::new();
        let mut lines = Vec::new();

        for e in &self.entries {
            let display_time = system::format_display_time(&e.date, &e.time, today, false);
            if !needle.is_empty() {
                let hit = display_time.to_lowercase().contains(&needle)
                    || e.date.to_lowercase().contains(&needle)
                    || e.kind.to_lowercase().contains(&needle)
                    || e.title.to_lowercase().contains(&needle)
                    || e.detail.to_lowercase().contains(&needle);
                if !hit {
                    continue;
                }
            }
            let idx = matched;
            matched += 1;
            if idx < offset {
                continue;
            }
            let count = if as_lines { lines.len() } else { events.len() };
            if count >= limit {
                has_more = true;
                continue;
            }
            if as_lines {
                let line = Self::to_line(e, today);
                let est = serde_json::to_vec(&line).map_or(line.len() + 4, |v| v.len() + 1);
                if count > 0 && used_bytes.saturating_add(est) > MAX_PAGE_BYTES {
                    has_more = true;
                    continue;
                }
                used_bytes = used_bytes.saturating_add(est);
                lines.push(line);
            } else {
                let view = Self::to_view(e, today);
                let est = serde_json::to_vec(&view).map_or(256, |v| v.len() + 1);
                if count > 0 && used_bytes.saturating_add(est) > MAX_PAGE_BYTES {
                    has_more = true;
                    continue;
                }
                used_bytes = used_bytes.saturating_add(est);
                events.push(view);
            }
        }

        let mut resp = json!({
            "rev": self.rev,
            "total": total,
            "matched": matched,
            "offset": offset,
            "has_more": has_more,
            "retention_days": RETENTION_DAYS,
            "max_entries": MAX_ENTRIES,
        });
        if as_lines {
            resp["history"] = json!(lines);
        } else {
            resp["events"] = json!(events);
        }
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("qs-journal-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("history.json")
    }

    #[test]
    fn keeps_fields_newest_first_and_merges_only_repeats() {
        let mut j = Journal::default();
        let base_ts = 1_797_600_000;
        for n in 0..100 {
            let detail = format!("node.exe   PID {n}");
            j.record_at(
                base_ts + n,
                "2026-12-19".into(),
                "08:30:00".into(),
                "优先级",
                "恢复正常",
                &detail,
            );
            j.record_at(
                base_ts + n,
                "2026-12-19".into(),
                "08:30:01".into(),
                "优先级",
                "恢复正常",
                &detail,
            );
        }
        assert_eq!(j.entries().len(), 100);
        assert_eq!(j.entries()[0].detail, "node.exe   PID 99");
        assert_eq!(j.entries()[99].detail, "node.exe   PID 0");
        assert_eq!(j.preview_views("2026-12-19").len(), STATUS_PREVIEW_LIMIT);
        assert_eq!(j.preview_lines("2026-12-19").len(), STATUS_PREVIEW_LIMIT);
        assert_eq!(
            j.preview_views("2026-12-19")[79].detail,
            "node.exe   PID 20"
        );
        j.record_at(
            base_ts + 200,
            "2026-12-19".into(),
            "08:33:20".into(),
            "优先级",
            "降低一级",
            "node.exe   PID 99",
        );
        assert_eq!(j.entries()[0].title, "降低一级");
        assert_eq!(j.entries()[0].time.len(), 8);
        assert!(j.preview_lines("2026-12-19")[0].ends_with("降低一级   node.exe   PID 99"));
        j.record_at(
            base_ts + 201,
            "2026-12-19".into(),
            "08:33:21".into(),
            "异常",
            "操作失败",
            &"文".repeat(900),
        );
        assert_eq!(j.entries()[0].detail.chars().count(), MAX_DETAIL_CHARS);
    }

    #[test]
    fn persists_roundtrip_enforces_retention_and_quarantines_corrupt_file() {
        let path = temp_path("roundtrip");
        let now = 1_797_664_000u64;
        let mut j = Journal::default();
        j.record_at(
            now - RETENTION_SECS - 20,
            "2026-12-11".into(),
            "10:00:00".into(),
            "系统",
            "已过期",
            "old",
        );
        j.record_at(
            now - 86_400,
            "2026-12-18".into(),
            "09:05:12".into(),
            "电源",
            "开启挂机节能",
            "yesterday",
        );
        j.record_at(
            now - 10,
            "2026-12-19".into(),
            "15:00:00".into(),
            "场景",
            "离开挂机",
            "today",
        );
        // After recording `now - 10`, the expired record should already be pruned.
        assert_eq!(j.len(), 2);
        j.save(&path).unwrap();

        let (loaded, notice) = Journal::load(&path, now);
        assert!(notice.is_none());
        assert_eq!(loaded.len(), 2);
        let views = loaded.preview_views("2026-12-19");
        assert_eq!(views[0].time, "15:00:00");
        assert_eq!(views[0].short_time, "15:00:00");
        assert_eq!(views[1].time, "12-18 09:05:12");
        assert_eq!(views[1].short_time, "12-18 09:05");
        let lines = loaded.preview_lines("2026-12-19");
        assert!(lines[1].starts_with("12-18 09:05:12   "));

        // Advancing time beyond 7 days expires remaining entries on load.
        let (expired, notice) = Journal::load(&path, now + RETENTION_SECS + 1);
        assert!(notice.is_none());
        assert_eq!(expired.len(), 0);

        // Enforce MAX_ENTRIES cap.
        let mut big = Journal::default();
        for n in 0..(MAX_ENTRIES as u64 + 150) {
            big.record_at(
                now + n,
                "2026-12-19".into(),
                "15:00:00".into(),
                "优先级",
                "调低一级",
                &format!("proc-{n}"),
            );
        }
        assert_eq!(big.len(), MAX_ENTRIES);
        assert_eq!(
            big.entries()[0].detail,
            format!("proc-{}", MAX_ENTRIES as u64 + 149)
        );
        assert_eq!(big.entries()[MAX_ENTRIES - 1].detail, "proc-150");

        // Corrupt JSON is quarantined cleanly.
        let corrupt = temp_path("corrupt");
        fs::write(&corrupt, b"{not valid json").unwrap();
        let (recovered, notice) = Journal::load(&corrupt, now);
        assert_eq!(recovered.len(), 0);
        assert!(notice.is_some());
        assert!(!corrupt.exists());
        assert!(
            corrupt
                .with_file_name(format!("history-{}.damaged", std::process::id()))
                .exists()
        );

        let _ = fs::remove_dir_all(path.parent().unwrap());
        let _ = fs::remove_dir_all(corrupt.parent().unwrap());
    }

    #[test]
    fn query_page_filters_paginates_and_respects_byte_budget() {
        let mut j = Journal::default();
        let now = 1_797_664_000u64;
        let long_detail = "汉".repeat(MAX_DETAIL_CHARS);
        for n in 0..450u64 {
            let detail = format!("{n:03} {long_detail}");
            j.record_at(
                now + n,
                "2026-12-19".into(),
                "12:00:00".into(),
                "异常",
                "操作失败",
                &detail,
            );
        }

        let page1 = j.query_page("2026-12-19", "", 0, 500, false);
        let serialized_len = serde_json::to_vec(&page1).unwrap().len();
        assert!(
            serialized_len < 512 * 1024,
            "page exceeded 512 KiB: {serialized_len}"
        );
        let items1 = page1["events"].as_array().unwrap();
        assert!(items1.len() < 450, "expected byte budget split");
        assert_eq!(page1["has_more"], true);
        assert_eq!(page1["total"], 450);
        assert_eq!(page1["matched"], 450);
        assert_eq!(page1["retention_days"], RETENTION_DAYS);
        assert_eq!(page1["max_entries"], MAX_ENTRIES);

        let page2 = j.query_page("2026-12-19", "", items1.len(), 500, false);
        let items2 = page2["events"].as_array().unwrap();
        assert!(!items2.is_empty());

        let filtered = j.query_page("2026-12-19", "449", 0, 100, true);
        assert_eq!(filtered["matched"], 1);
        assert_eq!(filtered["has_more"], false);
        assert_eq!(filtered["history"].as_array().unwrap().len(), 1);
    }
}
