//! SponsorBlock-Statistik, lokal gespeichert in ~/.local/share/hyperbolic/stats.json.

use crate::config::SponsorMode;
use crate::ytdlp::VideoInfo;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub category: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix-Zeit des Downloads
    pub timestamp: u64,
    pub id: String,
    pub title: String,
    pub url: String,
    /// Markiert oder herausgeschnitten
    pub mode: SponsorMode,
    /// Originallänge des Videos in Sekunden (vor dem Schneiden)
    pub duration: f64,
    pub segments: Vec<Segment>,
}

impl Entry {
    /// Erzeugt einen Eintrag – nur für YouTube mit aktivem SponsorBlock.
    pub fn from_info(info: &VideoInfo, mode: SponsorMode) -> Option<Self> {
        if mode == SponsorMode::Off || info.extractor_key != "Youtube" {
            return None;
        }
        let segments: Vec<Segment> = info
            .sponsorblock_chapters
            .iter()
            .flatten()
            // Nur echte Zeitabschnitte; "poi" (Highlight) ist bloß ein Punkt
            .filter(|c| c.kind.is_empty() || c.kind == "skip")
            .filter(|c| c.end_time > c.start_time)
            .map(|c| Segment { category: c.category.clone(), start: c.start_time, end: c.end_time })
            .collect();
        let mut entry = Entry {
            timestamp: now(),
            id: info.id.clone(),
            title: info.title.clone(),
            url: info.webpage_url.clone(),
            mode,
            duration: info.duration.unwrap_or(0.0),
            segments,
        };
        // Beim Herausschneiden meldet yt-dlp die *gekürzte* Länge
        if mode == SponsorMode::Remove {
            entry.duration += entry.sponsor_seconds();
        }
        Some(entry)
    }

    /// Summe der Segmente; Überlappungen werden nur einmal gezählt.
    pub fn sponsor_seconds(&self) -> f64 {
        let mut iv: Vec<(f64, f64)> = self.segments.iter().map(|s| (s.start, s.end)).collect();
        iv.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut total = 0.0;
        let mut cur: Option<(f64, f64)> = None;
        for (s, e) in iv {
            match cur {
                Some((cs, ce)) if s <= ce => cur = Some((cs, ce.max(e))),
                Some((cs, ce)) => {
                    total += ce - cs;
                    cur = Some((s, e));
                }
                None => cur = Some((s, e)),
            }
        }
        total + cur.map_or(0.0, |(s, e)| e - s)
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Stats {
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub videos: usize,
    pub videos_with_segments: usize,
    pub segments: usize,
    /// Tatsächlich herausgeschnitten
    pub removed: f64,
    /// Als Kapitel markiert (überspringbar)
    pub marked: f64,
    /// Originallänge aller Videos
    pub total_duration: f64,
    /// Kategorie -> Sekunden (absteigend sortiert)
    pub by_category: Vec<(String, f64)>,
    /// Gespart/markiert in den letzten 30 Tagen
    pub last_30_days: f64,
}

impl Summary {
    pub fn sponsor_total(&self) -> f64 {
        self.removed + self.marked
    }
    pub fn share(&self) -> f64 {
        if self.total_duration > 0.0 { self.sponsor_total() / self.total_duration } else { 0.0 }
    }
}

impl Stats {
    pub fn path() -> PathBuf {
        dirs::data_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("hyperbolic")
            .join("stats.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Erst in Temp-Datei schreiben, dann umbenennen: kein kaputtes JSON bei Absturz
        let tmp = path.with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string_pretty(self)
            && std::fs::write(&tmp, s).is_ok()
        {
            let _ = std::fs::rename(tmp, path);
        }
    }

    /// Fügt einen Eintrag hinzu; ein erneuter Download desselben Videos ersetzt den alten.
    pub fn record(&mut self, entry: Entry) {
        if !entry.id.is_empty() {
            self.entries.retain(|e| e.id != entry.id);
        }
        self.entries.push(entry);
    }

    pub fn summary(&self) -> Summary {
        let mut s = Summary { videos: self.entries.len(), ..Default::default() };
        let mut cats: BTreeMap<String, f64> = BTreeMap::new();
        let month_ago = now().saturating_sub(30 * 24 * 3600);
        for e in &self.entries {
            let secs = e.sponsor_seconds();
            if !e.segments.is_empty() {
                s.videos_with_segments += 1;
            }
            s.segments += e.segments.len();
            s.total_duration += e.duration;
            match e.mode {
                SponsorMode::Remove => s.removed += secs,
                _ => s.marked += secs,
            }
            if e.timestamp >= month_ago {
                s.last_30_days += secs;
            }
            for seg in &e.segments {
                *cats.entry(seg.category.clone()).or_default() += seg.end - seg.start;
            }
        }
        s.by_category = cats.into_iter().collect();
        s.by_category.sort_by(|a, b| b.1.total_cmp(&a.1));
        s
    }

    /// Die letzten Videos mit Segmenten, neueste zuerst.
    pub fn recent(&self, n: usize) -> Vec<&Entry> {
        let mut v: Vec<&Entry> = self.entries.iter().filter(|e| !e.segments.is_empty()).collect();
        v.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
        v.truncate(n);
        v
    }
}

/// "2 h 14 min", "3 min 20 s", "45 s"
pub fn fmt_duration(secs: f64) -> String {
    let s = secs.round() as u64;
    let (h, m, sec) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h} h {m} min")
    } else if m > 0 {
        format!("{m} min {sec} s")
    } else {
        format!("{sec} s")
    }
}

/// Unix-Zeit -> "27.11.2026" (UTC, ohne Zusatz-Crate)
pub fn fmt_date(ts: u64) -> String {
    let days = (ts / 86400) as i64;
    // Algorithmus von Howard Hinnant (civil_from_days)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{d:02}.{m:02}.{y}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ytdlp::SbChapter;

    fn ch(cat: &str, s: f64, e: f64, kind: &str) -> SbChapter {
        SbChapter { start_time: s, end_time: e, category: cat.into(), kind: kind.into() }
    }

    fn info(id: &str, duration: f64, chapters: Vec<SbChapter>) -> VideoInfo {
        VideoInfo {
            filepath: "/x".into(),
            id: id.into(),
            title: id.into(),
            webpage_url: String::new(),
            extractor_key: "Youtube".into(),
            duration: Some(duration),
            sponsorblock_chapters: Some(chapters),
        }
    }

    #[test]
    fn overlap_counted_once_and_poi_ignored() {
        let i = info("a", 600.0, vec![ch("sponsor", 10.0, 70.0, "skip"), ch("selfpromo", 60.0, 100.0, "skip"), ch("poi_highlight", 200.0, 201.0, "poi")]);
        let e = Entry::from_info(&i, SponsorMode::Mark).unwrap();
        assert_eq!(e.segments.len(), 2);
        assert_eq!(e.sponsor_seconds(), 90.0);
        assert_eq!(e.duration, 600.0);
    }

    #[test]
    fn remove_restores_original_duration_and_summary() {
        let mut st = Stats::default();
        st.record(Entry::from_info(&info("a", 510.0, vec![ch("sponsor", 10.0, 100.0, "skip")]), SponsorMode::Remove).unwrap());
        st.record(Entry::from_info(&info("b", 300.0, vec![ch("intro", 0.0, 30.0, "skip")]), SponsorMode::Mark).unwrap());
        st.record(Entry::from_info(&info("c", 300.0, vec![]), SponsorMode::Mark).unwrap());
        // Erneuter Download ersetzt den alten Eintrag
        st.record(Entry::from_info(&info("b", 300.0, vec![ch("intro", 0.0, 30.0, "skip")]), SponsorMode::Mark).unwrap());
        let s = st.summary();
        assert_eq!(s.videos, 3);
        assert_eq!(s.videos_with_segments, 2);
        assert_eq!(s.removed, 90.0);
        assert_eq!(s.marked, 30.0);
        assert_eq!(s.total_duration, 1200.0);
        assert_eq!(s.by_category[0], ("sponsor".to_string(), 90.0));
        assert_eq!(st.recent(10).len(), 2);
    }

    #[test]
    fn non_youtube_and_off_are_skipped() {
        let mut i = info("a", 100.0, vec![]);
        assert!(Entry::from_info(&i, SponsorMode::Off).is_none());
        i.extractor_key = "Vimeo".into();
        assert!(Entry::from_info(&i, SponsorMode::Mark).is_none());
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_duration(8040.0), "2 h 14 min");
        assert_eq!(fmt_duration(200.0), "3 min 20 s");
        assert_eq!(fmt_date(1_795_744_800), "27.11.2026");
    }
}
