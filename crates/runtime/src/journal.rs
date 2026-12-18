//! One session's bounded scheduling log. Keep fields separate until presentation.
use serde::Serialize;
use std::collections::VecDeque;

#[derive(Serialize)]
pub struct Entry {
    time: String,
    kind: &'static str,
    title: &'static str,
    detail: String,
}

#[derive(Default)]
pub struct Journal(VecDeque<Entry>);

impl Journal {
    pub fn record(&mut self, kind: &'static str, title: &'static str, detail: &str) {
        let detail = detail.chars().take(210).collect::<String>();
        if self
            .0
            .front()
            .is_some_and(|e| e.kind == kind && e.title == title && e.detail == detail)
        {
            return;
        }
        self.0.push_front(Entry {
            time: crate::system::time(),
            kind,
            title,
            detail,
        });
        self.0.truncate(80);
    }

    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.0
    }

    // The stable CLI exposes an array of strings for existing integrations.
    pub fn lines(&self) -> Vec<String> {
        self.0
            .iter()
            .map(|e| {
                let line = format!("{}   {}   {}   {}", e.time, e.kind, e.title, e.detail);
                line.trim_end().to_owned()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_fields_newest_first_and_merges_only_repeats() {
        let mut j = Journal::default();
        for n in 0..100 {
            let detail = format!("node.exe   PID {n}");
            j.record("优先级", "恢复正常", &detail);
            j.record("优先级", "恢复正常", &detail);
        }
        assert_eq!(j.entries().len(), 80);
        assert_eq!(j.entries()[0].detail, "node.exe   PID 99");
        assert_eq!(j.entries()[79].detail, "node.exe   PID 20");
        j.record("优先级", "降低一级", "node.exe   PID 99");
        assert_eq!(j.entries()[0].title, "降低一级");
        assert_eq!(j.entries()[0].time.len(), 8);
        assert!(j.lines()[0].ends_with("降低一级   node.exe   PID 99"));
        j.record("异常", "操作失败", &"文".repeat(900));
        assert_eq!(j.entries()[0].detail.chars().count(), 210);
    }
}
