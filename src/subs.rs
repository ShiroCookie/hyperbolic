//! Abos: Kanäle/Playlists abonnieren, neue Videos als gemeinsame Liste (neueste oben).
//! Gespeichert in ~/.local/share/hyperbolic/subs.json, Vorschaubilder in ~/.cache/hyperbolic/thumbs.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// So viele Videos pro Abo werden abgefragt bzw. behalten
pub const PER_SUB: usize = 30;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    /// Abgefragter Link (bei YouTube-Kanälen mit /videos)
    pub url: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    pub id: String,
    pub url: String,
    pub title: String,
    pub channel: String,
    /// Zu welchem Abo das Video gehört
    pub sub_url: String,
    /// Veröffentlichung (Unix-Zeit), bei YouTube nur ungefähr ("vor 2 Tagen")
    pub timestamp: Option<i64>,
    /// Wann Hyperbolic das Video zum ersten Mal gesehen hat
    pub first_seen: i64,
    /// Position in der letzten Abfrage des Kanals (0 = neuestes)
    pub rank: u32,
    pub duration: Option<f64>,
    pub thumb_url: Option<String>,
    /// Schon heruntergeladen (bleibt über Neustarts erhalten)
    #[serde(default)]
    pub downloaded: bool,
    /// Abgespielt oder von Hand als gesehen markiert (unabhängig vom Laden)
    #[serde(default)]
    pub watched: bool,
    /// Neu seit dem letzten Besuch im Abos-Tab (nicht beim ersten Abonnieren)
    #[serde(default)]
    pub is_new: bool,
    /// Nur für Kanalmitglieder (kann später für alle frei werden)
    #[serde(default)]
    pub members_only: bool,
}

impl FeedItem {
    /// Sortierschlüssel: Veröffentlichung, sonst erstes Auftauchen
    pub fn time(&self) -> i64 {
        self.timestamp.unwrap_or(self.first_seen)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Subs {
    #[serde(default)]
    pub subs: Vec<Subscription>,
    #[serde(default)]
    pub items: Vec<FeedItem>,
    #[serde(default)]
    pub last_refresh: i64,
    /// Alle jemals geladenen Video-Links – überlebt auch das Entfernen/Neu-Abonnieren
    /// eines Kanals und gilt für Videos, die vorher über "Downloads" geladen wurden.
    #[serde(default)]
    pub downloaded: std::collections::BTreeSet<String>,
    /// Alle gesehenen Videos, überlebt ebenfalls das Neu-Abonnieren
    #[serde(default)]
    pub watched: std::collections::BTreeSet<String>,
    /// Angefangene Videos: letzte Stelle in mpv
    #[serde(default)]
    pub progress: std::collections::BTreeMap<String, Progress>,
    /// Titel angefangener Videos, die in keinem Abo stehen (z. B. per Link gestreamt)
    #[serde(default)]
    pub titles: std::collections::BTreeMap<String, String>,
}

/// Bis wohin ein angefangenes Video lief (Sekunden)
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub pos: f64,
    pub dur: f64,
    /// Zuletzt gesehen (Unix-Zeit); 0 = vor Version 0.11 gespeichert
    #[serde(default)]
    pub at: i64,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.dur > 0.0 { (self.pos / self.dur).clamp(0.0, 1.0) as f32 } else { 0.0 }
    }
}

/// Darunter lohnt sich kein "Weiter ab" – das Video beginnt einfach von vorn
const MIN_PROGRESS: f64 = 10.0;
/// So weit vor die gemerkte Stelle springen, um wieder reinzukommen
const REWIND: f64 = 3.0;

fn now() -> i64 {
    crate::stats::now() as i64
}

impl Subs {
    pub fn path() -> PathBuf {
        dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("hyperbolic").join("subs.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let tmp = p.with_extension("json.tmp");
        if let Ok(s) = serde_json::to_string_pretty(self)
            && std::fs::write(&tmp, s).is_ok()
        {
            let _ = std::fs::rename(tmp, p);
        }
    }

    /// Ergebnis einer Abfrage einarbeiten. Bekannte Videos behalten ihren Status
    /// (geladen, erstes Auftauchen), neue kommen dazu, alte fallen pro Abo über PER_SUB weg.
    /// `mark_new`: neue Videos als "Neu" markieren (beim Aktualisieren, nicht beim ersten Abonnieren)
    pub fn merge(&mut self, sub_url: &str, fetched: Vec<FeedItem>, mark_new: bool) {
        let t = now();
        for mut item in fetched {
            match self.items.iter_mut().find(|i| i.id == item.id && i.sub_url == sub_url) {
                Some(known) => {
                    // Für alle freigegeben: jetzt erst wirklich neu
                    if known.members_only && !item.members_only && mark_new {
                        known.is_new = !known.downloaded && !known.watched;
                    }
                    known.members_only = item.members_only;
                    known.title = item.title;
                    known.rank = item.rank;
                    known.duration = item.duration.or(known.duration);
                    known.thumb_url = item.thumb_url.or(known.thumb_url.take());
                    // Erste (genauere) Datumsangabe behalten: "vor 2 Tagen" wird mit der Zeit ungenauer
                    known.timestamp = known.timestamp.or(item.timestamp);
                }
                None => {
                    item.first_seen = t;
                    item.downloaded = self.downloaded.contains(&video_key(&item.url));
                    item.watched = self.watched.contains(&video_key(&item.url));
                    item.is_new = mark_new && !item.downloaded && !item.watched;
                    self.items.push(item);
                }
            }
        }
        // Pro Abo nur die neuesten PER_SUB behalten
        let mut of_sub: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].sub_url == sub_url).collect();
        of_sub.sort_by_key(|&i| self.items[i].rank);
        let drop: Vec<String> = of_sub.iter().skip(PER_SUB).map(|&i| self.items[i].id.clone()).collect();
        self.items.retain(|i| i.sub_url != sub_url || !drop.contains(&i.id));
        self.sort();
    }

    /// Neueste oben; gleiche Zeit (z. B. gleicher Tag) -> Reihenfolge im Kanal
    pub fn sort(&mut self) {
        self.items.sort_by(|a, b| b.time().cmp(&a.time()).then(a.sub_url.cmp(&b.sub_url)).then(a.rank.cmp(&b.rank)));
    }

    /// Videos der Abo-Liste, auf Wunsch ohne die nur für Kanalmitglieder
    pub fn shown(&self, hide_members: bool) -> impl Iterator<Item = &FeedItem> {
        self.items.iter().filter(move |i| !(hide_members && i.members_only))
    }

    pub fn new_count(&self, hide_members: bool) -> usize {
        self.shown(hide_members).filter(|i| i.is_new).count()
    }

    /// Nach dem Besuch des Abos-Tabs: alles gesehen
    pub fn clear_new(&mut self) -> bool {
        let mut changed = false;
        for i in self.items.iter_mut().filter(|i| i.is_new) {
            i.is_new = false;
            changed = true;
        }
        changed
    }

    pub fn remove(&mut self, sub_url: &str) {
        self.subs.retain(|s| s.url != sub_url);
        self.items.retain(|i| i.sub_url != sub_url);
    }

    /// Als gesehen bzw. ungesehen markieren
    pub fn set_watched(&mut self, url: &str, watched: bool) -> bool {
        let key = video_key(url);
        let mut changed = if watched { self.watched.insert(key.clone()) } else { self.watched.remove(&key) };
        if watched {
            // Fertig gesehen: beim nächsten Mal wieder von vorn
            changed |= self.progress.remove(&key).is_some();
            self.titles.remove(&key);
        }
        for i in self.items.iter_mut().filter(|i| i.watched != watched && video_key(&i.url) == key) {
            i.watched = watched;
            changed = true;
        }
        changed
    }

    pub fn is_watched(&self, url: &str) -> bool {
        self.watched.contains(&video_key(url))
    }

    /// Stelle merken; `true`, wenn sich die Anzeige dadurch ändert (ganze Sekunde)
    pub fn set_progress(&mut self, url: &str, pos: f64, dur: f64) -> bool {
        let key = video_key(url);
        if pos < MIN_PROGRESS {
            self.titles.remove(&key);
            return self.progress.remove(&key).is_some();
        }
        let old = self.progress.insert(key, Progress { pos, dur, at: now() });
        old.is_none_or(|o| o.pos as u64 != pos as u64)
    }

    pub fn progress(&self, url: &str) -> Option<Progress> {
        self.progress.get(&video_key(url)).copied()
    }

    /// Titel zu einem angefangenen Video merken, wenn kein Abo ihn kennt
    pub fn set_title(&mut self, url: &str, title: &str) {
        let key = video_key(url);
        if !title.is_empty() && self.progress.contains_key(&key) && self.item(url).is_none() {
            self.titles.insert(key, title.to_string());
        }
    }

    pub fn item(&self, url: &str) -> Option<&FeedItem> {
        let key = video_key(url);
        self.items.iter().find(|i| video_key(&i.url) == key)
    }

    /// Angefangene Videos, zuletzt gesehene zuerst
    pub fn started(&self) -> Vec<(String, Progress)> {
        let mut v: Vec<_> = self.progress.iter().map(|(k, p)| (k.clone(), *p)).collect();
        v.sort_by_key(|(_, p)| std::cmp::Reverse(p.at));
        v
    }

    /// Ab hier weiterspielen
    pub fn resume_at(&self, url: &str) -> Option<f64> {
        self.progress(url).map(|p| (p.pos - REWIND).max(0.0))
    }

    /// Alle Videos (oder nur die eines Abos) als gesehen markieren.
    /// Liefert, was sich geändert hat, für `undo_watched`.
    pub fn mark_all_watched(&mut self, sub_url: Option<&str>, hide_members: bool) -> Vec<(String, Option<Progress>)> {
        let urls: Vec<String> = self
            .shown(hide_members)
            .filter(|i| !i.watched && sub_url.is_none_or(|s| i.sub_url == s))
            .map(|i| i.url.clone())
            .collect();
        let mut undo = vec![];
        for url in urls {
            let progress = self.progress(&url);
            // Dasselbe Video kann in zwei Abos stecken -> nur einmal
            if self.set_watched(&url, true) {
                undo.push((url, progress));
            }
        }
        undo
    }

    pub fn undo_watched(&mut self, undo: &[(String, Option<Progress>)]) {
        for (url, progress) in undo {
            self.set_watched(url, false);
            if let Some(p) = progress {
                self.progress.insert(video_key(url), *p);
            }
        }
    }

    pub fn mark_downloaded(&mut self, url: &str) -> bool {
        let key = video_key(url);
        let mut changed = self.downloaded.insert(key.clone());
        for i in self.items.iter_mut().filter(|i| !i.downloaded && video_key(&i.url) == key) {
            i.downloaded = true;
            changed = true;
        }
        changed
    }
}

/// Dasselbe Video trotz anderer Schreibweise (youtu.be, &t=…, Shorts) erkennen
pub fn video_key(url: &str) -> String {
    youtube_id(url).map_or_else(|| url.to_string(), |id| format!("https://www.youtube.com/watch?v={id}"))
}

/// YouTube-Kanal ohne Tab -> /videos (sonst kämen Shorts/Livestreams/Startseiten-Regale dazu)
pub fn normalize_url(url: &str) -> String {
    let url = url.trim().trim_end_matches('/');
    let is_yt_channel = crate::ytdlp::is_youtube(url)
        && ["/@", "/channel/", "/c/", "/user/"].iter().any(|p| url.contains(p));
    let has_tab = ["/videos", "/streams", "/shorts", "/playlists", "/featured", "/live", "/podcasts"]
        .iter()
        .any(|t| url.ends_with(t));
    if is_yt_channel && !has_tab { format!("{url}/videos") } else { url.to_string() }
}

#[derive(Deserialize)]
struct FlatEntry {
    #[serde(default)]
    availability: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    ie_key: Option<String>,
    #[serde(default)]
    timestamp: Option<f64>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<Thumb>,
    #[serde(default)]
    live_status: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
}

#[derive(Deserialize)]
struct Thumb {
    url: String,
    #[serde(default)]
    width: Option<u32>,
}

#[derive(Deserialize)]
struct FlatPlaylist {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    entries: Vec<Option<FlatEntry>>,
}

/// Wertet `yt-dlp --flat-playlist -J` aus: (Kanalname, Videos)
pub fn parse_flat(json: &str, sub_url: &str) -> Result<(String, Vec<FeedItem>), String> {
    let p: FlatPlaylist = serde_json::from_str(json).map_err(|e| format!("Unerwartete Antwort von yt-dlp: {e}"))?;
    let name = p
        .channel
        .or(p.uploader)
        .or_else(|| p.title.map(|t| t.trim_end_matches(" - Videos").to_string()))
        .unwrap_or_else(|| sub_url.to_string());
    let items = p
        .entries
        .into_iter()
        .flatten()
        // Angekündigte Premieren/Livestreams lassen sich noch nicht laden
        .filter(|e| !matches!(e.live_status.as_deref(), Some("is_upcoming" | "is_live")))
        .enumerate()
        .filter_map(|(rank, e)| {
            let url = e.url.clone().filter(|u| u.starts_with("http"))?;
            let id = e.id.clone().unwrap_or_else(|| url.clone());
            let youtube = e.ie_key.as_deref() == Some("Youtube") || crate::ytdlp::is_youtube(&url);
            let thumb_url = if youtube && e.id.is_some() {
                // Feste Vorschau (480×270 plus schwarze Balken, die beim Zuschneiden wegfallen) statt der wechselnden Links aus der Liste
                Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"))
            } else {
                e.thumbnail.clone().or_else(|| {
                    // Möglichst ~320 px breit
                    e.thumbnails.iter().min_by_key(|t| t.width.unwrap_or(0).abs_diff(320)).map(|t| t.url.clone())
                })
            };
            Some(FeedItem {
                title: e.title.clone().unwrap_or_else(|| id.clone()),
                channel: e.channel.clone().or(e.uploader.clone()).unwrap_or_else(|| name.clone()),
                id,
                url,
                sub_url: sub_url.to_string(),
                timestamp: e.timestamp.map(|t| t as i64),
                first_seen: 0,
                rank: rank as u32,
                duration: e.duration,
                thumb_url,
                downloaded: false,
                is_new: false,
                watched: false,
                members_only: e.availability.as_deref() == Some("subscriber_only"),
            })
        })
        .collect();
    Ok((name, items))
}

/// Fragt ein Abo per yt-dlp ab (blockierend, im Hintergrund aufrufen).
pub fn fetch(ytdlp: &Path, sub_url: &str, cookies_browser: &str) -> Result<(String, Vec<FeedItem>), String> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--flat-playlist", "-J", "--no-warnings", "--playlist-end", &PER_SUB.to_string()])
        .args(["--extractor-args", "youtubetab:approximate_date"]);
    if !cookies_browser.is_empty() {
        cmd.args(["--cookies-from-browser", cookies_browser]);
    }
    let out = cmd.arg("--").arg(sub_url).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp-Fehler");
        return Err(line.trim_start_matches("ERROR:").trim().to_string());
    }
    parse_flat(&String::from_utf8_lossy(&out.stdout), sub_url)
}

// ------------------------------------------------------- Vorschaubilder ----

pub fn thumbs_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("hyperbolic").join("thumbs")
}

/// Dateiname aus der Video-ID (oder einem Hash des Links), nur sichere Zeichen
pub fn thumb_path(item: &FeedItem) -> PathBuf {
    let safe = item.id.len() <= 64 && item.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let name = if safe {
        item.id.clone()
    } else {
        // FNV-1a: stabil über Programmstarts hinweg
        let h = item.id.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        format!("h{h:016x}")
    };
    thumbs_dir().join(format!("{name}.jpg"))
}

/// YouTube-Video-ID aus einem Link (watch, youtu.be, shorts, live, embed)
pub fn youtube_id(url: &str) -> Option<String> {
    if !crate::ytdlp::is_youtube(url) {
        return None;
    }
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (host_path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = host_path.split_once('/').map_or("", |(_, p)| p);
    let id = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("v="))
        .map(str::to_string)
        .or_else(|| {
            let mut parts = path.split('/');
            match parts.next()? {
                "shorts" | "live" | "embed" => parts.next().map(str::to_string),
                p if host_path.contains("youtu.be") => Some(p.to_string()),
                _ => None,
            }
        })?;
    let id: String = id.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    (id.len() >= 6).then_some(id)
}

/// Vorschaubild für einen beliebigen Download-Link (nur YouTube): (Pfad im Cache, Bild-URL)
pub fn thumb_for_url(url: &str) -> Option<(PathBuf, String)> {
    let id = youtube_id(url)?;
    Some((thumbs_dir().join(format!("{id}.jpg")), format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")))
}

/// Lädt ein einzelnes Bild in den Cache (blockierend)
pub fn fetch_thumb(url: &str, path: &Path) -> bool {
    if path.exists() {
        return false;
    }
    let _ = std::fs::create_dir_all(thumbs_dir());
    let tmp = path.with_extension("part");
    let ok = Command::new("curl")
        .args(["-sfL", "--max-time", "15", "-o"])
        .arg(&tmp)
        .arg("--")
        .arg(url)
        .status()
        .is_ok_and(|s| s.success());
    if ok && std::fs::rename(&tmp, path).is_ok() {
        true
    } else {
        let _ = std::fs::remove_file(&tmp);
        false
    }
}

/// Lädt fehlende Vorschaubilder (blockierend). Gibt zurück, ob neue dazugekommen sind.
pub fn fetch_thumbs(items: &[FeedItem]) -> bool {
    let _ = std::fs::create_dir_all(thumbs_dir());
    let mut any = false;
    for item in items {
        let (Some(url), path) = (&item.thumb_url, thumb_path(item)) else { continue };
        if path.exists() {
            continue;
        }
        let tmp = path.with_extension("part");
        let ok = Command::new("curl")
            .args(["-sfL", "--max-time", "15", "-o"])
            .arg(&tmp)
            .arg("--")
            .arg(url)
            .status()
            .is_ok_and(|s| s.success());
        if ok && std::fs::rename(&tmp, &path).is_ok() {
            any = true;
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    any
}

/// Alte Vorschaubilder löschen, die zu keinem Video in der Liste mehr gehören
/// (`extra`: weitere, z. B. die der Download-Liste)
pub fn prune_thumbs(items: &[FeedItem], extra: &[PathBuf]) {
    let mut keep: std::collections::HashSet<PathBuf> = items.iter().map(thumb_path).collect();
    keep.extend(extra.iter().cloned());
    if let Ok(dir) = std::fs::read_dir(thumbs_dir()) {
        for e in dir.flatten() {
            if !keep.contains(&e.path()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// "heute", "gestern", "vor 3 Tagen", "vor 2 Wochen", sonst Datum
pub fn fmt_relative(ts: i64) -> String {
    let days = (now() - ts).max(0) / 86400;
    match days {
        0 => "heute".into(),
        1 => "gestern".into(),
        2..=13 => format!("vor {days} Tagen"),
        14..=59 => format!("vor {} Wochen", days / 7),
        _ => crate::stats::fmt_date(ts.max(0) as u64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YT: &str = r#"{"_type":"playlist","id":"UCabc","title":"Testkanal - Videos","channel":"Testkanal","uploader":"Testkanal","entries":[
      {"_type":"url","ie_key":"Youtube","id":"vid00000001","url":"https://www.youtube.com/watch?v=vid00000001","title":"Neuestes","duration":615.0,"timestamp":1797000000,"thumbnails":[{"url":"https://i.ytimg.com/vi/vid00000001/hqdefault.jpg?sqp=x","width":168}]},
      {"_type":"url","ie_key":"Youtube","id":"vid00000002","url":"https://www.youtube.com/watch?v=vid00000002","title":"Premiere","live_status":"is_upcoming"},
      {"_type":"url","ie_key":"Youtube","id":"vid00000003","url":"https://www.youtube.com/watch?v=vid00000003","title":"Älter","duration":60.0,"timestamp":1796000000}
    ]}"#;

    #[test]
    fn parse_youtube_tab() {
        let (name, items) = parse_flat(YT, "https://www.youtube.com/@test/videos").unwrap();
        assert_eq!(name, "Testkanal");
        assert_eq!(items.len(), 2, "Premiere wird ausgelassen");
        assert_eq!(items[0].thumb_url.as_deref(), Some("https://i.ytimg.com/vi/vid00000001/hqdefault.jpg"));
        assert_eq!(items[0].timestamp, Some(1797000000));
        assert_eq!((items[0].rank, items[1].rank), (0, 1));
    }

    #[test]
    fn parse_rss_feed() {
        let rss = r#"{"_type":"playlist","title":"Mein Podcast","entries":[{"_type":"url_transparent","url":"http://x/ep2.mp3","title":"Folge 2","timestamp":1797000000,"thumbnail":"http://x/ep2.jpg"}]}"#;
        let (name, items) = parse_flat(rss, "http://x/feed.xml").unwrap();
        assert_eq!(name, "Mein Podcast");
        assert_eq!(items[0].id, "http://x/ep2.mp3");
        assert_eq!(items[0].thumb_url.as_deref(), Some("http://x/ep2.jpg"));
        assert!(thumb_path(&items[0]).file_name().unwrap().to_string_lossy().starts_with('h'));
    }

    #[test]
    fn merge_keeps_state_sorts_and_limits() {
        let mut s = Subs::default();
        let (_, a) = parse_flat(YT, "A").unwrap();
        s.merge("A", a, false);
        s.items[1].downloaded = true; // "Älter" geladen
        // Zweiter Kanal ohne Datum (z. B. RSS ohne pubDate) -> erstes Auftauchen = jetzt -> oben
        let b = vec![FeedItem { id: "b1".into(), url: "http://b/1".into(), title: "B".into(), channel: "B".into(), sub_url: "B".into(),
            timestamp: None, first_seen: 0, rank: 0, duration: None, thumb_url: None, downloaded: false, is_new: false, watched: false, members_only: false }];
        s.merge("B", b, false);
        assert_eq!(s.items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["B", "Neuestes", "Älter"]);
        // Erneute Abfrage: Status bleibt, nichts doppelt
        let (_, a2) = parse_flat(YT, "A").unwrap();
        s.merge("A", a2, false);
        assert_eq!(s.items.len(), 3);
        assert!(s.items.iter().find(|i| i.title == "Älter").unwrap().downloaded);
        // Limit pro Abo
        let many: Vec<FeedItem> = (0..PER_SUB + 5)
            .map(|n| FeedItem { id: format!("m{n}"), url: format!("http://m/{n}"), title: format!("M{n}"), channel: "M".into(), sub_url: "M".into(),
                timestamp: Some(1_000_000 - n as i64), first_seen: 0, rank: n as u32, duration: None, thumb_url: None, downloaded: false, is_new: false, watched: false, members_only: false })
            .collect();
        s.merge("M", many, false);
        assert_eq!(s.items.iter().filter(|i| i.sub_url == "M").count(), PER_SUB);
        s.remove("A");
        assert!(s.items.iter().all(|i| i.sub_url != "A"));
        assert!(s.mark_downloaded("http://b/1"));
        // Geladen gemerkt, auch nach Entfernen und Neu-Abonnieren
        assert!(s.mark_downloaded("https://www.youtube.com/watch?v=vid00000003"));
        let (_, a3) = parse_flat(YT, "A").unwrap();
        s.merge("A", a3, false);
        assert!(s.items.iter().find(|i| i.title == "Älter").unwrap().downloaded);
        assert!(!s.items.iter().find(|i| i.title == "Neuestes").unwrap().downloaded);
    }

    #[test]
    fn members_only_hidden_until_public() {
        let json = |a: &str| {
            format!(r#"{{"title":"K","entries":[{{"id":"vid00000009","url":"https://www.youtube.com/watch?v=vid00000009","title":"M","availability":{a}}}]}}"#)
        };
        let mut s = Subs::default();
        s.merge("A", parse_flat(&json(r#""subscriber_only""#), "A").unwrap().1, true);
        assert_eq!((s.shown(true).count(), s.shown(false).count()), (0, 1));
        assert_eq!((s.new_count(true), s.new_count(false)), (0, 1));
        assert!(s.mark_all_watched(None, true).is_empty(), "Ausgeblendetes bleibt ungesehen");
        s.clear_new();
        s.merge("A", parse_flat(&json("null"), "A").unwrap().1, true);
        assert_eq!((s.items.len(), s.new_count(true)), (1, 1), "frei geworden = neu");
    }

    #[test]
    fn youtube_ids() {
        for (u, id) in [
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1", "dQw4w9WgXcQ"),
            ("https://youtu.be/dQw4w9WgXcQ?si=x", "dQw4w9WgXcQ"),
            ("https://www.youtube.com/shorts/abcDEF12345", "abcDEF12345"),
            ("https://m.youtube.com/watch?feature=x&v=dQw4w9WgXcQ", "dQw4w9WgXcQ"),
        ] {
            assert_eq!(youtube_id(u).as_deref(), Some(id), "{u}");
        }
        assert_eq!(youtube_id("https://www.youtube.com/@kanal"), None);
        assert_eq!(youtube_id("https://vimeo.com/123456"), None);
        assert!(thumb_for_url("https://youtu.be/dQw4w9WgXcQ").unwrap().1.ends_with("/vi/dQw4w9WgXcQ/hqdefault.jpg"));
    }

    #[test]
    fn watched_is_independent_of_downloaded() {
        let mut s = Subs::default();
        s.merge("A", parse_flat(YT, "A").unwrap().1, false);
        // Laden allein heißt nicht gesehen; andere Link-Schreibweise trifft dasselbe Video
        s.mark_downloaded("https://youtu.be/vid00000001?t=5");
        let first = |s: &Subs| s.items.iter().find(|i| i.id == "vid00000001").unwrap().clone();
        assert!(first(&s).downloaded && !first(&s).watched);
        assert!(s.set_watched("https://www.youtube.com/watch?v=vid00000001&t=9", true));
        assert!(first(&s).watched);
        // bleibt nach Speichern und Neu-Abonnieren erhalten
        let mut s: Subs = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        s.remove("A");
        s.merge("A", parse_flat(YT, "A").unwrap().1, false);
        assert!(first(&s).watched);
        // und zurück auf ungesehen
        assert!(s.set_watched("https://www.youtube.com/watch?v=vid00000001", false));
        assert!(!first(&s).watched && first(&s).downloaded);
        assert!(!s.set_watched("https://www.youtube.com/watch?v=vid00000001", false));
    }

    #[test]
    fn progress_resume_and_watched() {
        let mut s = Subs::default();
        let url = "https://www.youtube.com/watch?v=vid00000001";
        assert!(!s.set_progress(url, 4.0, 600.0), "Anfang nicht merken");
        assert!(s.set_progress(url, 120.2, 600.0));
        assert!(!s.set_progress(url, 120.7, 600.0), "gleiche Sekunde");
        assert_eq!(s.resume_at("https://youtu.be/vid00000001"), Some(117.7));
        let mut s: Subs = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s.progress(url).unwrap().pos, 120.7);
        // zurück an den Anfang gespult -> wieder von vorn
        assert!(s.set_progress(url, 2.0, 600.0));
        assert_eq!(s.resume_at(url), None);
        s.set_progress(url, 300.0, 600.0);
        let link = "https://example.com/v";
        s.set_progress(link, 30.0, 60.0);
        s.set_title(link, "Ein Stream");
        s.progress.get_mut(link).unwrap().at += 5;
        assert_eq!(s.started()[0].0, link, "zuletzt gesehen zuerst");
        assert_eq!(s.titles.get(link).map(String::as_str), Some("Ein Stream"));
        s.set_watched(link, true);
        assert!(s.titles.is_empty());
        assert!(s.set_watched(url, true));
        assert_eq!(s.progress(url), None);
    }

    #[test]
    fn mark_all_and_undo() {
        let mut s = Subs::default();
        s.merge("A", parse_flat(YT, "A").unwrap().1, false);
        s.merge("B", parse_flat(YT, "B").unwrap().1, false);
        let url = s.items[0].url.clone();
        s.items.push(FeedItem { id: "x".into(), url: "http://x".into(), sub_url: "B".into(), ..s.items[0].clone() });
        s.set_progress(&url, 50.0, 100.0);
        let already = s.items.iter().map(|i| i.url.clone()).find(|u| *u != url && u != "http://x");
        if let Some(u) = &already {
            s.set_watched(u, true);
        }
        let undo = s.mark_all_watched(Some("A"), true);
        assert!(s.items.iter().filter(|i| i.sub_url == "A").all(|i| i.watched));
        assert!(!s.is_watched("http://x"), "anderes Abo bleibt");
        s.undo_watched(&undo);
        assert!(!s.is_watched(&url));
        assert_eq!(s.progress(&url).unwrap().pos, 50.0);
        if let Some(u) = &already {
            assert!(s.is_watched(u), "vorher Gesehenes bleibt gesehen");
        }
        s.mark_all_watched(None, true);
        assert!(s.items.iter().all(|i| i.watched));
    }

    #[test]
    fn new_marker() {
        let mut s = Subs::default();
        let (_, a) = parse_flat(YT, "A").unwrap();
        s.merge("A", a, false);
        assert_eq!(s.new_count(true), 0, "erstes Abonnieren markiert nichts");
        let b = vec![FeedItem { id: "x".into(), url: "http://x".into(), title: "X".into(), channel: "A".into(), sub_url: "A".into(),
            timestamp: None, first_seen: 0, rank: 0, duration: None, thumb_url: None, downloaded: false, is_new: false, watched: false, members_only: false }];
        s.merge("A", b, true);
        assert_eq!(s.new_count(true), 1);
        assert!(s.clear_new());
        assert_eq!(s.new_count(true), 0);
    }

    #[test]
    fn youtube_channel_gets_videos_tab() {
        assert_eq!(normalize_url("https://www.youtube.com/@kanal"), "https://www.youtube.com/@kanal/videos");
        assert_eq!(normalize_url("https://www.youtube.com/@kanal/"), "https://www.youtube.com/@kanal/videos");
        assert_eq!(normalize_url("https://www.youtube.com/channel/UCx/streams"), "https://www.youtube.com/channel/UCx/streams");
        assert_eq!(normalize_url("https://www.youtube.com/playlist?list=PL1"), "https://www.youtube.com/playlist?list=PL1");
        assert_eq!(normalize_url("https://example.com/feed.xml"), "https://example.com/feed.xml");
    }
}
