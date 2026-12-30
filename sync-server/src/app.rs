//! Was auf welchem Port geht. Sync-Port: nur Abgleich, mit dem Zugangsschlüssel der Geräte.
//! Web-Port: Statistik und Verwaltung, mit eigenem Passwort. Keines öffnet die andere Seite.

use crate::{db::{Db, DeviceKey, Record}, overview};
use hyper::Method;
use serde::{Deserialize, Serialize};
use qrcodegen::{QrCode, QrCodeEcc};
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_SYNC: usize = 8 << 20;
/// Ein einzelner Eintrag; üblich sind wenige hundert Byte
const MAX_DATA: usize = 64 << 10;
const MAX_LOGIN: usize = 4 << 10;
/// So viele falsche Passwörter je Adresse, dann ist Pause
const TRIES: u32 = 10;
const PAUSE: Duration = Duration::from_secs(15 * 60);
/// Eine Anmeldung gilt so lange nach dem letzten Aufruf
const SESSION: Duration = Duration::from_secs(7 * 24 * 3600);

/// Falsche Schlüssel höchstens so oft melden, sonst füllt ein Angriff das Protokoll
const LOG_EVERY: Duration = Duration::from_secs(60);

/// „Angemeldet bleiben“, 90 Tage
const REMEMBER: i64 = 90 * 86_400_000;
/// So viele eigene Schlüssel höchstens
const MAX_KEYS: usize = 50;
/// Was ein eingeschränkter Schlüssel lesen und schreiben darf
const LIMITED: [&str; 4] = ["video", "later", "sub", "stream"];

pub const HTML: &str = "text/html; charset=utf-8";
const JSON: &str = "application/json";
const SCRIPT: &str = "text/javascript; charset=utf-8";

#[derive(Clone, Copy, PartialEq)]
pub enum Side {
    Sync,
    Web,
}

pub struct Head {
    pub method: Method,
    pub path: String,
    pub query: String,
    pub bearer: String,
    pub ip: IpAddr,
    /// Der Inhalt ist als JSON angekündigt. Fremde Webseiten können das nicht ohne Rückfrage des Browsers.
    pub json: bool,
}

pub struct Reply {
    pub status: u16,
    pub kind: &'static str,
    pub body: String,
}

impl Reply {
    fn json(v: Value) -> Self {
        Self { status: 200, kind: JSON, body: v.to_string() }
    }
    fn file(kind: &'static str, text: &str) -> Self {
        Self { status: 200, kind, body: text.into() }
    }
    pub fn error(status: u16, text: &str) -> Self {
        Self { status, kind: JSON, body: json!({ "error": text }).to_string() }
    }
    /// Direkt als Text, ohne Umweg über `Value`: Der bräuchte bei großen Beständen ein Vielfaches an Speicher
    fn db_text(r: rusqlite::Result<impl Serialize>) -> Self {
        match r.map(|v| serde_json::to_string(&v)) {
            Ok(Ok(body)) => Self { status: 200, kind: JSON, body },
            Ok(Err(_)) => Self::error(500, "Interner Fehler"),
            Err(e) => Self::db(Err(e)),
        }
    }
    fn db(r: rusqlite::Result<Value>) -> Self {
        r.map_or_else(
            |e| {
                eprintln!("Datenbank: {e}");
                Self::error(500, "Datenbankfehler, siehe Server-Protokoll")
            },
            Self::json,
        )
    }
}

pub struct App {
    db: Mutex<Db>,
    /// Zugangsschlüssel der Geräte
    key: RwLock<String>,
    key_fixed: bool,
    /// Zusätzliche Schlüssel einzelner Geräte, nach Hash. Im Speicher, damit falsche Schlüssel die Datenbank nicht beschäftigen.
    device_keys: RwLock<HashMap<String, DeviceKey>>,
    /// Aus der Umgebung; sonst gilt das erzeugte aus der Datenbank
    password: Option<String>,
    /// Öffentliche Adresse des Sync-Ports oder ":Port"
    sync_url: String,
    /// Adresse der Webseite oder ":Port"
    web_url: String,
    /// Nach `kept_hash`: Ein neues Passwort beendet auch diese Anmeldungen
    sessions: Mutex<HashMap<String, Instant>>,
    tries: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    /// Falsche Schlüssel seit der letzten Meldung und deren Zeit
    wrong_keys: Mutex<(u32, Option<Instant>)>,
}

#[derive(Serialize)]
struct Export {
    app: &'static str,
    format: u8,
    records: Vec<Record>,
}

#[derive(Deserialize)]
pub struct SyncRequest {
    /// Zufällige, gleichbleibende Kennung des Geräts
    pub device: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub app: String,
    /// `seq` der letzten Antwort, 0 = alles
    #[serde(default)]
    pub since: i64,
    #[serde(default)]
    pub changes: Vec<Change>,
}

#[derive(Deserialize)]
pub struct Change {
    pub kind: String,
    pub key: String,
    /// Unix-Zeit der Änderung in Millisekunden
    pub updated: i64,
    /// null = gelöscht. Unzerlegt: ausgepackt kann JSON hundertmal so viel Speicher brauchen
    pub data: Box<RawValue>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Vergleich in gleichbleibender Zeit
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && std::hint::black_box(a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b))) == 0
}

/// Zeilen aus 0 und 1. Den Link baut die Seite, sie kennt die Adresse des Servers.
fn qr(body: &[u8]) -> Reply {
    match std::str::from_utf8(body).ok().and_then(|t| QrCode::encode_text(t, QrCodeEcc::Medium).ok()) {
        Some(q) => Reply::json((0..q.size()).map(|y| (0..q.size()).map(|x| if q.get_module(x, y) { '1' } else { '0' }).collect::<String>()).collect()),
        None => Reply::error(400, "Zu lang für einen QR-Code"),
    }
}

/// Die Schlüssel sind 256 Bit Zufall, ein einfacher Hash reicht also
fn hash(key: &str) -> String {
    format!("{:x}", Sha256::digest(key))
}

/// Ein abgestürzter Aufruf soll nicht alle weiteren mitreißen; SQLite macht Halbfertiges rückgängig
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Head {
    fn value(&self, name: &str) -> Option<&str> {
        self.query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
    }
}

impl App {
    pub fn new(db: Db, key: String, key_fixed: bool, password: Option<String>, sync_url: String, web_url: String) -> Self {
        let keys = db.keys().unwrap_or_else(|e| { eprintln!("Geräteschlüssel nicht lesbar: {e}"); vec![] });
        let device_keys = RwLock::new(keys.into_iter().map(|k| (k.hash.clone(), k)).collect());
        Self { device_keys, db: Mutex::new(db), key: RwLock::new(key), key_fixed, password, sync_url, web_url, sessions: Default::default(), tries: Default::default(), wrong_keys: Default::default() }
    }

    fn key(&self) -> String {
        self.key.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Wer darf abgleichen? `Some(None)` = Hauptschlüssel, `Some(Some(…))` = Schlüssel eines Geräts
    fn access(&self, bearer: &str) -> Option<Option<DeviceKey>> {
        if same(bearer, &self.key()) {
            return Some(None);
        }
        self.device_keys.read().unwrap_or_else(|e| e.into_inner()).get(&hash(bearer)).cloned().map(Some)
    }

    fn reload_keys(&self, db: &Db) -> rusqlite::Result<()> {
        let keys = db.keys()?.into_iter().map(|k| (k.hash.clone(), k)).collect();
        *self.device_keys.write().unwrap_or_else(|e| e.into_inner()) = keys;
        Ok(())
    }

    fn list_keys(db: &Db) -> rusqlite::Result<Value> {
        Ok(db.keys()?.iter().map(|k| json!({ "id": k.id, "name": k.name, "limited": k.limited, "created": k.created / 1000, "seen": k.seen.map(|s| s / 1000) })).collect())
    }

    fn add_key(&self, h: &Head, body: &[u8]) -> Reply {
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        let name: String = v["name"].as_str().unwrap_or_default().trim().chars().take(60).collect();
        if name.is_empty() {
            return Reply::error(400, "Ein Name fehlt");
        }
        let db = lock(&self.db);
        Reply::db((|| {
            if db.keys()?.len() >= MAX_KEYS {
                return Ok(json!({ "error": "Mehr Schlüssel gehen nicht, bitte alte sperren" }));
            }
            let key = db.random()?;
            db.add_key(&name, &hash(&key), v["limited"] == true, now_ms())?;
            self.reload_keys(&db)?;
            println!("Neuer Geräteschlüssel, von {}", h.ip);
            Ok(json!({ "key": key, "url": self.sync_url, "keys": Self::list_keys(&db)? }))
        })())
    }

    fn remove_key(&self, h: &Head) -> Reply {
        let Some(id) = h.query.strip_prefix("id=").and_then(|i| i.parse().ok()) else { return Reply::error(400, "Welcher Schlüssel?") };
        let db = lock(&self.db);
        Reply::db((|| {
            if db.remove_key(id)? {
                println!("Geräteschlüssel gesperrt, von {}", h.ip);
            }
            self.reload_keys(&db)?;
            Self::list_keys(&db)
        })())
    }

    /// So viel Inhalt darf mitkommen; 0 = nicht lesen
    pub fn body_limit(&self, side: Side, h: &Head) -> usize {
        match (side, &h.method, h.path.as_str()) {
            (Side::Sync, &Method::POST, "/api/sync") if self.access(&h.bearer).is_some() => MAX_SYNC,
            (Side::Web, &Method::POST, "/api/keys" | "/api/qr") if self.session(&h.bearer, Instant::now()) => MAX_LOGIN,
            (Side::Web, &Method::POST, "/api/login") if h.json => MAX_LOGIN,
            _ => 0,
        }
    }

    pub fn handle(&self, side: Side, h: &Head, body: &[u8]) -> Reply {
        if h.method == Method::GET && h.path == "/api/ping" {
            return Reply::json(json!({ "app": "hyperbolic-sync", "version": env!("CARGO_PKG_VERSION") }));
        }
        match side {
            Side::Sync => match (&h.method, h.path.as_str()) {
                // Nur eine feste Hilfsseite zum Koppeln, ohne Daten
                (&Method::GET, "/") => Reply::file(HTML, include_str!("pair.html")),
                (&Method::GET, "/pair.js") => Reply::file(SCRIPT, include_str!("pair.js")),
                (&Method::POST, "/api/sync") => match self.access(&h.bearer) {
                    Some(k) => self.sync(k, body),
                    None => {
                        self.report_wrong_key(h.ip, Instant::now());
                        Reply::error(401, "Zugangsschlüssel falsch")
                    }
                },
                _ => Reply::error(404, "Nicht gefunden"),
            },
            Side::Web => match (&h.method, h.path.as_str()) {
                (&Method::GET, "/") => Reply::file(HTML, include_str!("page.html")),
                (&Method::GET, "/page.js") => Reply::file(SCRIPT, include_str!("page.js")),
                // Sonst könnte jede Webseite im Browser falsche Passwörter schicken und die Anmeldung sperren
                (&Method::POST, "/api/login") if !h.json => Reply::error(415, "Nur JSON"),
                (&Method::POST, "/api/login") => self.login(h.ip, body, Instant::now()),
                (_, p) if !p.starts_with("/api/") => Reply::error(404, "Nicht gefunden"),
                _ if !self.session(&h.bearer, Instant::now()) => Reply::error(401, "Nicht angemeldet"),
                (&Method::POST, "/api/logout") => {
                    let all = h.query == "all";
                    let db = lock(&self.db);
                    Reply::db((|| {
                        let own = self.kept_hash(&db, &h.bearer)?;
                        lock(&self.sessions).retain(|t, _| !all && *t != own);
                        db.end_sessions((!all).then_some(own.as_str()))?;
                        Ok(json!({}))
                    })())
                }
                (&Method::GET, "/api/overview") => {
                    let tz = h.value("tz").and_then(|v| v.parse::<i64>().ok()).filter(|t| t.abs() <= 24 * 60).unwrap_or(0);
                    Reply::db(overview::build(&lock(&self.db), tz, h.value("device"), now_ms()))
                }
                (&Method::GET, "/api/export") => {
                    let all = lock(&self.db).since(0, i64::MAX, usize::MAX);
                    Reply::db_text(all.map(|p| Export { app: "hyperbolic-sync", format: 1, records: p.records }))
                },
                (&Method::DELETE, "/api/devices") => match h.value("id") {
                    Some(id) => {
                        println!("Gerät entfernt, von {}", h.ip);
                        Reply::db(lock(&self.db).remove_device(id).map(|known| json!({ "removed": known })))
                    }
                    None => Reply::error(400, "Welches Gerät?"),
                },
                (&Method::GET, "/api/keys") => Reply::db(Self::list_keys(&lock(&self.db))),
                (&Method::POST, "/api/keys") => self.add_key(h, body),
                (&Method::DELETE, "/api/keys") => self.remove_key(h),
                (&Method::POST, "/api/qr") => qr(body),
                (&Method::GET, "/api/key") => self.show_key(),
                (&Method::POST, "/api/key") if self.key_fixed => Reply::error(409, "Der Schlüssel ist über SYNC_KEY vorgegeben"),
                (&Method::POST, "/api/key") => match lock(&self.db).renew("key") {
                    Ok(k) => {
                        *self.key.write().unwrap_or_else(|e| e.into_inner()) = k;
                        println!("Neuer Zugangsschlüssel erzeugt, von {}", h.ip);
                        self.show_key()
                    }
                    Err(e) => Reply::db(Err(e)),
                },
                _ => Reply::error(404, "Nicht gefunden"),
            },
        }
    }

    fn report_wrong_key(&self, ip: IpAddr, now: Instant) {
        let mut w = lock(&self.wrong_keys);
        w.0 = w.0.saturating_add(1);
        if w.1.is_none_or(|last| now.duration_since(last) >= LOG_EVERY) {
            println!("Abgleich mit falschem Schlüssel, zuletzt von {ip} (seit der letzten Meldung: {})", w.0);
            *w = (0, Some(now));
        }
    }

    fn show_key(&self) -> Reply {
        Reply::json(json!({ "key": self.key(), "url": self.sync_url, "fixed": self.key_fixed }))
    }

    fn login(&self, ip: IpAddr, body: &[u8], now: Instant) -> Reply {
        {
            // Erst zählen, dann prüfen: so helfen auch gleichzeitige Versuche nicht
            let mut tries = lock(&self.tries);
            tries.retain(|_, (_, last)| now.duration_since(*last) < PAUSE);
            let t = tries.entry(ip).or_insert((0, now));
            if t.0 >= TRIES {
                return Reply::error(429, "Zu viele Versuche. Bitte in 15 Minuten noch einmal.");
            }
            *t = (t.0 + 1, now);
        }
        let v: Value = serde_json::from_slice(body).unwrap_or_default();
        let given = v["password"].as_str().unwrap_or_default().trim().to_string();
        let db = lock(&self.db);
        let password = match self.password.clone().map_or_else(|| db.own("password"), Ok) {
            Ok(p) => p,
            Err(e) => return Reply::db(Err(e)),
        };
        if !same(&given, &password) {
            println!("Anmeldung mit falschem Passwort von {ip}");
            return Reply::error(401, "Das Passwort stimmt nicht.");
        }
        let token = match db.random() {
            Ok(t) => t,
            Err(e) => return Reply::db(Err(e)),
        };
        lock(&self.tries).remove(&ip);
        let hash = match self.kept_hash(&db, &token) {
            Ok(h) => h,
            Err(e) => return Reply::db(Err(e)),
        };
        if v["remember"] == true {
            return Reply::db(db.keep_session(&hash, now_ms() + REMEMBER, now_ms()).map(|()| json!({ "token": token })));
        }
        let mut sessions = lock(&self.sessions);
        sessions.retain(|_, end| *end > now);
        sessions.insert(hash, now + SESSION);
        Reply::json(json!({ "token": token }))
    }

    /// Gespeichert wird nur der Hash. Das Passwort steckt mit drin: Ein neues beendet alle gemerkten Anmeldungen.
    fn kept_hash(&self, db: &Db, token: &str) -> rusqlite::Result<String> {
        let password = self.password.clone().map_or_else(|| db.own("password"), Ok)?;
        Ok(hash(&format!("{token} {password}")))
    }

    fn session(&self, token: &str, now: Instant) -> bool {
        if token.len() != 64 {
            return false;
        }
        let db = lock(&self.db);
        let Ok(hash) = self.kept_hash(&db, token) else { return false };
        if let Some(end) = lock(&self.sessions).get_mut(&hash).filter(|end| **end > now) {
            *end = now + SESSION;
            return true;
        }
        db.kept_session(&hash, now_ms()).unwrap_or(false)
    }

    /// Eingeschränkte Schlüssel: nur ein Gerät, nur bestimmte Arten, fremde Statistik bleibt unberührt
    /// Statistik, die inzwischen einem anderen Gerät gehört, zum Beispiel weil sie dort zurückgesetzt wurde: Nur diese
    /// Einträge fallen weg, der Rest der Anfrage gilt. In der Antwort stehen sie als gelöscht, damit das Gerät sie vergisst.
    fn take_foreign(db: &Db, r: &mut SyncRequest) -> rusqlite::Result<Vec<Record>> {
        let (mut own, mut foreign) = (vec![], vec![]);
        for c in std::mem::take(&mut r.changes) {
            if c.kind == "stream" && db.owner(&c.kind, &c.key)?.is_some_and(|d| d != r.device) {
                foreign.push(Record { kind: c.kind, key: c.key, updated: c.updated, device: String::new(), data: RawValue::NULL.to_owned() });
            } else {
                own.push(c);
            }
        }
        r.changes = own;
        Ok(foreign)
    }

    fn refuse(db: &Db, k: &DeviceKey, r: &SyncRequest) -> rusqlite::Result<Option<&'static str>> {
        if k.device.as_ref().is_some_and(|d| *d != r.device) {
            return Ok(Some("Dieser Schlüssel gehört zu einem anderen Gerät"));
        }
        // Sonst könnte er sich beim ersten Mal als eines der anderen Geräte ausgeben
        if k.device.is_none() && db.known_device(&r.device)? && !db.was_limited(&r.device)? {
            return Ok(Some("Dieses Gerät gab es schon mit vollem Zugriff. Bitte erst auf der Webseite unter „Geräte“ entfernen, dann neu verbinden."));
        }
        for c in &r.changes {
            if !LIMITED.contains(&c.kind.as_str()) {
                return Ok(Some("Das darf dieser Schlüssel nicht ändern"));
            }
            if c.kind == "stream" && c.data.get() == "null" {
                return Ok(Some("Statistik darf dieser Schlüssel nicht löschen"));
            }
        }
        Ok(None)
    }

    fn sync(&self, key: Option<DeviceKey>, body: &[u8]) -> Reply {
        // Schon das Zerlegen einzeln: ausgepackt braucht JSON ein Vielfaches an Speicher
        let mut db = lock(&self.db);
        let mut r: SyncRequest = match serde_json::from_slice(body) {
            Ok(r) => r,
            Err(e) => return Reply::error(400, &format!("Anfrage nicht verstanden: {e}")),
        };
        if r.device.is_empty() || r.device.len() > 64 || r.name.len() > 256 || r.app.len() > 256 || r.changes.iter().any(|c| c.key.is_empty() || c.key.len() > 2048 || c.kind.len() > 32) {
            return Reply::error(400, "Gerät oder Schlüssel ungültig");
        }
        if r.changes.iter().any(|c| c.data.get().len() > MAX_DATA) {
            return Reply::error(413, "Ein Eintrag ist größer als 64 KB");
        }
        let limited = key.as_ref().is_some_and(|k| k.limited);
        let mut foreign = vec![];
        if let Some(k) = &key {
            // Frisch aus der Datenbank: Er kann gerade gesperrt oder an ein Gerät gebunden worden sein
            let k = match db.keys() {
                Ok(all) => all.into_iter().find(|n| n.id == k.id),
                Err(e) => return Reply::db(Err(e)),
            };
            let Some(k) = k else { return Reply::error(401, "Zugangsschlüssel falsch") };
            if k.limited {
                foreign = match Self::take_foreign(&db, &mut r) {
                    Ok(f) => f,
                    Err(e) => return Reply::db(Err(e)),
                };
                // Andere Kennungen gehören anderen Geräten
                match Self::refuse(&db, &k, &r) {
                    Ok(None) => {}
                    Ok(Some(why)) => return Reply::error(403, why),
                    Err(e) => return Reply::db(Err(e)),
                }
            }
            if let Err(e) = db.use_key(&k, &r.device, now_ms()) {
                return Reply::db(Err(e));
            }
        }
        let mut answer = match db.exchange(&r, now_ms()) {
            Ok(Some(a)) => a,
            Ok(None) => return Reply::error(413, "Zu viele überholte Änderungen auf einmal"),
            Err(e) => return Reply::db(Err(e)),
        };
        answer.web = self.web_url.clone();
        if limited {
            answer.changes.retain(|c| LIMITED.contains(&c.kind.as_str()) && (c.kind != "stream" || c.device == r.device));
            answer.changes.append(&mut foreign);
        }
        Reply::db_text(Ok(answer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::db;

    const KEY: &str = "geraete-schluessel";
    const PASSWORD: &str = "web-passwort";

    fn app() -> App {
        App::new(db(), KEY.into(), false, Some(PASSWORD.into()), ":8080".into(), ":8081".into())
    }

    fn call(a: &App, side: Side, method: Method, path: &str, bearer: &str, body: Value) -> (u16, Value) {
        let h = Head { method, path: path.into(), query: String::new(), bearer: bearer.into(), ip: [10, 0, 0, 1].into(), json: true };
        let r = a.handle(side, &h, body.to_string().as_bytes());
        (r.status, serde_json::from_str(&r.body).unwrap_or_default())
    }

    fn login(a: &App) -> String {
        call(a, Side::Web, Method::POST, "/api/login", "", json!({ "password": PASSWORD })).1["token"].as_str().unwrap().to_string()
    }

    #[test]
    fn reset_statistics_do_not_block_a_limited_key() {
        let a = app();
        let token = login(&a);
        let key = call(&a, Side::Web, Method::POST, "/api/keys", &token, json!({ "name": "Player", "limited": true })).1["key"].as_str().unwrap().to_string();
        let sync = |key: &str, device: &str, changes: Value| call(&a, Side::Sync, Method::POST, "/api/sync", key, json!({ "device": device, "since": 0, "changes": changes }));
        let stream = |updated: i64, data: Value| json!({ "kind": "stream", "key": "1/v", "updated": updated, "data": data });
        assert_eq!(sync(&key, "player", json!([stream(1000, json!({ "watched": 1 }))])).0, 200);
        assert_eq!(sync(KEY, "pc", json!([stream(2000, Value::Null)])).0, 200);
        // Der Rest kommt an, und der Player erfährt, dass es den Eintrag nicht mehr gibt
        let (status, reply) = sync(&key, "player", json!([stream(3000, json!({ "watched": 2 })), { "kind": "video", "key": "v", "updated": 3000, "data": { "pos": 5 } }]));
        assert_eq!(status, 200);
        let changes = reply["changes"].as_array().unwrap();
        assert!(changes.iter().any(|c| c["kind"] == "stream" && c["key"] == "1/v" && c["data"].is_null() && c["device"] != "player"), "{reply}");
        let all = sync(KEY, "pc", json!([])).1;
        let has = |kind: &str| all["changes"].as_array().unwrap().iter().any(|c| c["kind"] == kind && !c["data"].is_null());
        assert!(has("video") && !has("stream"), "{all}");
        // Auch eine fremde, noch vorhandene Statistik bleibt unberührt und unsichtbar
        assert_eq!(sync(KEY, "pc", json!([{ "kind": "stream", "key": "2/v", "updated": 1000, "data": { "title": "geheim" } }])).0, 200);
        let (status, reply) = sync(&key, "player", json!([{ "kind": "stream", "key": "2/v", "updated": 3000, "data": { "title": "x" } }]));
        assert!(status == 200 && !reply.to_string().contains("geheim"), "{reply}");
        assert!(sync(KEY, "pc", json!([])).1.to_string().contains("geheim"));
    }

    #[test]
    fn sides_are_separate() {
        let a = app();
        let token = login(&a);
        let sync = json!({ "device": "a" });
        // Der Sync-Port kennt keine Verwaltung, egal womit
        for path in ["/api/overview", "/api/export", "/api/key", "/api/qr", "/api/login", "/api/logout"] {
            for m in [Method::GET, Method::POST] {
                for b in [KEY, PASSWORD, &token] {
                    assert_eq!(call(&a, Side::Sync, m.clone(), path, b, json!({ "password": PASSWORD })).0, 404, "{path}");
                }
            }
        }
        // Der Web-Port nimmt den Geräteschlüssel nicht und gleicht nicht ab
        for path in ["/api/overview", "/api/export", "/api/key"] {
            for b in ["", KEY, PASSWORD] {
                assert_eq!(call(&a, Side::Web, Method::GET, path, b, json!(null)).0, 401, "{path}");
            }
            assert_eq!(call(&a, Side::Web, Method::GET, path, &token, json!(null)).0, 200, "{path}");
        }
        assert_eq!(call(&a, Side::Web, Method::POST, "/api/sync", KEY, sync.clone()).0, 401);
        assert_eq!(call(&a, Side::Web, Method::POST, "/api/sync", &token, sync.clone()).0, 404);
        // Abgleich nur mit dem Geräteschlüssel
        assert_eq!(call(&a, Side::Sync, Method::POST, "/api/sync", KEY, sync.clone()).1["web"], ":8081");
        for b in ["", PASSWORD, &token] {
            assert_eq!(call(&a, Side::Sync, Method::POST, "/api/sync", b, sync.clone()).0, 401);
        }
    }

    #[test]
    fn body_is_only_read_when_allowed() {
        let a = app();
        let limit = |side, bearer: &str, path: &str| a.body_limit(side, &Head { method: Method::POST, path: path.into(), query: String::new(), bearer: bearer.into(), ip: [10, 0, 0, 1].into(), json: true });
        assert_eq!((limit(Side::Sync, KEY, "/api/sync"), limit(Side::Sync, "x", "/api/sync"), limit(Side::Web, KEY, "/api/sync")), (MAX_SYNC, 0, 0));
        assert_eq!((limit(Side::Web, "", "/api/login"), limit(Side::Sync, "", "/api/login")), (MAX_LOGIN, 0));
    }

    #[test]
    fn guessing_passwords_is_stopped() {
        let a = app();
        let (now, ip) = (Instant::now(), IpAddr::from([10, 0, 0, 2]));
        let (wrong, right) = (br#"{"password":"falsch"}"#, format!(r#"{{"password":"{PASSWORD}"}}"#));
        for _ in 0..TRIES {
            assert_eq!(a.login(ip, wrong, now).status, 401);
        }
        assert_eq!(a.login(ip, right.as_bytes(), now).status, 429);
        assert_eq!(a.login([10, 0, 0, 3].into(), right.as_bytes(), now).status, 200, "andere Adressen sind nicht betroffen");
        assert_eq!(a.login(ip, right.as_bytes(), now + PAUSE).status, 200);
    }

    #[test]
    fn sessions_end() {
        let a = app();
        let (t, now) = (login(&a), Instant::now());
        assert!(a.session(&t, now) && !a.session("", now) && !a.session(&t, now + SESSION * 2));
        assert_eq!(call(&a, Side::Web, Method::POST, "/api/logout", &t, json!(null)).0, 200);
        assert_eq!(call(&a, Side::Web, Method::GET, "/api/overview", &t, json!(null)).0, 401);
    }

    #[test]
    fn remembered_sessions_survive_restarts() {
        let a = app();
        let keep = |a: &App| call(a, Side::Web, Method::POST, "/api/login", "", json!({ "password": PASSWORD, "remember": true })).1["token"].as_str().unwrap().to_string();
        let (t, other, short) = (keep(&a), keep(&a), login(&a));
        // Neustart: Nur die Datenbank bleibt
        lock(&a.sessions).clear();
        let mut a = a;
        let now = Instant::now();
        assert!(a.session(&t, now) && a.session(&other, now) && !a.session(&short, now) && !a.session(&"0".repeat(64), now));
        assert!(!lock(&a.db).kept_session(&t, 0).unwrap(), "nur als Hash gespeichert");
        assert_eq!(call(&a, Side::Web, Method::POST, "/api/logout", &t, json!(null)).0, 200);
        assert!(!a.session(&t, now) && a.session(&other, now));
        a.password = Some("ein-neues-passwort".into());
        assert!(!a.session(&other, now), "neues Passwort beendet alle");
        a.password = Some(PASSWORD.into());
        let (t, short) = (keep(&a), login(&a));
        let h = Head { method: Method::POST, path: "/api/logout".into(), query: "all".into(), bearer: t.clone(), ip: [10, 0, 0, 1].into(), json: true };
        assert_eq!(a.handle(Side::Web, &h, b"").status, 200);
        assert!(![t, other, short].iter().any(|t| a.session(t, now)));
    }

    #[test]
    fn key_can_be_renewed() {
        let mut a = app();
        let t = login(&a);
        let new = call(&a, Side::Web, Method::POST, "/api/key", &t, json!(null)).1["key"].as_str().unwrap().to_string();
        assert!(new.len() == 64 && new != KEY);
        let sync = |a: &App, k: &str| call(a, Side::Sync, Method::POST, "/api/sync", k, json!({ "device": "a" })).0;
        assert_eq!((sync(&a, KEY), sync(&a, &new)), (401, 200));
        assert_eq!(lock(&a.db).own("key").unwrap(), new, "gilt auch nach einem Neustart");
        a.key_fixed = true;
        assert_eq!(call(&a, Side::Web, Method::POST, "/api/key", &t, json!(null)).0, 409);
    }

    #[test]
    fn device_keys_share_data_and_can_be_revoked() {
        let a = app();
        let t = login(&a);
        for (m, b) in [(Method::GET, KEY), (Method::POST, ""), (Method::DELETE, KEY)] {
            assert_eq!(call(&a, Side::Web, m.clone(), "/api/keys", b, json!({ "name": "x" })).0, 401);
            assert_eq!(call(&a, Side::Sync, m, "/api/keys", KEY, json!({ "name": "x" })).0, 404);
        }
        assert_eq!(call(&a, Side::Web, Method::POST, "/api/keys", &t, json!({ "name": " " })).0, 400);
        let new = |name: &str, limited: bool| call(&a, Side::Web, Method::POST, "/api/keys", &t, json!({ "name": name, "limited": limited })).1["key"].as_str().unwrap().to_string();
        let (phone, player) = (new("Handy", false), new("Player", true));
        assert!(!a.db.lock().unwrap().keys().unwrap().iter().any(|k| k.hash == phone), "nur als Hash gespeichert");
        let sync = |k: &str, device: &str, changes: Value| call(&a, Side::Sync, Method::POST, "/api/sync", k, json!({ "device": device, "changes": changes }));
        let one = |kind: &str, key: &str, data: Value| json!([{ "kind": kind, "key": key, "updated": 5, "data": data }]);
        assert_eq!(sync(&phone, "handy", one("download", "d", json!({}))).0, 200);
        assert_eq!(sync(KEY, "pc", one("stream", "s1", json!({ "w": 1 }))).1["changes"].as_array().unwrap().len(), 2);
        // Der Player sieht weder Downloads noch fremde Streams und ändert sie nicht
        assert_eq!(sync(&player, "player", one("video", "v", json!({}))).1["changes"].as_array().unwrap().len(), 1);
        for c in [one("download", "d", Value::Null), one("totals", "x", json!({}))] {
            assert_eq!(sync(&player, "player", c).0, 403);
        }
        for data in [json!({ "w": 9 }), Value::Null] {
            assert_eq!(sync(&player, "player", one("stream", "s1", data)).0, 200);
        }
        assert!(sync(KEY, "neu", json!([])).1["changes"].as_array().unwrap().iter().any(|c| c["key"] == "s1" && c["data"] == json!({ "w": 1 })), "fremdes bleibt unverändert");
        assert_eq!(sync(&player, "player", one("stream", "s2", json!({ "w": 2 }))).0, 200);
        assert_eq!(sync(&player, "player", one("stream", "s2", Value::Null)).0, 403);
        assert_eq!(sync(&player, "pc", json!([])).0, 403, "an sein Gerät gebunden");
        // Sperren gilt sofort und nur für diesen
        let id = a.db.lock().unwrap().keys().unwrap()[0].id;
        let h = Head { method: Method::DELETE, path: "/api/keys".into(), query: format!("id={id}"), bearer: t.clone(), ip: [10, 0, 0, 1].into(), json: true };
        assert_eq!(a.handle(Side::Web, &h, b"").status, 200);
        assert_eq!((sync(&phone, "handy", json!([])).0, sync(&player, "player", json!([])).0, sync(KEY, "pc", json!([])).0), (401, 200, 200));
    }

    #[test]
    fn removed_devices_keep_their_statistics() {
        let a = app();
        let t = login(&a);
        for (device, key) in [("alt", "1"), ("neu", "2")] {
            let c = json!([{ "kind": "download", "key": key, "updated": 5, "data": { "timestamp": 1, "bytes": 10 } }]);
            call(&a, Side::Sync, Method::POST, "/api/sync", KEY, json!({ "device": device, "name": device, "changes": c }));
        }
        let web = |method: Method, path: &str, query: &str, bearer: &str| {
            let h = Head { method, path: path.into(), query: query.into(), bearer: bearer.into(), ip: [10, 0, 0, 1].into(), json: true };
            let r = a.handle(Side::Web, &h, b"");
            (r.status, serde_json::from_str::<Value>(&r.body).unwrap_or_default())
        };
        assert_eq!((web(Method::DELETE, "/api/devices", "id=alt", KEY).0, web(Method::DELETE, "/api/devices", "", &t).0), (401, 400));
        assert_eq!(web(Method::GET, "/api/overview", "", &t).1["devices"].as_array().unwrap().len(), 2, "ohne gelöschte kein Sammeleintrag");
        assert_eq!(web(Method::DELETE, "/api/devices", "id=alt", &t).0, 200);
        let o = web(Method::GET, "/api/overview", "", &t).1;
        let d = o["devices"].as_array().unwrap();
        assert_eq!((o["downloads"].as_u64(), d.len(), d[1]["gone"].as_bool(), d[1]["downloads"].as_u64()), (Some(2), 2, Some(true), Some(1)));
        let o = web(Method::GET, "/api/overview", "tz=0&device=removed", &t).1;
        assert_eq!((o["downloads"].as_u64(), o["recent"].as_array().unwrap().len(), o["recent"][0]["device"].as_str()), (Some(1), 1, Some("Gelöschtes Gerät")));
        // Meldet es sich wieder, gehören ihm die Zahlen wieder
        call(&a, Side::Sync, Method::POST, "/api/sync", KEY, json!({ "device": "alt", "name": "alt" }));
        assert!(!web(Method::GET, "/api/overview", "", &t).1["devices"].as_array().unwrap().iter().any(|d| d["gone"] == true));
    }

    #[test]
    fn new_password_ends_every_session() {
        let mut a = app();
        a.password = None;
        let old = lock(&a.db).renew("password").unwrap();
        let t = call(&a, Side::Web, Method::POST, "/api/login", "", json!({ "password": old })).1["token"].as_str().unwrap().to_string();
        assert!(a.session(&t, Instant::now()));
        // Wie `--new-password` neben dem laufenden Server
        lock(&a.db).renew("password").unwrap();
        assert!(!a.session(&t, Instant::now()));
    }

    #[test]
    fn foreign_pages_cannot_lock_the_login() {
        let a = app();
        let mut h = Head { method: Method::POST, path: "/api/login".into(), query: String::new(), bearer: String::new(), ip: [10, 0, 0, 1].into(), json: false };
        for _ in 0..TRIES * 2 {
            assert_eq!((a.handle(Side::Web, &h, br#"{"password":"x"}"#).status, a.body_limit(Side::Web, &h)), (415, 0));
        }
        h.json = true;
        assert_eq!(a.handle(Side::Web, &h, format!(r#"{{"password":"{PASSWORD}"}}"#).as_bytes()).status, 200);
    }

    #[test]
    fn limited_keys_cannot_pose_as_other_devices() {
        let a = app();
        let t = login(&a);
        let new = || call(&a, Side::Web, Method::POST, "/api/keys", &t, json!({ "name": "Player", "limited": true })).1["key"].as_str().unwrap().to_string();
        let sync = |k: &str, device: &str| call(&a, Side::Sync, Method::POST, "/api/sync", k, json!({ "device": device })).0;
        assert_eq!(sync(KEY, "pc"), 200);
        let first = new();
        assert_eq!((sync(&first, "pc"), sync(&first, "player")), (403, 200));
        // Neuer Schlüssel für denselben Player, auch nach dem Sperren des alten
        lock(&a.db).0.execute("DELETE FROM keys", []).unwrap();
        let second = new();
        assert_eq!((sync(&second, "pc"), sync(&second, "player")), (403, 200));
        // Umstieg von vollem auf eingeschränkten Zugriff: erst auf der Webseite entfernen
        lock(&a.db).remove_device("pc").unwrap();
        assert_eq!(sync(&new(), "pc"), 200);
    }

    #[test]
    fn oversized_records_are_refused() {
        let a = app();
        let sync = |n: usize| call(&a, Side::Sync, Method::POST, "/api/sync", KEY, json!({ "device": "a", "changes": [{ "kind": "later", "key": "k", "updated": 1, "data": "x".repeat(n) }] })).0;
        assert_eq!((sync(1000), sync(MAX_DATA)), (200, 413));
    }
}
