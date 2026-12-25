//! Abgleich mit dem Sync-Server (sync-server/PROTOKOLL.md).
//!
//! Hyperbolic merkt sich zu jedem Eintrag, wie er beim letzten Blick aussah. Ein Vergleich mit dem
//! jetzigen Stand ergibt die Änderungen – auch Löschungen und auch ohne Verbindung. Je Eintrag
//! gewinnt die neueste Änderung.

use crate::stats::{Download, Entry, Stats, Stream};
use crate::subs::{self, Later, Progress, Subs, Subscription};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// So viele Änderungen höchstens je Anfrage
const BATCH: usize = 2000;

/// Was sich einzeln abschalten lässt: (Beschriftung, Arten)
pub const PARTS: [(&str, &[&str]); 4] = [
    ("Abos", &["sub"]),
    ("Gesehen und Stellen", &["video"]),
    ("Später ansehen", &["later"]),
    ("Statistik", &["download", "sponsor", "stream", "totals"]),
];

/// Was in subs.json und was in stats.json liegt
pub const SUBS_KINDS: &[&str] = &["sub", "video", "later"];
pub const STATS_KINDS: &[&str] = PARTS[3].1;

/// Kopplungs-Link: `<Adresse>/#key=<Schlüssel>`. Was hinter # steht, schickt kein Browser an den Server.
pub fn pair_link(url: &str, key: &str) -> String {
    let key: String = key.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("{}/#key={key}", url.trim_end_matches('/'))
}

/// Adresse und Schlüssel aus einem Kopplungs-Link
pub fn parse_pair(link: &str) -> Option<(String, String)> {
    let (url, key) = link.trim().split_once("#key=")?;
    let (mut out, mut rest) = (vec![], key.as_bytes());
    while let [b, tail @ ..] = rest {
        let hex = tail.get(..2).filter(|_| *b == b'%').and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(*b));
        rest = if hex.is_some() { &tail[2..] } else { tail };
    }
    let key = String::from_utf8(out).ok()?;
    (!url.is_empty() && !key.is_empty()).then(|| (url.trim_end_matches('/').to_string(), key))
}

/// (Art, Schlüssel) -> Inhalt
type Records = BTreeMap<(String, String), Value>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Known {
    /// Letzte Änderung, Unix-Zeit in ms
    t: i64,
    /// Prüfsumme des Inhalts; `None` = hier nicht (mehr) vorhanden
    h: Option<u64>,
    /// Muss noch zum Server
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dirty: bool,
    /// Stammt von einem anderen Gerät
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    other: bool,
}

/// Liegt in sync.json, nicht in den Einstellungen: So landet der Schlüssel in keinem Backup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sync {
    pub url: String,
    pub key: String,
    pub name: String,
    device: String,
    since: i64,
    /// Einmal vollständig mit dem Server zusammengeführt
    joined: bool,
    pub last_ok: u64,
    /// Adresse der Webseite laut Server: ganzer Link oder ":Port". Leer bei alten Servern.
    web: String,
    /// Arten, die nicht abgeglichen werden
    off: Vec<String>,
    /// Art -> Schlüssel -> Stand
    known: BTreeMap<String, BTreeMap<String, Known>>,
    /// Ist `Known::other` überall bekannt? 0: Stand von vor 0.13.7, 1: wird gerade nachgeholt, 2: ja
    origins: u8,
    /// subs.json oder stats.json ist nicht zu öffnen: Was hier fehlt, ist dann keine Änderung
    #[serde(skip)]
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Request {
    device: String,
    name: String,
    app: String,
    since: i64,
    changes: Vec<Change>,
    #[serde(skip)]
    url: String,
    #[serde(skip)]
    key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    kind: String,
    key: String,
    updated: i64,
    #[serde(default)]
    device: String,
    data: Value,
}

#[derive(Debug, Deserialize)]
pub struct Reply {
    seq: i64,
    more: bool,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    web: String,
    changes: Vec<Change>,
}

/// Was sich durch den Abgleich geändert hat
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    pub changed: bool,
    pub subs_added: bool,
    /// Es gibt noch mehr zu holen oder zu schicken
    pub again: bool,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// FNV-1a: bleibt über Programmversionen gleich
fn hash(kind: &str, v: &Value) -> u64 {
    let mut v = v.clone();
    // Fallen Titel aus der Abo-Liste, ist das keine Änderung am Video
    if kind == "video" && let Some(o) = v.as_object_mut() {
        o.remove("title");
        o.remove("at");
    }
    v.to_string().bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn sub_key(s: &Subscription) -> String {
    s.channel_id.clone().unwrap_or_else(|| s.url.clone())
}

fn stat_key(at: u64, id: &str, url: &str) -> String {
    format!("{at}/{}", if id.is_empty() { url } else { id })
}

fn plain<T: Serialize>(v: &T) -> Value {
    let mut v = serde_json::to_value(v).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        o.remove("foreign");
    }
    v
}

/// Der jetzige Stand als Einträge
fn collect(subs: &Subs, stats: &Stats) -> Records {
    let mut out = Records::new();
    let mut put = |kind: &str, key: String, v: Value| {
        out.insert((kind.to_string(), key), v);
    };
    let titles: BTreeMap<String, &str> = subs.items.iter().map(|i| (subs::video_key(&i.url), i.title.as_str())).collect();
    let title = |k: &String| subs.titles.get(k).map(String::as_str).or_else(|| titles.get(k).copied());
    for k in &subs.watched {
        put("video", k.clone(), json!({ "url": k, "title": title(k), "watched": true }));
    }
    for (k, p) in subs.progress.iter().filter(|(k, _)| !subs.watched.contains(*k)) {
        put("video", k.clone(), json!({ "url": k, "title": title(k), "watched": false, "pos": p.pos, "dur": p.dur, "at": p.at }));
    }
    for s in &subs.subs {
        put("sub", sub_key(s), plain(s));
    }
    for l in &subs.later {
        put("later", subs::video_key(&l.url), plain(l));
    }
    for d in &stats.downloads {
        put("download", stat_key(d.timestamp, &d.id, &d.title), plain(d));
    }
    for e in &stats.entries {
        let mut e = e.clone();
        // Alte Einträge: ein Modus für alle Segmente
        for i in 0..e.segments.len() {
            e.segments[i].action = Some(e.action(&e.segments[i]));
        }
        e.mode = None;
        put("sponsor", stat_key(e.timestamp, &e.id, &e.url), plain(&e));
    }
    for s in &stats.streams {
        put("stream", stat_key(s.created, &s.entry.id, &s.entry.url), plain(s));
    }
    for (k, v) in &stats.totals {
        put("totals", k.clone(), v.clone());
    }
    out
}

/// Statistik, von der bekannt ist, dass sie von einem anderen Gerät stammt
fn foreign(stats: &Stats) -> Vec<(&'static str, String)> {
    let sponsor = stats.entries.iter().filter(|e| e.foreign).map(|e| ("sponsor", stat_key(e.timestamp, &e.id, &e.url)));
    let stream = stats.streams.iter().filter(|s| s.entry.foreign).map(|s| ("stream", stat_key(s.created, &s.entry.id, &s.entry.url)));
    sponsor.chain(stream).collect()
}

/// Einen Eintrag übernehmen; `own`: stammt von diesem Gerät
fn apply(kind: &str, key: &str, data: &Value, own: bool, subs: &mut Subs, stats: &mut Stats, out: &mut Outcome) {
    let is_link = |url: &str| crate::player::is_link(std::path::Path::new(url));
    fn read<T: for<'a> Deserialize<'a>>(v: &Value) -> Option<T> {
        serde_json::from_value(v.clone()).ok()
    }
    out.changed = true;
    match kind {
        // Der Schlüssel ist zugleich die Adresse. Dateien anderer Geräte gehen dieses nichts an
        "video" if !own && !is_link(key) => {}
        "video" => {
            let watched = data["watched"] == true;
            subs.set_watched(key, watched);
            let (pos, dur) = (data["pos"].as_f64().unwrap_or(0.0), data["dur"].as_f64().unwrap_or(0.0));
            if watched || !subs.restore_progress(key, Progress { pos, dur, at: data["at"].as_f64().unwrap_or(0.0) as i64 }) {
                return;
            }
            if let Some(t) = data["title"].as_str() {
                subs.set_title(key, t);
            }
        }
        "sub" => {
            let i = subs.subs.iter().position(|s| sub_key(s) == key);
            // Links kommen von anderen Geräten und gehen an yt-dlp und mpv
            match (read::<Subscription>(data).filter(|s| is_link(&s.url)), i) {
                (Some(s), Some(i)) if s.url == subs.subs[i].url => subs.subs[i] = s,
                (Some(s), Some(i)) => {
                    // Gleicher Kanal unter anderem Link: eigenen Link behalten, daran hängen die Videos
                    subs.subs[i].hide_words = s.hide_words;
                    subs.subs[i].name = s.name;
                }
                (Some(s), None) => {
                    if subs.import(vec![s]) > 0 {
                        out.subs_added = true;
                    }
                }
                (None, Some(i)) if data.is_null() => {
                    let s = subs.subs.remove(i);
                    subs.items.retain(|x| x.sub_url != s.url);
                }
                _ => {}
            }
        }
        "later" => {
            let i = subs.later.iter().position(|l| subs::video_key(&l.url) == key);
            match (read::<Later>(data).filter(|l| is_link(&l.url)), i) {
                (Some(l), Some(i)) => subs.later[i] = l,
                (Some(l), None) => subs.later.push(l),
                (None, _) if data.is_null() => subs.remove_later(key),
                _ => {}
            }
        }
        "download" => {
            stats.downloads.retain(|d| stat_key(d.timestamp, &d.id, &d.title) != key);
            stats.downloads.extend(read::<Download>(data));
        }
        "sponsor" => {
            stats.entries.retain(|e| stat_key(e.timestamp, &e.id, &e.url) != key);
            stats.entries.extend(read::<Entry>(data).map(|e| Entry { foreign: !own, ..e }));
        }
        "stream" => {
            stats.streams.retain(|s| stat_key(s.created, &s.entry.id, &s.entry.url) != key);
            stats.streams.extend(read::<Stream>(data).map(|mut s| {
                s.entry.foreign = !own;
                s
            }));
        }
        "totals" if data.is_null() => {
            stats.totals.remove(key);
        }
        "totals" => {
            stats.totals.insert(key.to_string(), data.clone());
        }
        _ => {}
    }
}

impl Sync {
    pub fn path() -> PathBuf {
        Subs::path().with_file_name("sync.json")
    }

    pub fn load() -> Self {
        let mut s: Self = crate::store::json(&Self::path()).unwrap_or_default();
        if s.name.is_empty() {
            s.name = std::fs::read_to_string("/etc/hostname").map(|h| h.trim().to_string()).ok().filter(|h| !h.is_empty()).unwrap_or_else(|| "PC".into());
        }
        s
    }

    pub fn save(&self) {
        if self.paused {
            return; // der Stand ist unvollständig
        }
        // Enthält den Zugangsschlüssel: nur für den Nutzer lesbar
        if let Ok(s) = serde_json::to_string(self) {
            let _ = crate::store::write(&Self::path(), &s, true);
        }
    }

    /// Diese Arten fehlen hier nach einem Dateischaden. Das sind keine Löschungen: wieder vom Server
    /// holen. `true`, wenn es etwas zu holen gibt.
    fn restore(&mut self, kinds: &[&str]) -> bool {
        let any = kinds.iter().any(|k| self.known.get(*k).is_some_and(|m| m.values().any(|k| k.h.is_some())));
        if any {
            self.known.retain(|k, _| !kinds.contains(&k.as_str()));
            (self.since, self.joined) = (0, false);
        }
        any
    }

    /// Beim Start: Fehlt eine der beiden Dateien, ist das keine Löschung, die auf die anderen Geräte gehört.
    /// `true`, wenn der Stand vom Server zurückkommt.
    pub fn check_files(&mut self, subs: Option<&Subs>, stats: Option<&Stats>, locked: impl Fn(&Path) -> bool) -> bool {
        // Lässt sie sich nur nicht öffnen, ist sie vielleicht heil: dann bis zum nächsten Start gar nicht abgleichen
        self.paused = locked(&Subs::path()) || locked(&Stats::path());
        let mut missing = false;
        if !self.paused {
            missing |= subs.is_none() && self.restore(SUBS_KINDS);
            missing |= stats.is_none() && self.restore(STATS_KINDS);
        }
        if missing {
            self.save();
        }
        missing
    }

    pub fn active(&self) -> bool {
        !self.url.is_empty() && !self.key.is_empty()
    }

    /// Verbunden und nicht angehalten: Nur dann darf etwas an den Server gehen
    pub fn ready(&self) -> bool {
        self.active() && !self.paused
    }

    /// Mit einem Server verbinden. Beim ersten Abgleich wird zusammengeführt.
    pub fn connect(&mut self, url: &str, key: &str) {
        let url = url.trim().trim_end_matches('/');
        self.url = if url.is_empty() || url.contains("://") { url.to_string() } else { format!("http://{url}") };
        self.key = key.trim().to_string();
        self.rejoin();
    }

    /// Nächstes Mal wieder ganz von vorn zusammenführen (neuer Server, Backup eingespielt)
    pub fn rejoin(&mut self) {
        (self.since, self.joined, self.origins) = (0, false, 2);
        self.known.clear();
        if self.device.is_empty() {
            self.device = std::fs::read_to_string("/proc/sys/kernel/random/uuid").map(|s| s.trim().to_string()).unwrap_or_else(|_| format!("{:x}", now_ms()));
        }
    }

    /// Link zur Webseite mit der Statistik, sofern bekannt
    pub fn web_link(&self) -> Option<String> {
        if self.web.is_empty() {
            return Some(self.url.clone()); // Server vor 0.2: alles auf einem Port
        }
        if self.web.starts_with("http://") || self.web.starts_with("https://") {
            return Some(self.web.clone());
        }
        // Nur der Port: gilt für denselben Rechner, nicht für einen Reverse-Proxy
        let port: u16 = self.web.strip_prefix(':')?.parse().ok()?;
        let host = self.url.strip_prefix("http://")?.split('/').next()?;
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        Some(format!("http://{host}:{port}"))
    }

    fn collect(&self, subs: &Subs, stats: &Stats) -> Records {
        let mut r = collect(subs, stats);
        r.retain(|(kind, _), _| !self.off.contains(kind));
        r
    }

    pub fn part_on(&self, part: usize) -> bool {
        PARTS[part].1.iter().all(|k| !self.off.iter().any(|o| o == k))
    }

    /// Einen Teil an- oder abschalten. Danach wird neu zusammengeführt, um Verpasstes nachzuholen.
    pub fn set_part(&mut self, part: usize, on: bool) {
        self.off.retain(|o| !PARTS[part].1.contains(&o.as_str()));
        if !on {
            self.off.extend(PARTS[part].1.iter().map(|k| k.to_string()));
        }
        self.rejoin();
    }

    /// Änderungen seit dem letzten Mal festhalten. `true`, wenn es welche gibt.
    pub fn note(&mut self, subs: &Subs, stats: &Stats) -> bool {
        // Angehalten sähe alles aus wie gelöscht
        !self.paused && self.note_at(&self.collect(subs, stats), now_ms())
    }

    fn note_at(&mut self, current: &Records, now: i64) -> bool {
        // Vor dem ersten Zusammenführen ist unklar, wie alt der eigene Stand ist: dann hat der Server Vorrang.
        // Außer der Eintrag war schon abgeglichen, dann ist es eine echte Änderung.
        let stamp = |k: &Known, joined: bool| if joined || k.t > 1 || k.t == 1 && !k.dirty { now.max(k.t + 1) } else { 1 };
        let mut any = false;
        for ((kind, key), v) in current {
            let k = self.known.entry(kind.clone()).or_default().entry(key.clone()).or_default();
            let h = Some(hash(kind, v));
            if k.h != h {
                *k = Known { t: stamp(k, self.joined), h, dirty: true, other: false };
                any = true;
            }
        }
        for (kind, keys) in &mut self.known {
            for (key, k) in keys.iter_mut().filter(|(_, k)| k.h.is_some()) {
                if !current.contains_key(&(kind.clone(), key.clone())) {
                    *k = Known { t: stamp(k, self.joined), h: None, dirty: true, other: false };
                    any = true;
                }
            }
        }
        any
    }

    pub fn request(&self, subs: &Subs, stats: &Stats) -> Request {
        // Erst alles holen, dann schicken: so überschreibt ein neues Gerät nichts
        let changes = if self.joined { self.changes(&self.collect(subs, stats), true) } else { vec![] };
        Request {
            device: self.device.clone(),
            name: self.name.clone(),
            app: format!("Hyperbolic {}", crate::version()),
            since: self.since,
            changes: changes.into_iter().take(BATCH).collect(),
            url: self.url.clone(),
            key: self.key.clone(),
        }
    }

    fn changes(&self, current: &Records, dirty_only: bool) -> Vec<Change> {
        let mut out = vec![];
        for (kind, keys) in &self.known {
            for (key, k) in keys.iter().filter(|(_, k)| k.dirty || !dirty_only) {
                let data = current.get(&(kind.clone(), key.clone())).cloned().unwrap_or_default();
                out.push(Change { kind: kind.clone(), key: key.clone(), updated: k.t, device: self.device.clone(), data });
            }
        }
        out
    }

    /// Antwort einarbeiten
    pub fn finish(&mut self, sent: &Request, reply: Reply, subs: &mut Subs, stats: &mut Stats) -> Outcome {
        if sent.url != self.url || sent.key != self.key || sent.since != self.since {
            return Outcome::default(); // inzwischen umgestellt
        }
        if reply.reset {
            // Der Server hat jetzt einen älteren oder leeren Bestand. Alles noch einmal anbieten, mit den
            // richtigen Zeiten: So gewinnt, was seit der Sicherung dazukam.
            (self.since, self.joined) = (0, false);
            if self.origins < 2 {
                // Noch nicht nachgeholt: wenigstens das, was die Statistik selbst weiß
                self.origins = 1;
                for (kind, key) in foreign(stats) {
                    if let Some(k) = self.known.get_mut(kind).and_then(|m| m.get_mut(&key)) {
                        k.other = true;
                    }
                }
            }
            // Fremde Statistik bringt ihr eigenes Gerät mit, sonst stünde sie beim falschen.
            for (kind, m) in &mut self.known {
                let stats = STATS_KINDS.contains(&kind.as_str());
                for k in m.values_mut().filter(|k| !stats || !k.other) {
                    // Schon abgeglichen, also kein Stand unbekannten Alters mehr (Zeit 1): siehe `stamp`
                    if !k.dirty {
                        k.t = k.t.max(2);
                    }
                    k.dirty = true;
                }
            }
            return Outcome { again: true, ..Default::default() };
        }
        // Was während der Anfrage passiert ist, zählt als eigene Änderung
        self.note(subs, stats);
        for c in &sent.changes {
            if let Some(k) = self.known.get_mut(&c.kind).and_then(|m| m.get_mut(&c.key))
                && k.t == c.updated
            {
                k.dirty = false;
            }
        }
        let mut out = self.take(reply.changes, subs, stats);
        self.since = reply.seq;
        self.last_ok = crate::stats::now();
        self.web = reply.web;
        if !reply.more && !self.joined {
            self.joined = true;
            out.again = true;
        }
        match self.origins {
            _ if reply.more => {}
            0 => {
                // Einmal alles ansehen, um die Herkunft nachzutragen. Erst jetzt: Mit `since` 0 fiele eine ersetzte Datenbank nicht auf.
                (self.since, self.origins) = (0, 1);
                out.again = true;
            }
            _ => self.origins = 2,
        }
        out.again |= reply.more || self.known.values().flat_map(|m| m.values()).any(|k| k.dirty);
        out
    }

    fn take(&mut self, changes: Vec<Change>, subs: &mut Subs, stats: &mut Stats) -> Outcome {
        let mut out = Outcome::default();
        let mut taken = vec![];
        for c in changes.into_iter().filter(|c| !self.off.contains(&c.kind)).collect::<Vec<_>>() {
            let known = self.known.entry(c.kind.clone()).or_default().entry(c.key.clone()).or_default();
            if known.dirty && known.t > c.updated {
                continue; // eigene Änderung ist neuer und geht mit der nächsten Anfrage raus
            }
            if self.origins == 1 && !known.dirty && known.t == c.updated {
                known.other = c.device != self.device;
                continue; // schon bekannt, es fehlte nur die Herkunft
            }
            *known = Known { t: c.updated, h: None, dirty: false, other: c.device != self.device };
            apply(&c.kind, &c.key, &c.data, c.device == self.device, subs, stats, &mut out);
            taken.push((c.kind, c.key));
        }
        if !taken.is_empty() {
            // Prüfsumme aus dem, was hier daraus wurde – sonst ginge es als Änderung zurück
            let current = self.collect(subs, stats);
            for (kind, key) in taken {
                let h = current.get(&(kind.clone(), key.clone())).map(|v| hash(&kind, v));
                if let Some(k) = self.known.get_mut(&kind).and_then(|m| m.get_mut(&key)) {
                    k.h = h;
                }
            }
        }
        out
    }

    // ---- Datei statt Server ----

    /// Alles als Datei, z. B. für die Android-App
    pub fn export(&mut self, subs: &Subs, stats: &Stats) -> String {
        if self.device.is_empty() {
            self.rejoin();
        }
        // Ohne Server gibt es keine Zeiten zu den Einträgen: dann gilt der Stand von jetzt
        let mut s = self.clone();
        s.off.clear(); // die Datei enthält immer alles
        if !s.active() {
            s.known.clear();
            s.joined = true;
        }
        let current = s.collect(subs, stats);
        s.note_at(&current, now_ms());
        json!({ "app": "hyperbolic-sync", "format": 1, "records": s.changes(&current, false) }).to_string()
    }

    /// Datei mit dem eigenen Stand zusammenführen: Es kommt nur dazu, gelöscht wird nichts.
    pub fn import(&mut self, text: &str, subs: &mut Subs, stats: &mut Stats) -> Result<(usize, Outcome), String> {
        #[derive(Deserialize)]
        struct File {
            app: String,
            format: u32,
            records: Vec<Change>,
        }
        let f: File = serde_json::from_str(text).map_err(|_| "Das ist keine Sync-Datei.".to_string())?;
        if f.app != "hyperbolic-sync" || f.format != 1 {
            return Err("Diese Sync-Datei kennt Hyperbolic nicht.".into());
        }
        let current = collect(subs, stats);
        let mut out = Outcome::default();
        let mut n = 0;
        for c in f.records.into_iter().filter(|c| !c.data.is_null()) {
            let take = match (c.kind.as_str(), current.get(&(c.kind.clone(), c.key.clone()))) {
                (_, None) => true,
                // Gesehen schlägt angefangen, sonst zählt das zuletzt Geschaute
                ("video", Some(own)) => own["watched"] != true && (c.data["watched"] == true || c.data["at"].as_f64() > own["at"].as_f64()),
                ("totals", Some(own)) => *own != c.data,
                _ => false,
            };
            if take {
                apply(&c.kind, &c.key, &c.data, !self.device.is_empty() && c.device == self.device, subs, stats, &mut out);
                n += 1;
            }
        }
        Ok((n, out))
    }
}

/// Anfrage an den Server (blockierend, im Hintergrund aufrufen)
pub fn send(r: &Request, timeout: Duration) -> Result<Reply, String> {
    use ureq::tls::{RootCerts, TlsConfig};
    // Zertifikate des Systems: im Homelab ist oft eine eigene CA im Spiel
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(5)))
        .http_status_as_error(false)
        .max_redirects(0)
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into();
    let mut res = agent.post(format!("{}/api/sync", r.url)).header("Authorization", format!("Bearer {}", r.key)).send_json(r).map_err(|e| match e {
        ureq::Error::Timeout(_) => "Server antwortet nicht".to_string(),
        // Ein still betriebener Server legt bei falschem Schlüssel einfach auf
        ureq::Error::Io(e) if matches!(e.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => "Server antwortet nicht, oder der Zugangsschlüssel ist falsch".to_string(),
        ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::Io(_) => "Server nicht erreichbar".to_string(),
        ureq::Error::BadUri(_) => "Adresse ist ungültig".to_string(),
        e => format!("Verbindung fehlgeschlagen: {e}"),
    })?;
    match res.status().as_u16() {
        200 => {}
        401 => return Err("Zugangsschlüssel falsch".into()),
        301 | 302 | 307 | 308 => return Err("Der Server leitet weiter. Die Adresse muss wohl mit https:// beginnen".into()),
        502..=504 => return Err("Der Reverse-Proxy erreicht den Server nicht, oder der Zugangsschlüssel ist falsch".into()),
        s => return Err(format!("Server meldet Fehler {s}")),
    }
    res.body_mut().with_config().limit(64 << 20).read_json().map_err(|_| "Unter der Adresse antwortet kein Hyperbolic-Sync-Server".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Server im Kleinen: neueste Änderung gewinnt
    #[derive(Default)]
    struct Fake(Vec<(i64, Change)>);

    impl Fake {
        fn handle(&mut self, r: &Request) -> Reply {
            for c in &r.changes {
                let i = self.0.iter().position(|(_, o)| (&o.kind, &o.key) == (&c.kind, &c.key));
                if i.is_some_and(|i| self.0[i].1.updated >= c.updated) {
                    continue;
                }
                let seq = self.0.iter().map(|x| x.0).max().unwrap_or(0) + 1;
                if let Some(i) = i {
                    self.0.remove(i);
                }
                self.0.push((seq, c.clone()));
            }
            let changes = self.0.iter().filter(|(s, c)| *s > r.since && (r.since == 0 || c.device != r.device)).map(|x| x.1.clone()).collect();
            Reply { seq: self.0.iter().map(|x| x.0).max().unwrap_or(0), more: false, reset: false, web: String::new(), changes }
        }
    }

    #[derive(Default)]
    struct Pc {
        sync: Sync,
        subs: Subs,
        stats: Stats,
    }

    impl Pc {
        fn new() -> Self {
            let mut p = Self::default();
            p.sync.connect("server:8080", "geheim");
            p
        }
        fn sync(&mut self, s: &mut Fake) -> usize {
            let mut sent = 0;
            for _ in 0..10 {
                self.sync.note(&self.subs, &self.stats);
                let r = self.sync.request(&self.subs, &self.stats);
                sent += r.changes.len();
                let reply = s.handle(&r);
                if !self.sync.finish(&r, reply, &mut self.subs, &mut self.stats).again {
                    return sent;
                }
            }
            panic!("kommt nicht zur Ruhe");
        }
    }

    const V: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";

    include!("../sync-server/testfaelle.rs");

    struct Shared(Pc, Option<Request>);

    impl Client for Shared {
        fn request(&mut self) -> Value {
            self.0.sync.note(&self.0.subs, &self.0.stats);
            let r = self.0.sync.request(&self.0.subs, &self.0.stats);
            json!(self.1.insert(r))
        }
        fn reply(&mut self, reply: &Value) {
            // Ohne neue Anfrage gilt die Antwort dem jetzigen Stand
            let sent = self.1.take().unwrap_or_else(|| self.0.sync.request(&self.0.subs, &self.0.stats));
            let p = &mut self.0;
            p.sync.finish(&sent, serde_json::from_value(reply.clone()).unwrap(), &mut p.subs, &mut p.stats);
        }
        fn user(&mut self, a: &Value) {
            let (subs, video, channel) = (&mut self.0.subs, a["video"].as_str().unwrap_or_default(), a["kanal"].as_str().unwrap_or_default());
            match a["was"].as_str().unwrap() {
                "stelle" => assert!(subs.set_progress(video, a["pos"].as_f64().unwrap(), a["dur"].as_f64().unwrap())),
                "gesehen" => assert!(subs.set_watched(video, true)),
                "vorhanden" => subs.subs.push(Subscription { channel_id: Some(channel.into()), ..sub("https://www.youtube.com/@kanal/videos") }),
                "abbestellen" => subs.subs.retain(|s| s.channel_id.as_deref() != Some(channel)),
                w => panic!("{w}"),
            }
        }
        fn state(&self) -> Value {
            let s = &self.0.subs;
            let sorted = |mut l: Vec<String>| { l.sort(); l };
            json!({
                "gesehen": sorted(s.watched.iter().cloned().collect()),
                "stelle": s.progress.iter().map(|(k, p)| (k.clone(), json!(p.pos))).collect::<serde_json::Map<_, _>>(),
                "abos": sorted(s.subs.iter().filter_map(|s| s.channel_id.clone()).collect()),
                "spaeter": sorted(s.later.iter().map(|l| l.url.clone()).collect()),
            })
        }
    }

    #[test]
    fn shared_cases() {
        run_client(true, || Shared(Pc::new(), None));
    }

    fn sub(url: &str) -> Subscription {
        let url = if url.contains("://") { url.to_string() } else { format!("https://{url}") };
        Subscription { url: url.clone(), name: url.into(), channel_id: None, hide_words: String::new() }
    }

    #[test]
    fn two_devices_stay_in_step() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        assert_ne!(a.sync.device, b.sync.device);
        a.subs.subs = vec![sub("A"), sub("beide")];
        a.subs.set_progress(V, 300.0, 600.0);
        b.subs.subs = vec![sub("B"), sub("beide")];
        a.sync(&mut s);
        b.sync(&mut s);
        a.sync(&mut s);
        for p in [&a, &b] {
            assert_eq!(p.subs.subs.len(), 3, "zusammengeführt");
            assert_eq!(p.subs.progress(V).unwrap().pos, 300.0);
        }
        // Ruhe, wenn nichts passiert – kein Hin und Her
        assert_eq!((a.sync(&mut s), b.sync(&mut s), a.sync(&mut s)), (0, 0, 0));
        // B schaut zu Ende und bestellt ab
        b.subs.set_watched(V, true);
        b.subs.subs.retain(|x| x.url != "https://A");
        assert_eq!(b.sync(&mut s), 2);
        a.sync(&mut s);
        assert!(a.subs.is_watched(V) && a.subs.progress(V).is_none());
        assert_eq!(a.subs.subs.len(), 2, "Abbestellen kommt an");
        assert_eq!(a.sync(&mut s), 0);
    }

    #[test]
    fn lost_files_are_no_deletions() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        a.subs.subs = vec![sub("A")];
        a.subs.set_watched(V, true);
        a.stats.totals.insert("x".into(), json!(1));
        a.sync(&mut s);
        b.sync(&mut s);
        // subs.json ist weg; an der Statistik hat sich währenddessen etwas getan
        a.subs = Subs::default();
        a.stats.totals.insert("x".into(), json!(2));
        assert!(a.sync.restore(SUBS_KINDS));
        a.sync(&mut s);
        b.sync(&mut s);
        for p in [&a, &b] {
            assert!(p.subs.is_watched(V) && p.subs.subs.len() == 1, "kommt zurück und bleibt beim anderen");
            assert_eq!(p.stats.totals["x"], 2);
        }
        assert_eq!((a.sync(&mut s), b.sync(&mut s)), (0, 0));
        // Nur nicht zu öffnen: nichts anfassen, nur anhalten
        let known = serde_json::to_string(&a.sync).unwrap();
        assert!(!a.sync.check_files(None, Some(&a.stats), |p| p == Subs::path()));
        assert!(!a.sync.ready() && !a.sync.note(&Subs::default(), &Stats::default()));
        assert_eq!(serde_json::to_string(&a.sync).unwrap(), known);
        assert!(!a.sync.check_files(Some(&a.subs), Some(&a.stats), |_| false) && !a.sync.paused);
        // Neu installiert, noch nie abgeglichen: nichts zu tun
        assert!(!Pc::new().sync.restore(SUBS_KINDS));
    }

    #[test]
    fn origin_is_added_to_old_files() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        let d = |id: &str| Download { timestamp: 1, id: id.into(), title: id.into(), site: "Youtube".into(), duration: 1.0, bytes: 1 };
        a.stats.downloads = vec![d("a")];
        b.stats.downloads = vec![d("b")];
        for _ in 0..2 {
            a.sync(&mut s);
            b.sync(&mut s);
        }
        // sync.json, wie 0.13.6 sie schrieb
        let mut old = serde_json::to_value(&a.sync).unwrap();
        old.as_object_mut().unwrap().remove("origins");
        for k in old["known"]["download"].as_object_mut().unwrap().values_mut() {
            k.as_object_mut().unwrap().remove("other");
        }
        a.sync = serde_json::from_value(old).unwrap();
        assert_eq!(a.sync(&mut s), 0);
        assert_eq!(a.sync.origins, 2);
        // Eine leere Datenbank bekommt vom PC nur seinen eigenen Download
        let mut s = Fake::default();
        let r = a.sync.request(&a.subs, &a.stats);
        let reset = Reply { seq: 0, more: false, reset: true, web: String::new(), changes: vec![] };
        a.sync.finish(&r, reset, &mut a.subs, &mut a.stats);
        a.sync(&mut s);
        assert_eq!(s.0.iter().map(|x| x.1.key.as_str()).collect::<Vec<_>>(), ["1/a"]);
        assert_eq!(a.stats.downloads.len(), 2, "hier bleibt beides");
    }

    #[test]
    fn server_restored_from_a_backup() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        a.sync(&mut s);
        b.sync(&mut s);
        a.subs.subs = vec![sub("A"), sub("weg")];
        a.subs.set_progress(V, 100.0, 600.0);
        a.sync(&mut s);
        let backup = s.0.clone();
        std::thread::sleep(Duration::from_millis(2));
        a.subs.set_progress(V, 300.0, 600.0);
        a.subs.subs.pop();
        a.sync(&mut s);
        b.sync(&mut s);
        s.0 = backup;
        for p in [&mut a, &mut b] {
            // So antwortet der Server, sobald jemand mehr kennt als er
            let r = p.sync.request(&p.subs, &p.stats);
            let reset = Reply { seq: 0, more: false, reset: true, web: String::new(), changes: vec![] };
            assert!(p.sync.finish(&r, reset, &mut p.subs, &mut p.stats).again);
        }
        b.sync(&mut s);
        a.sync(&mut s);
        b.sync(&mut s);
        for p in [&a, &b] {
            assert_eq!((p.subs.progress(V).unwrap().pos, p.subs.subs.len()), (300.0, 1), "neuer als die Sicherung");
        }
        assert_eq!((a.sync(&mut s), b.sync(&mut s)), (0, 0));
    }

    #[test]
    fn web_link_follows_the_server() {
        let link = |url: &str, web: &str| Sync { url: url.into(), web: web.into(), ..Default::default() }.web_link();
        assert_eq!(link("http://nas:8080", "").as_deref(), Some("http://nas:8080"));
        assert_eq!(link("http://nas:8080", ":8081").as_deref(), Some("http://nas:8081"));
        assert_eq!(link("http://nas", ":8081").as_deref(), Some("http://nas:8081"));
        assert_eq!(link("http://[fd00::1]:8080", ":8081").as_deref(), Some("http://[fd00::1]:8081"));
        assert_eq!(link("https://sync.example.de", ":8081"), None);
        assert_eq!(link("https://sync.example.de", "http://nas:8081").as_deref(), Some("http://nas:8081"));
        assert_eq!(link("http://nas:8080", "file:///etc/passwd"), None);
    }

    #[test]
    fn pair_link_round_trip() {
        for (url, key) in [("http://192.168.1.10:8080", "abc+1/ä %&#=x"), ("https://x.de/sync", "0123456789ab")] {
            assert_eq!(parse_pair(&pair_link(url, key)), Some((url.into(), key.into())));
        }
        assert_eq!(pair_link("http://h:1/", "a+b"), "http://h:1/#key=a%2Bb");
        assert_eq!(parse_pair("http://h/#key=50%"), Some(("http://h".into(), "50%".into())));
        assert_eq!((parse_pair("http://h"), parse_pair("http://h/#key=")), (None, None));
    }

    #[test]
    fn parts_can_be_switched_off() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        b.sync.set_part(0, false);
        assert!(!b.sync.part_on(0) && b.sync.part_on(1));
        a.subs.subs = vec![sub("A")];
        b.subs.subs = vec![sub("B")];
        a.subs.set_watched(V, true);
        for _ in 0..2 {
            a.sync(&mut s);
            b.sync(&mut s);
        }
        assert!(b.subs.is_watched(V));
        assert_eq!((a.subs.subs.len(), b.subs.subs.len()), (1, 1), "Abos bleiben getrennt");
        // Wieder an: Verpasstes kommt nach, nichts geht verloren
        b.sync.set_part(0, true);
        b.sync(&mut s);
        a.sync(&mut s);
        assert_eq!((a.subs.subs.len(), b.subs.subs.len()), (2, 2));
    }

    #[test]
    fn offline_changes_keep_their_time() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        a.sync(&mut s);
        b.sync(&mut s);
        // A ohne Verbindung um 10:00, B um 11:00; A meldet sich erst danach
        let t = now_ms() + 1000;
        a.subs.set_progress(V, 100.0, 600.0);
        a.sync.note_at(&a.sync.collect(&a.subs, &a.stats), t);
        b.subs.set_progress(V, 400.0, 600.0);
        b.sync.note_at(&b.sync.collect(&b.subs, &b.stats), t + 3_600_000);
        b.sync(&mut s);
        a.sync(&mut s);
        b.sync(&mut s);
        assert_eq!((a.subs.progress(V).unwrap().pos, b.subs.progress(V).unwrap().pos), (400.0, 400.0));
    }

    #[test]
    fn statistics_add_up_without_double_counting() {
        let (mut s, mut a, mut b) = (Fake::default(), Pc::new(), Pc::new());
        a.stats.stream(V, true).watched = 60.0;
        b.stats.stream(V, true).watched = 40.0;
        b.stats.streams[0].created += 1;
        for _ in 0..2 {
            a.sync(&mut s);
            b.sync(&mut s);
        }
        // Weiterschauen auf A verändert nur den eigenen Eintrag
        a.stats.stream(V, true).watched += 5.0;
        a.sync(&mut s);
        b.sync(&mut s);
        for p in [&a, &b] {
            assert_eq!((p.stats.streams.len(), p.stats.streams.iter().map(|x| x.watched).sum::<f64>()), (2, 105.0));
        }
        // Backup/Neuanfang: nichts wird doppelt
        a.sync.rejoin();
        a.sync(&mut s);
        assert_eq!(a.stats.streams.len(), 2);
        assert_eq!(a.stats.streams.iter().filter(|x| !x.entry.foreign).count(), 1);
    }

    #[test]
    fn unusable_records_do_not_bounce() {
        let (mut s, mut a) = (Fake::default(), Pc::new());
        let c = |kind: &str, data| Change { kind: kind.into(), key: "x".into(), updated: 5, device: "z".into(), data };
        // Stelle unter 10 s merkt sich Hyperbolic nicht; "neu" kennt es nicht
        s.0 = vec![(1, c("video", json!({ "pos": 3, "dur": 60 }))), (2, c("neu", json!({ "a": 1 }))), (3, c("sub", json!("kaputt"))),
            // Nur Links ins Netz dürfen an yt-dlp und mpv
            (4, Change { key: "y".into(), ..c("sub", json!({ "url": "file:///etc/passwd", "name": "x", "channel_id": null, "hide_words": "" })) }), (5, c("later", json!({ "url": "--script=x" }))),
            (6, Change { key: "file:///etc/passwd".into(), ..c("video", json!({ "watched": false, "pos": 30, "dur": 60 })) })];
        assert_eq!((a.sync(&mut s), a.sync(&mut s)), (0, 0));
        assert_eq!(s.0.len(), 6);
        assert!(a.subs.subs.is_empty() && a.subs.later.is_empty() && a.subs.progress.is_empty());
    }

    #[test]
    fn file_exchange_only_adds() {
        let (mut a, mut b) = (Pc::default(), Pc::default());
        a.subs.subs = vec![sub("A")];
        a.subs.set_watched(V, true);
        b.subs.subs = vec![sub("B")];
        b.subs.set_progress(V, 50.0, 600.0);
        let file = a.sync.export(&a.subs, &a.stats);
        let (n, out) = b.sync.import(&file, &mut b.subs, &mut b.stats).unwrap();
        assert!(n == 2 && out.subs_added && b.subs.is_watched(V) && b.subs.subs.len() == 2);
        assert_eq!(b.sync.import(&file, &mut b.subs, &mut b.stats).unwrap().0, 0);
        assert!(b.sync.import("{}", &mut b.subs, &mut b.stats).is_err());
    }
}
