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
    /// YouTube-Kanal-ID (UC…): erkennt denselben Kanal trotz anderer Schreibweise
    #[serde(default)]
    pub channel_id: Option<String>,
    /// Videos mit diesen Wörtern im Titel ausblenden (mit Komma getrennt)
    #[serde(default)]
    pub hide_words: String,
}

/// Eintrag der Merkliste "Später ansehen"
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Later {
    pub url: String,
    pub title: Option<String>,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub duration: Option<f64>,
}

/// Was in den Abos nicht auftaucht
#[derive(Debug, Clone, Default)]
pub struct Hide {
    members: bool,
    words: Vec<String>,
    per_sub: std::collections::HashMap<String, Vec<String>>,
}

impl Hide {
    pub fn new(members: bool, words: &str, subs: &[Subscription]) -> Self {
        let per_sub = subs.iter().filter(|s| !s.hide_words.is_empty()).map(|s| (s.url.clone(), split_words(&s.hide_words))).collect();
        Self { members, words: split_words(words), per_sub }
    }

    pub fn hides(&self, i: &FeedItem) -> bool {
        (self.members && i.members_only) || self.word_hit(i)
    }

    /// Wegen eines Stichworts ausgeblendet?
    pub fn word_hit(&self, i: &FeedItem) -> bool {
        let own = self.per_sub.get(&i.sub_url);
        if self.words.is_empty() && own.is_none() {
            return false;
        }
        let title = i.title.to_lowercase();
        self.words.iter().chain(own.into_iter().flatten()).any(|w| title.contains(w))
    }
}

fn split_words(s: &str) -> Vec<String> {
    s.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).collect()
}

/// Suche: alle Wörter müssen in Titel oder Kanal vorkommen
pub fn matches_search(i: &FeedItem, search: &str) -> bool {
    if search.trim().is_empty() {
        return true;
    }
    let text = format!("{} {}", i.title, i.channel).to_lowercase();
    search.to_lowercase().split_whitespace().all(|w| text.contains(w))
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
    /// Merkliste "Später ansehen", zuletzt gemerkte unten
    #[serde(default)]
    pub later: Vec<Later>,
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

/// Zählt Speichervorgänge (Abos und Statistik): Anlass für den Sync, nach Änderungen zu sehen
pub static SAVES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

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

    /// `None`: keine oder keine lesbare Datei
    pub fn load() -> Option<Self> {
        let mut s: Self = crate::store::json(&Self::path())?;
        // Gesehenes bleibt bis zum nächsten Start gemerkt, damit "Rückgängig" funktioniert
        let watched = std::mem::take(&mut s.watched);
        s.later.retain(|l| !watched.contains(&video_key(&l.url)));
        s.watched = watched;
        Some(s)
    }

    pub fn save(&self) {
        SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = crate::store::write(&Self::path(), &s, false);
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

    /// Videos der Abo-Liste ohne Ausgeblendetes (Mitglieder-Videos, Stichwörter)
    pub fn shown<'a>(&'a self, hide: &'a Hide) -> impl Iterator<Item = &'a FeedItem> {
        self.items.iter().filter(|i| !hide.hides(i))
    }

    pub fn new_count(&self, hide: &Hide) -> usize {
        self.shown(hide).filter(|i| i.is_new).count()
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

    /// Stelle samt Zeitpunkt übernehmen (Sync); `false`, wenn es nichts zu merken gibt
    pub fn restore_progress(&mut self, url: &str, p: Progress) -> bool {
        let key = video_key(url);
        if p.pos < MIN_PROGRESS {
            self.progress.remove(&key);
            self.titles.remove(&key);
            return false;
        }
        self.progress.insert(key, p);
        true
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

    /// Diese Videos als gesehen markieren. Liefert, was sich geändert hat, für `undo_watched`.
    pub fn mark_all_watched(&mut self, urls: Vec<String>) -> Vec<(String, Option<Progress>)> {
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

    /// Merkliste ohne schon Gesehenes
    pub fn later(&self) -> impl Iterator<Item = &Later> {
        self.later.iter().filter(|l| !self.is_watched(&l.url))
    }

    pub fn is_later(&self, url: &str) -> bool {
        let key = video_key(url);
        self.later().any(|l| video_key(&l.url) == key)
    }

    /// Auf die Merkliste setzen; ein gesehenes Video gilt damit wieder als ungesehen
    pub fn add_later(&mut self, entry: Later) {
        self.remove_later(&entry.url);
        if self.is_watched(&entry.url) {
            self.set_watched(&entry.url, false);
        }
        self.later.push(entry);
    }

    pub fn remove_later(&mut self, url: &str) {
        let key = video_key(url);
        self.later.retain(|l| video_key(&l.url) != key);
    }

    /// Gibt es das Abo schon (auch unter anderem Link)?
    pub fn has_sub(&self, url: &str, channel_id: Option<&str>) -> bool {
        let id = channel_id.or_else(|| channel_id_in(url));
        self.subs.iter().any(|s| s.url == url || (id.is_some() && (s.channel_id.as_deref() == id || channel_id_in(&s.url) == id)))
    }

    /// Neue Abos aus einer Liste übernehmen; liefert die Anzahl
    pub fn import(&mut self, list: Vec<Subscription>) -> usize {
        let before = self.subs.len();
        for s in list {
            if !self.has_sub(&s.url, s.channel_id.as_deref()) {
                self.subs.push(s);
            }
        }
        self.subs.len() - before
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

/// Kanal-ID aus einem Link wie youtube.com/channel/UC…
fn channel_id_in(url: &str) -> Option<&str> {
    let id = url.split_once("youtube.com/channel/")?.1.split(['/', '?', '#']).next()?;
    is_channel_id(id).then_some(id)
}

fn is_channel_id(s: &str) -> bool {
    s.len() == 24 && s.starts_with("UC") && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Abos als CSV, gleich aufgebaut wie bei Google Takeout – so lesen es auch andere Programme
pub fn to_csv(subs: &[Subscription]) -> String {
    let field = |s: &str| if s.contains(['"', ',', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() };
    let mut out = String::from("Channel Id,Channel Url,Channel Title\n");
    for s in subs {
        let id = s.channel_id.as_deref().or_else(|| channel_id_in(&s.url)).unwrap_or_default();
        out += &format!("{},{},{}\n", field(id), field(&s.url), field(&s.name));
    }
    out
}

/// Liest den eigenen Export und die Abo-Liste aus Google Takeout (Spaltennamen je nach Sprache
/// verschieden, deshalb zählt nur der Inhalt: Link, Kanal-ID, Name).
pub fn parse_csv(text: &str) -> Vec<Subscription> {
    csv_rows(text.trim_start_matches('\u{feff}'))
        .into_iter()
        .filter_map(|row| {
            let id = row.iter().map(|f| f.trim()).find(|f| is_channel_id(f)).map(str::to_string);
            let link = row.iter().map(|f| f.trim()).find(|f| f.starts_with("https://") || f.starts_with("http://"));
            let url = match (link, &id) {
                (Some(l), _) if l.contains(char::is_whitespace) => return None,
                (Some(l), _) if crate::ytdlp::is_youtube(l) => normalize_url(&l.replacen("http://", "https://", 1)),
                (Some(l), _) => normalize_url(l),
                (None, Some(id)) => format!("https://www.youtube.com/channel/{id}/videos"),
                (None, None) => return None,
            };
            let name = row.iter().map(|f| f.trim()).rfind(|f| !f.is_empty() && Some(*f) != link && Some(*f) != id.as_deref());
            Some(Subscription { name: name.unwrap_or(&url).to_string(), channel_id: id.or_else(|| channel_id_in(&url).map(str::to_string)), url, hide_words: String::new() })
        })
        .collect()
}

fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field, mut quoted) = (vec![], vec![], String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            '\r' if !quoted => {}
            c => field.push(c),
        }
    }
    row.push(field);
    rows.push(row);
    rows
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

/// Link aus der Eingabe: auch `@name`, eine Kanal-ID oder youtube.com ohne https. `None`: ein Suchwort.
pub fn channel_link(input: &str) -> Option<String> {
    let input = input.trim();
    if input.starts_with("http://") || input.starts_with("https://") {
        Some(input.to_string())
    } else if input.contains(char::is_whitespace) {
        None
    } else if input.len() > 1 && input.starts_with('@') {
        Some(format!("https://www.youtube.com/{input}"))
    } else if is_channel_id(input) {
        Some(format!("https://www.youtube.com/channel/{input}"))
    } else {
        (input.contains('/') && crate::ytdlp::is_youtube(input)).then(|| format!("https://{input}"))
    }
}

/// Treffer der Kanalsuche
#[derive(Debug, PartialEq)]
pub struct Channel {
    pub id: String,
    pub name: String,
    /// `@name · 21,4 Mio. Abonnenten`, soweit bekannt
    pub about: String,
    pub verified: bool,
}

impl Channel {
    pub fn url(&self) -> String {
        format!("https://www.youtube.com/channel/{}/videos", self.id)
    }
}

/// Kanäle nach Namen suchen (blockierend)
pub fn search_channels(ytdlp: &Path, query: &str, cookies_browser: &str) -> Result<Vec<Channel>, String> {
    let query: String = query.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    // `sp` ist YouTubes Filter „nur Kanäle“
    let url = format!("https://www.youtube.com/results?search_query={query}&sp=EgIQAg%3D%3D");
    parse_channels(&flat(ytdlp, &["--playlist-end", "8"], &url, cookies_browser)?)
}

fn parse_channels(json: &str) -> Result<Vec<Channel>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("Unerwartete Antwort von yt-dlp: {e}"))?;
    Ok(v["entries"].as_array().into_iter().flatten().filter_map(|e| {
        let id = e["channel_id"].as_str().or(e["id"].as_str()).filter(|i| is_channel_id(i))?;
        let name = e["channel"].as_str().or(e["title"].as_str())?;
        let about = [e["uploader_id"].as_str().map(str::to_string), e["channel_follower_count"].as_u64().map(|n| format!("{} Abonnenten", fmt_count(n)))];
        Some(Channel { id: id.into(), name: name.into(), about: about.into_iter().flatten().collect::<Vec<_>>().join("  ·  "), verified: e["channel_is_verified"] == true })
    }).collect())
}

/// 950, 12.300, 21,4 Mio.
fn fmt_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{}.{:03}", n / 1_000, n % 1_000),
        _ => format!("{} Mio.", format!("{:.1}", n as f64 / 1e6).replace('.', ",").trim_end_matches(",0")),
    }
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
    channel_id: Option<String>,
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

/// Antwort auf eine Abo-Abfrage
pub struct Feed {
    pub name: String,
    pub channel_id: Option<String>,
    pub items: Vec<FeedItem>,
}

/// Mehrere Abos gleichzeitig abfragen (höchstens 4), Reihenfolge bleibt
pub fn fetch_many(ytdlp: &Path, urls: Vec<String>, cookies_browser: &str) -> Vec<(String, Result<Feed, String>)> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..urls.len().min(4) {
            s.spawn(|| {
                while let Some(url) = urls.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let res = fetch(ytdlp, url, cookies_browser);
                    out.lock().unwrap().push((url.clone(), res));
                }
            });
        }
    });
    out.into_inner().unwrap()
}

/// Titel, Kanal und Länge eines einzelnen Videos (für die Merkliste)
pub fn fetch_info(ytdlp: &Path, url: &str, cookies_browser: &str) -> Option<(String, String, Option<f64>)> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--no-warnings", "--no-playlist", "--playlist-items", "1", "--skip-download", "--print", "%(.{title,channel,uploader,duration})j"]);
    if !cookies_browser.is_empty() {
        cmd.args(["--cookies-from-browser", cookies_browser]);
    }
    let out = cmd.arg("--").arg(url).stdin(Stdio::null()).output().ok()?;
    let v: serde_json::Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().next()?).ok()?;
    let channel = v["channel"].as_str().or(v["uploader"].as_str()).unwrap_or_default();
    Some((v["title"].as_str()?.to_string(), channel.to_string(), v["duration"].as_f64()))
}

/// Liste als JSON von yt-dlp holen
fn flat(ytdlp: &Path, options: &[&str], url: &str, cookies_browser: &str) -> Result<String, String> {
    let mut cmd = Command::new(ytdlp);
    cmd.args(["--flat-playlist", "-J", "--no-warnings"]).args(options);
    if !cookies_browser.is_empty() {
        cmd.args(["--cookies-from-browser", cookies_browser]);
    }
    let out = cmd.arg("--").arg(url).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().rev().find(|l| l.contains("ERROR")).unwrap_or("yt-dlp-Fehler");
        return Err(line.trim_start_matches("ERROR:").trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Fragt ein Abo per yt-dlp ab (blockierend, im Hintergrund aufrufen).
pub fn fetch(ytdlp: &Path, sub_url: &str, cookies_browser: &str) -> Result<Feed, String> {
    let json = flat(ytdlp, &["--playlist-end", &PER_SUB.to_string(), "--extractor-args", "youtubetab:approximate_date"], sub_url, cookies_browser)?;
    let (name, items) = parse_flat(&json, sub_url)?;
    let channel_id = serde_json::from_str::<FlatPlaylist>(&json).ok().and_then(|p| p.channel_id).filter(|_| sub_url.contains("/videos"));
    Ok(Feed { name, channel_id, items })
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
/// "gerade eben", "vor 5 Min.", "vor 3 Std.", danach das Datum
pub fn fmt_ago(ts: i64) -> String {
    match (now() - ts).max(0) / 60 {
        0 => "gerade eben".into(),
        m @ 1..=59 => format!("vor {m} Min."),
        m @ 60..=1439 => format!("vor {} Std.", m / 60),
        _ => crate::stats::fmt_date(ts.max(0) as u64),
    }
}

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
        let hide = Hide::new(true, "", &[]);
        let mut s = Subs::default();
        s.merge("A", parse_flat(&json(r#""subscriber_only""#), "A").unwrap().1, true);
        assert_eq!((s.shown(&hide).count(), s.shown(&Hide::default()).count()), (0, 1));
        assert_eq!((s.new_count(&hide), s.new_count(&Hide::default())), (0, 1));
        s.clear_new();
        s.merge("A", parse_flat(&json("null"), "A").unwrap().1, true);
        assert_eq!((s.items.len(), s.new_count(&hide)), (1, 1), "frei geworden = neu");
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

    fn unwatched(s: &Subs, sub: &str) -> Vec<String> {
        s.items.iter().filter(|i| !i.watched && i.sub_url == sub).map(|i| i.url.clone()).collect()
    }

    fn sub(url: &str, name: &str, id: Option<&str>) -> Subscription {
        Subscription { url: url.into(), name: name.into(), channel_id: id.map(str::to_string), hide_words: String::new() }
    }

    const UC: &str = "UCabcdefghijklmnopqrstuv";

    #[test]
    fn csv_takeout_and_own_export() {
        // Takeout, deutsch, mit Komma und Anführungszeichen im Namen
        let takeout = format!("\u{feff}Kanal-ID,Kanal-URL,Kanaltitel\r\n{UC},http://www.youtube.com/channel/{UC},\"Meier, \"\"Max\"\"\"\r\n\r\n");
        let list = parse_csv(&takeout);
        assert_eq!(list, [sub(&format!("https://www.youtube.com/channel/{UC}/videos"), "Meier, \"Max\"", Some(UC))]);
        // Eigener Export und zurück
        let own = vec![sub("https://www.youtube.com/@test/videos", "Test, der", Some(UC)), sub("https://x.de/feed.xml", "Feed", None)];
        assert_eq!(parse_csv(&to_csv(&own)), own);
        assert!(parse_csv("PK\u{3}\u{4}irgendwas\nNur Text,ohne Link").is_empty());
    }

    #[test]
    fn import_skips_known_channels() {
        let mut s = Subs { subs: vec![sub("https://www.youtube.com/@test/videos", "Test", Some(UC))], ..Default::default() };
        // Derselbe Kanal, einmal als /channel/UC…, dazu ein neuer doppelt
        let n = s.import(vec![sub(&format!("https://www.youtube.com/channel/{UC}/videos"), "Test", None), sub("https://x/1", "Neu", None), sub("https://x/1", "Neu", None)]);
        assert_eq!((n, s.subs.len()), (1, 2));
        assert!(s.has_sub(&format!("https://www.youtube.com/channel/{UC}/videos"), None));
    }

    #[test]
    fn words_hide_globally_or_per_channel() {
        let mut s = Subs::default();
        s.merge("A", parse_flat(YT, "A").unwrap().1, true);
        s.merge("B", parse_flat(YT, "B").unwrap().1, true);
        let count = |h: &Hide| s.shown(h).count();
        assert_eq!(count(&Hide::new(false, " , ", &[])), 4);
        assert_eq!(count(&Hide::new(false, "NEUES, xyz", &[])), 2);
        let mut a = sub("A", "A", None);
        a.hide_words = "älter".into();
        assert_eq!(count(&Hide::new(false, "", &[a])), 3);
        assert!(matches_search(&s.items[0], "neuestes TESTKANAL") && matches_search(&s.items[0], " "));
        assert!(!matches_search(&s.items[0], "neuestes fehlt"));
    }

    #[test]
    fn watch_later() {
        let mut s = Subs::default();
        let l = |u: &str| Later { url: u.into(), title: None, channel: String::new(), duration: None };
        s.add_later(l("https://youtu.be/dQw4w9WgXcQ"));
        s.add_later(l("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert_eq!(s.later().count(), 1, "nicht doppelt");
        s.set_watched("https://www.youtube.com/watch?v=dQw4w9WgXcQ", true);
        assert!(!s.is_later("https://youtu.be/dQw4w9WgXcQ"), "gesehen = erledigt");
        s.set_watched("https://www.youtube.com/watch?v=dQw4w9WgXcQ", false);
        assert!(s.is_later("https://youtu.be/dQw4w9WgXcQ"), "Rückgängig");
        s.remove_later("https://youtu.be/dQw4w9WgXcQ");
        assert!(s.later.is_empty());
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
        let undo = s.mark_all_watched(unwatched(&s, "A"));
        assert!(s.items.iter().filter(|i| i.sub_url == "A").all(|i| i.watched));
        assert!(!s.is_watched("http://x"), "anderes Abo bleibt");
        s.undo_watched(&undo);
        assert!(!s.is_watched(&url));
        assert_eq!(s.progress(&url).unwrap().pos, 50.0);
        if let Some(u) = &already {
            assert!(s.is_watched(u), "vorher Gesehenes bleibt gesehen");
        }
        s.mark_all_watched(s.items.iter().map(|i| i.url.clone()).collect());
        assert!(s.items.iter().all(|i| i.watched));
    }

    #[test]
    fn new_marker() {
        let mut s = Subs::default();
        let (_, a) = parse_flat(YT, "A").unwrap();
        s.merge("A", a, false);
        assert_eq!(s.new_count(&Hide::default()), 0, "erstes Abonnieren markiert nichts");
        let b = vec![FeedItem { id: "x".into(), url: "http://x".into(), title: "X".into(), channel: "A".into(), sub_url: "A".into(),
            timestamp: None, first_seen: 0, rank: 0, duration: None, thumb_url: None, downloaded: false, is_new: false, watched: false, members_only: false }];
        s.merge("A", b, true);
        assert_eq!(s.new_count(&Hide::default()), 1);
        assert!(s.clear_new());
        assert_eq!(s.new_count(&Hide::default()), 0);
    }

    #[test]
    fn channel_link_or_search_word() {
        let id = "UCsBjURrPoezykLs9EqgamOA";
        for (i, o) in [("https://example.com/feed.xml", Some("https://example.com/feed.xml".to_string())), (" @kanal ", Some("https://www.youtube.com/@kanal".into())),
            ("youtube.com/@kanal", Some("https://youtube.com/@kanal".into())), (id, Some(format!("https://www.youtube.com/channel/{id}"))),
            ("veritasium", None), ("AC/DC", None), ("youtube.com", None), ("@ kanal", None), ("@", None), ("", None)] {
            assert_eq!(channel_link(i), o, "{i}");
        }
    }

    #[test]
    fn channel_search_results() {
        let id = "UCsBjURrPoezykLs9EqgamOA";
        let json = format!(r#"{{"entries":[{{"id":"{id}","channel_id":"{id}","channel":"Fireship","uploader_id":"@Fireship","channel_follower_count":4120000,"channel_is_verified":true}},
            {{"id":"{id}","title":"Klein","channel_follower_count":null}},{{"id":"dQw4w9WgXcQ","title":"Ein Video"}},null]}}"#);
        let c = parse_channels(&json).unwrap();
        assert_eq!(c, [Channel { id: id.into(), name: "Fireship".into(), about: "@Fireship  ·  4,1 Mio. Abonnenten".into(), verified: true },
            Channel { id: id.into(), name: "Klein".into(), about: String::new(), verified: false }]);
        assert!(parse_channels("kaputt").is_err());
        assert_eq!([950, 12_045, 21_400_000, 3_000_000].map(fmt_count), ["950", "12.045", "21,4 Mio.", "3 Mio."]);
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
