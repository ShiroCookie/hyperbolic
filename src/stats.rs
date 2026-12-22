//! SponsorBlock-Statistik, lokal gespeichert in ~/.local/share/hyperbolic/stats.json.

use crate::config::{SbAction, SponsorMode};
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
    /// Fehlt bei Einträgen aus alten Versionen (dann gilt `Entry::mode`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<SbAction>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Unix-Zeit des Downloads
    pub timestamp: u64,
    pub id: String,
    pub title: String,
    pub url: String,
    /// Nur alte Einträge: ein Modus für alle Segmente
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SponsorMode>,
    /// Originallänge des Videos in Sekunden (vor dem Schneiden)
    pub duration: f64,
    pub segments: Vec<Segment>,
    /// Kam per Sync von einem anderen Gerät; dieses hier zählt darin nicht weiter
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreign: bool,
}

impl Entry {
    /// Erzeugt einen Eintrag – nur für YouTube und wenn mind. eine Kategorie aktiv ist.
    /// `action_of` liefert die beim Download eingestellte Aktion je Kategorie.
    pub fn from_info(info: &VideoInfo, action_of: impl Fn(&str) -> SbAction) -> Option<Self> {
        if info.extractor_key != "Youtube" || info.sponsorblock_chapters.is_none() {
            return None;
        }
        let segments: Vec<Segment> = info
            .sponsorblock_chapters
            .iter()
            .flatten()
            // Nur echte Zeitabschnitte; "poi" (Highlight) ist bloß ein Punkt
            .filter(|c| c.kind.is_empty() || c.kind == "skip")
            .filter(|c| c.end_time > c.start_time)
            .filter_map(|c| {
                let action = action_of(&c.category);
                (action != SbAction::Ignore).then(|| Segment {
                    category: c.category.clone(),
                    start: c.start_time,
                    end: c.end_time,
                    action: Some(action),
                })
            })
            .collect();
        let mut entry = Entry {
            timestamp: now(),
            id: info.id.clone(),
            title: info.title.clone(),
            url: info.webpage_url.clone(),
            mode: None,
            duration: info.duration.unwrap_or(0.0),
            segments,
            foreign: false,
        };
        // Nach dem Schneiden meldet yt-dlp die *gekürzte* Länge
        entry.duration += entry.seconds(SbAction::Remove);
        Some(entry)
    }

    pub fn action(&self, seg: &Segment) -> SbAction {
        seg.action.or(self.mode.map(SponsorMode::action)).unwrap_or(SbAction::Mark)
    }

    /// Dauer aller Segmente mit dieser Aktion; Überlappungen zählen einmal.
    pub fn seconds(&self, action: SbAction) -> f64 {
        union_len(self.segments.iter().filter(|s| self.action(s) == action).map(|s| (s.start, s.end)))
    }

    /// Gesamte Segmentdauer (geschnitten + markiert), Überlappungen einmal.
    pub fn sponsor_seconds(&self) -> f64 {
        union_len(self.segments.iter().map(|s| (s.start, s.end)))
    }

    /// Herausgeschnittene Bereiche, sortiert und zusammengefasst
    fn cuts(&self) -> Vec<(f64, f64)> {
        let mut iv: Vec<(f64, f64)> = self.segments.iter().filter(|s| self.action(s) == SbAction::Remove).map(|s| (s.start, s.end)).collect();
        iv.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out: Vec<(f64, f64)> = vec![];
        for (s, e) in iv {
            match out.last_mut() {
                Some(l) if s <= l.1 => l.1 = l.1.max(e),
                _ => out.push((s, e)),
            }
        }
        out
    }

    /// Stelle in der geschnittenen Datei -> Stelle im Originalvideo
    pub fn to_original(&self, mut pos: f64) -> f64 {
        for (s, e) in self.cuts() {
            if pos >= s {
                pos += e - s;
            }
        }
        pos
    }

    /// Stelle im Originalvideo -> Stelle in der geschnittenen Datei
    pub fn to_cut(&self, pos: f64) -> f64 {
        pos - self.cuts().iter().map(|(s, e)| (pos.min(*e) - s).max(0.0)).sum::<f64>()
    }

    pub fn has(&self, action: SbAction) -> bool {
        self.segments.iter().any(|s| self.action(s) == action)
    }
}

fn union_len(iv: impl Iterator<Item = (f64, f64)>) -> f64 {
    let mut iv: Vec<(f64, f64)> = iv.collect();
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

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Stats {
    /// SponsorBlock-Auswertung (pro Video, erneute Downloads ersetzen den alten Eintrag)
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Jeder abgeschlossene Download (alle Seiten), für Gesamtlänge und Datenmenge
    #[serde(default)]
    pub downloads: Vec<Download>,
    /// Gestreamte Videos, je Video ein Eintrag (auch wenn man später weiterschaut)
    #[serde(default)]
    pub streams: Vec<Stream>,
    /// Gesamtsummen von Geräten, die keine einzelnen Videos melden (per Sync)
    #[serde(default)]
    pub totals: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stream {
    /// Segmente: `Remove` = wirklich übersprungen, `Mark` = als Kapitel markiert
    #[serde(flatten)]
    pub entry: Entry,
    /// Zum ersten Mal gestreamt (Unix-Zeit); mit der Video-ID eindeutig
    #[serde(default)]
    pub created: u64,
    /// War SponsorBlock dafür an (YouTube und mindestens eine Kategorie)?
    pub sponsorblock: bool,
    /// Tatsächlich geschaute Sekunden
    pub watched: f64,
    /// Geladene Bytes, aus der Geschwindigkeit hochgerechnet
    pub bytes: f64,
}

impl Stream {
    /// Jedes Segment zählt einmal, auch wenn man zurückspult und es erneut übersprungen wird
    pub fn add_segment(&mut self, seg: Segment) {
        match self.entry.segments.iter_mut().find(|s| s.category == seg.category && (s.end - seg.end).abs() < 0.5) {
            Some(old) => {
                old.start = if old.action == seg.action { old.start.min(seg.start) } else { seg.start };
                old.action = seg.action;
            }
            None => self.entry.segments.push(seg),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Download {
    pub timestamp: u64,
    pub id: String,
    pub title: String,
    /// yt-dlp-Extractor, z. B. "Youtube", "Vimeo", "Generic"
    pub site: String,
    /// Länge der gespeicherten Datei in Sekunden (nach evtl. Schnitten)
    pub duration: f64,
    /// Größe der fertigen Datei auf der Platte
    pub bytes: u64,
}

impl Download {
    pub fn from_info(info: &VideoInfo) -> Self {
        Download {
            timestamp: now(),
            id: info.id.clone(),
            title: info.title.clone(),
            site: info.extractor_key.clone(),
            duration: info.duration.unwrap_or(0.0),
            bytes: std::fs::metadata(&info.filepath).map_or(0, |m| m.len()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DownloadSummary {
    pub count: usize,
    pub duration: f64,
    pub bytes: u64,
    pub first: Option<u64>,
    pub last_30_count: usize,
    pub last_30_duration: f64,
    pub last_30_bytes: u64,
    /// Seite -> (Anzahl, Bytes), nach Bytes absteigend
    pub by_site: Vec<(String, usize, u64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Summary {
    pub videos: usize,
    pub videos_with_segments: usize,
    pub segments: usize,
    /// Tatsächlich herausgeschnitten
    pub removed: f64,
    /// Beim Streamen übersprungen
    pub skipped: f64,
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
        self.removed + self.skipped + self.marked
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
        crate::subs::SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
            self.entries.retain(|e| e.id != entry.id || e.foreign);
        }
        self.entries.push(entry);
    }

    /// Ist die geladene Datei zu diesem Video geschnitten? Dann läuft sie in einer anderen Zeit als
    /// das Original, in der Stellen gespeichert werden (Stream, andere Geräte).
    pub fn cut_entry(&self, url: &str) -> Option<&Entry> {
        let key = crate::subs::video_key(url);
        let e = self.entries.iter().rev().find(|e| !e.foreign && crate::subs::video_key(&e.url) == key && e.has(SbAction::Remove))?;
        // Danach ungeschnitten erneut geladen? Dann passt die Länge nicht.
        let file = self.downloads.iter().rev().find(|d| d.id == e.id)?;
        let cut = e.duration - e.seconds(SbAction::Remove);
        ((file.duration - cut).abs() < (file.duration - e.duration).abs()).then_some(e)
    }

    /// Statistik-Eintrag eines gestreamten Videos, bei Bedarf neu
    pub fn stream(&mut self, url: &str, sponsorblock: bool) -> &mut Stream {
        let id = crate::subs::video_key(url);
        let i = self.streams.iter().position(|s| s.entry.id == id && !s.entry.foreign).unwrap_or_else(|| {
            let entry = Entry { timestamp: now(), id, title: String::new(), url: url.to_string(), mode: None, duration: 0.0, segments: vec![], foreign: false };
            self.streams.push(Stream { created: entry.timestamp, entry, sponsorblock: false, watched: 0.0, bytes: 0.0 });
            self.streams.len() - 1
        });
        let s = &mut self.streams[i];
        s.sponsorblock |= sponsorblock;
        s.entry.timestamp = now();
        s
    }

    /// Alle SponsorBlock-Einträge; `true` = gestreamt
    pub fn sponsor_entries(&self) -> impl Iterator<Item = (&Entry, bool)> {
        self.entries.iter().map(|e| (e, false)).chain(self.streams.iter().filter(|s| s.sponsorblock).map(|s| (&s.entry, true)))
    }

    pub fn download_summary(&self) -> DownloadSummary {
        let mut d = DownloadSummary { count: self.downloads.len(), ..Default::default() };
        let month_ago = now().saturating_sub(30 * 24 * 3600);
        let mut sites: BTreeMap<String, (usize, u64)> = BTreeMap::new();
        for dl in &self.downloads {
            d.duration += dl.duration;
            d.bytes += dl.bytes;
            d.first = Some(d.first.map_or(dl.timestamp, |f| f.min(dl.timestamp)));
            if dl.timestamp >= month_ago {
                d.last_30_count += 1;
                d.last_30_duration += dl.duration;
                d.last_30_bytes += dl.bytes;
            }
            let site = if dl.site.is_empty() { "Sonstige".to_string() } else { dl.site.clone() };
            let e = sites.entry(site).or_default();
            e.0 += 1;
            e.1 += dl.bytes;
        }
        for t in self.totals.values() {
            let n = t["videos"].as_u64().unwrap_or(0);
            d.count += n as usize;
            d.bytes += t["bytes"].as_u64().unwrap_or(0);
        }
        d.by_site = sites.into_iter().map(|(k, (n, b))| (k, n, b)).collect();
        d.by_site.sort_by(|a, b| b.2.cmp(&a.2));
        d
    }

    pub fn summary(&self) -> Summary {
        let mut s = Summary::default();
        let mut cats: BTreeMap<String, f64> = BTreeMap::new();
        let month_ago = now().saturating_sub(30 * 24 * 3600);
        for (e, streamed) in self.sponsor_entries() {
            s.videos += 1;
            let (removed, marked) = (e.seconds(SbAction::Remove), e.seconds(SbAction::Mark));
            if !e.segments.is_empty() {
                s.videos_with_segments += 1;
            }
            s.segments += e.segments.len();
            s.total_duration += e.duration;
            *if streamed { &mut s.skipped } else { &mut s.removed } += removed;
            s.marked += marked;
            if e.timestamp >= month_ago {
                s.last_30_days += removed + marked;
            }
            for seg in &e.segments {
                *cats.entry(seg.category.clone()).or_default() += seg.end - seg.start;
            }
        }
        for t in self.totals.values() {
            s.removed += t["saved"].as_f64().unwrap_or(0.0);
            for (c, secs) in t["by_category"].as_object().into_iter().flatten() {
                *cats.entry(c.clone()).or_default() += secs.as_f64().unwrap_or(0.0);
            }
        }
        s.by_category = cats.into_iter().collect();
        s.by_category.sort_by(|a, b| b.1.total_cmp(&a.1));
        s
    }

    /// Die letzten Videos mit Segmenten, neueste zuerst; `true` = gestreamt
    pub fn recent(&self, n: usize) -> Vec<(&Entry, bool)> {
        let mut v: Vec<(&Entry, bool)> = self.sponsor_entries().filter(|(e, _)| !e.segments.is_empty()).collect();
        v.sort_by(|a, b| b.0.timestamp.cmp(&a.0.timestamp));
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

/// "1,4 GB", "350 MB" (Dezimal-Einheiten wie im Dateimanager)
pub fn fmt_bytes(b: u64) -> String {
    let b = b as f64;
    let (v, unit) = if b >= 1e12 {
        (b / 1e12, "TB")
    } else if b >= 1e9 {
        (b / 1e9, "GB")
    } else if b >= 1e6 {
        (b / 1e6, "MB")
    } else {
        (b / 1e3, "KB")
    };
    let s = if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {unit}", s.replace('.', ","))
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

    fn actions(cat: &str) -> SbAction {
        match cat {
            "sponsor" | "selfpromo" => SbAction::Remove,
            "intro" | "poi_highlight" => SbAction::Mark,
            _ => SbAction::Ignore,
        }
    }

    #[test]
    fn positions_in_cut_files() {
        let seg = |start, end, action| Segment { category: "sponsor".into(), start, end, action: Some(action) };
        let mut st = Stats::default();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        st.entries.push(Entry {
            timestamp: 1, id: "dQw4w9WgXcQ".into(), title: String::new(), url: url.into(), mode: None, duration: 1000.0, foreign: false,
            segments: vec![seg(500.0, 560.0, SbAction::Remove), seg(0.0, 30.0, SbAction::Remove), seg(20.0, 40.0, SbAction::Remove), seg(700.0, 800.0, SbAction::Mark)],
        });
        assert!(st.cut_entry(url).is_none(), "Datei unbekannt");
        let dl = |duration| Download { timestamp: 1, id: "dQw4w9WgXcQ".into(), title: String::new(), site: "Youtube".into(), duration, bytes: 1 };
        st.downloads.push(dl(900.0));
        let e = st.cut_entry(url).unwrap();
        for (cut, original) in [(0.0, 40.0), (100.0, 140.0), (459.0, 499.0), (460.0, 560.0), (700.0, 800.0)] {
            assert_eq!(e.to_original(cut), original);
            assert_eq!(e.to_cut(original), cut);
        }
        assert_eq!(e.to_cut(530.0), 460.0, "mitten im Schnitt");
        st.downloads.push(dl(1000.0));
        assert!(st.cut_entry(url).is_none(), "ungeschnitten neu geladen");
    }

    #[test]
    fn streams_count_skipped_segments_once() {
        let mut st = Stats::default();
        let seg = |start, action| Segment { category: "sponsor".into(), start, end: 40.0, action: Some(action) };
        let s = st.stream("https://youtu.be/dQw4w9WgXcQ", true);
        s.entry.duration = 100.0;
        s.add_segment(seg(20.0, SbAction::Remove));
        // Weiterschauen über den anderen Link, Segment noch einmal (später) erwischt
        st.stream("https://www.youtube.com/watch?v=dQw4w9WgXcQ", true).add_segment(seg(30.0, SbAction::Remove));
        st.stream("https://vimeo.com/1", false);
        let sum = st.summary();
        assert_eq!((st.streams.len(), sum.videos, sum.segments), (2, 1, 1));
        assert_eq!((sum.skipped, sum.removed, sum.sponsor_total()), (20.0, 0.0, 20.0));
        assert!(st.recent(5)[0].1);
        let back: Stats = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
        assert_eq!(back.streams, st.streams);
    }

    #[test]
    fn overlap_counted_once_poi_and_ignored_skipped() {
        let i = info(
            "a",
            510.0,
            vec![
                ch("sponsor", 10.0, 70.0, "skip"),
                ch("selfpromo", 60.0, 100.0, "skip"),
                ch("poi_highlight", 200.0, 201.0, "poi"),
                ch("filler", 300.0, 400.0, "skip"),
                ch("intro", 0.0, 5.0, "skip"),
            ],
        );
        let e = Entry::from_info(&i, actions).unwrap();
        assert_eq!(e.segments.len(), 3);
        assert_eq!(e.seconds(SbAction::Remove), 90.0);
        assert_eq!(e.seconds(SbAction::Mark), 5.0);
        // 510 s gekürzte Länge + 90 s geschnitten
        assert_eq!(e.duration, 600.0);
    }

    #[test]
    fn mixed_summary_and_redownload() {
        let mut st = Stats::default();
        st.record(Entry::from_info(&info("a", 510.0, vec![ch("sponsor", 10.0, 100.0, "skip"), ch("intro", 0.0, 8.0, "skip")]), actions).unwrap());
        st.record(Entry::from_info(&info("b", 300.0, vec![ch("intro", 0.0, 30.0, "skip")]), actions).unwrap());
        st.record(Entry::from_info(&info("c", 300.0, vec![]), actions).unwrap());
        st.record(Entry::from_info(&info("b", 300.0, vec![ch("intro", 0.0, 30.0, "skip")]), actions).unwrap());
        let s = st.summary();
        assert_eq!(s.videos, 3);
        assert_eq!(s.videos_with_segments, 2);
        assert_eq!(s.removed, 90.0);
        assert_eq!(s.marked, 38.0);
        assert_eq!(s.total_duration, 1200.0);
        assert_eq!(s.by_category[0], ("sponsor".to_string(), 90.0));
        assert_eq!(st.recent(10).len(), 2);
    }

    #[test]
    fn non_youtube_skipped() {
        let mut i = info("a", 100.0, vec![]);
        i.extractor_key = "Vimeo".into();
        assert!(Entry::from_info(&i, actions).is_none());
    }

    #[test]
    fn reads_old_entries() {
        let old = r#"{"entries":[{"timestamp":1,"id":"x","title":"t","url":"","mode":"Remove","duration":100,"segments":[{"category":"sponsor","start":0,"end":20}]}]}"#;
        let st: Stats = serde_json::from_str(old).unwrap();
        assert_eq!(st.summary().removed, 20.0);
    }

    #[test]
    fn download_totals() {
        let mut st: Stats = serde_json::from_str(r#"{"entries":[]}"#).unwrap();
        assert!(st.downloads.is_empty());
        for (site, dur, bytes) in [("Youtube", 600.0, 500_000_000), ("Youtube", 300.0, 250_000_000), ("Vimeo", 60.0, 1_000_000_000)] {
            st.downloads.push(Download { timestamp: now(), id: "x".into(), title: "t".into(), site: site.into(), duration: dur, bytes });
        }
        let d = st.download_summary();
        assert_eq!(d.count, 3);
        assert_eq!(d.duration, 960.0);
        assert_eq!(d.bytes, 1_750_000_000);
        assert_eq!(d.last_30_count, 3);
        assert_eq!(d.by_site[0], ("Vimeo".to_string(), 1, 1_000_000_000));
        assert_eq!(d.by_site[1], ("Youtube".to_string(), 2, 750_000_000));
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_bytes(1_750_000_000), "1,8 GB");
        assert_eq!(fmt_bytes(350_000_000), "350 MB");
        assert_eq!(fmt_duration(8040.0), "2 h 14 min");
        assert_eq!(fmt_duration(200.0), "3 min 20 s");
        assert_eq!(fmt_date(1_795_744_800), "27.11.2026");
    }
}
