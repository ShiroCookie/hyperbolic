//! Webseite, Anmeldung und Weiterreichen der Streams. Ohne Anmeldung gibt es nur die Seite selbst.

use crate::feeds::Feeds;
use crate::sync::{Played, Sync};
use crate::video::{Videos, youtube_id};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, header, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use reqwest::{Body, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::convert::Infallible;
use std::io::Read;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tokio::net::TcpListener;

const CONNECTIONS: usize = 128;
/// So lange darf eine Verbindung ohne Anmeldung offen bleiben. Sonst könnten 128 davon, die nichts abholen, alles blockieren.
const STRANGER_TIME: Duration = Duration::from_secs(60);
/// Auch so lange darf eine offene Verbindung auf die nächste Anfrage warten
const HEADER_TIME: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 4096;
const SESSION: Duration = Duration::from_secs(7 * 24 * 3600);
/// Ohne Bedienung endet die Anmeldung früher
const IDLE: Duration = Duration::from_secs(12 * 3600);
/// „Angemeldet bleiben“, 90 Tage
const REMEMBER: u64 = 90 * 24 * 3600;
const COOKIE: &str = "hyperbolic_player";
/// Nach so vielen falschen Passwörtern ist die Adresse eine Weile gesperrt
const TRIES: u32 = 10;
const LOCKED: Duration = Duration::from_secs(15 * 60);

pub struct App {
    password: [u8; 32],
    videos: Arc<Videos>,
    /// Nur diesen glaubt der Player, von wem eine Anfrage wirklich kommt
    proxies: Vec<IpAddr>,
    sync: Arc<Sync>,
    feeds: Arc<Feeds>,
    /// Anmeldung und letzte Benutzung
    sessions: Mutex<HashMap<String, (Instant, Instant)>>,
    /// Gemerkte Anmeldungen: Hash und Ablauf (Unixzeit). Als einzige auch auf der Platte.
    kept: Mutex<HashMap<String, u64>>,
    kept_file: PathBuf,
    tries: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn random() -> std::io::Result<String> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

fn unix() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn token(cookies: &str) -> Option<&str> {
    cookies.split(';').find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

fn hash(s: &str) -> [u8; 32] {
    Sha256::digest(s).into()
}

impl App {
    pub fn new(password: String, data: PathBuf, proxies: Vec<IpAddr>, videos: Arc<Videos>, sync: Arc<Sync>) -> Self {
        let kept_file = data.join("sessions.json");
        let kept = std::fs::read(&kept_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { kept: Mutex::new(kept), kept_file, password: hash(&password), proxies, videos, sync, feeds: Arc::new(Feeds::new()), sessions: Default::default(), tries: Default::default() }
    }

    /// `used`: zählt als Bedienung, anders als das regelmäßige Nachladen der Listen
    fn signed_in(&self, cookies: &str, used: bool, now: Instant) -> bool {
        let Some(token) = token(cookies) else { return false };
        if lock(&self.kept).get(&self.kept_hash(token)).is_some_and(|until| *until > unix()) {
            return true;
        }
        match lock(&self.sessions).get_mut(token) {
            Some((start, last)) if now.duration_since(*start) < SESSION && now.duration_since(*last) < IDLE => {
                if used {
                    *last = now;
                }
                true
            }
            _ => false,
        }
    }

    /// Das Passwort steckt mit drin: Ein neues beendet alle gemerkten Anmeldungen, und mit der Datei allein kommt niemand hinein
    fn kept_hash(&self, token: &str) -> String {
        format!("{:x}", Sha256::new().chain_update(token).chain_update(self.password).finalize())
    }

    fn change_kept(&self, change: impl FnOnce(&mut HashMap<String, u64>)) {
        let mut kept = lock(&self.kept);
        let before = kept.clone();
        kept.retain(|_, until| *until > unix());
        change(&mut kept);
        if *kept == before {
            return;
        }
        let new = self.kept_file.with_extension("new");
        if let Err(e) = std::fs::write(&new, json!(*kept).to_string()).and_then(|()| std::fs::rename(&new, &self.kept_file)) {
            println!("Gemerkte Anmeldungen gelten nur bis zum Neustart, {} ist nicht beschreibbar: {e}", self.kept_file.display());
        }
    }

    fn logout(&self, cookies: &str, all: bool) {
        let own = token(cookies).unwrap_or_default();
        lock(&self.sessions).retain(|t, _| !all && t != own);
        let own = self.kept_hash(own);
        self.change_kept(|k| k.retain(|h, _| !all && *h != own));
    }

    /// Adresse des Besuchers. Den letzten Eintrag hat der Proxy selbst angehängt, alles davor kann erfunden sein.
    fn visitor(&self, peer: IpAddr, headers: &header::HeaderMap) -> IpAddr {
        if !self.proxies.contains(&peer) {
            return peer;
        }
        headers.get_all("x-forwarded-for").iter().next_back().and_then(|v| v.to_str().ok()?.rsplit(',').next()?.trim().parse().ok()).unwrap_or(peer)
    }

    /// Liefert die neue Sitzung oder den Fehler
    fn login(&self, password: &str, remember: bool, ip: IpAddr) -> Result<String, (u16, &'static str)> {
        let mut tries = lock(&self.tries);
        tries.retain(|_, (_, t)| t.elapsed() < LOCKED);
        if tries.get(&ip).is_some_and(|(n, _)| *n >= TRIES) {
            return Err((429, "Zu viele Versuche. In 15 Minuten geht es wieder."));
        }
        // Verglichen werden Hashes, die Dauer verrät also nichts über das Passwort
        if hash(password) != self.password {
            let t = tries.entry(ip).or_insert((0, Instant::now()));
            *t = (t.0 + 1, Instant::now());
            println!("Falsches Passwort von {ip} ({}. Versuch)", t.0);
            return Err((401, "Das Passwort stimmt nicht"));
        }
        tries.remove(&ip);
        let token = random().map_err(|_| (500, "Keine Zufallszahlen"))?;
        if remember {
            self.change_kept(|k| {
                k.insert(self.kept_hash(&token), unix() + REMEMBER);
            });
            return Ok(token);
        }
        let mut sessions = lock(&self.sessions);
        sessions.retain(|_, (start, last)| start.elapsed() < SESSION && last.elapsed() < IDLE);
        sessions.insert(token.clone(), (Instant::now(), Instant::now()));
        Ok(token)
    }
}

fn reply(status: u16, kind: &str, body: impl Into<Body>) -> Response<Body> {
    Response::builder().status(status).header(header::CONTENT_TYPE, kind).header(header::CACHE_CONTROL, "no-store").body(body.into()).expect("feste Kopfzeilen")
}

fn ok(v: Value) -> Response<Body> {
    reply(200, "application/json", v.to_string())
}

fn error(status: u16, text: &str) -> Response<Body> {
    reply(status, "application/json", json!({ "error": text }).to_string())
}

/// YouTubes Livestreams kommen als `…/file/seg.ts`
fn segment_type(url: &str) -> &'static str {
    if url.contains(".m4s") || url.contains(".mp4") { "video/mp4" } else { "video/mp2t" }
}

fn cookie(token: &str, age: u64, https: bool) -> String {
    format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{}", if https { "; Secure" } else { "" })
}

pub async fn serve(listener: TcpListener, app: Arc<App>) {
    let slots = Arc::new(tokio::sync::Semaphore::new(CONNECTIONS));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else { return };
        let Ok((stream, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let app = app.clone();
        tokio::spawn(async move {
            let known = Arc::new(AtomicBool::new(false));
            let seen = known.clone();
            let service = service_fn(move |req: Request<Incoming>| {
                let (app, known) = (app.clone(), known.clone());
                async move {
                    let ip = app.visitor(peer.ip(), req.headers());
                    let mut r = answer(&app, ip, &known, req).await;
                    let h = r.headers_mut();
                    for (k, v) in [
                        ("content-security-policy", "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; media-src 'self' blob:; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
                        ("x-content-type-options", "nosniff"),
                        ("referrer-policy", "no-referrer"),
                        ("cross-origin-resource-policy", "same-origin"),
                        ("cross-origin-opener-policy", "same-origin"),
                        ("x-robots-tag", "noindex"),
                    ] {
                        h.insert(k, header::HeaderValue::from_static(v));
                    }
                    Ok::<_, Infallible>(r)
                }
            });
            let conn = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(HEADER_TIME).max_buf_size(32 << 10).serve_connection(TokioIo::new(stream), service);
            tokio::pin!(conn);
            // Angemeldete bleiben: Ein pausiertes Video holt lange nichts ab
            if tokio::time::timeout(STRANGER_TIME, &mut conn).await.is_err() && seen.load(Ordering::Relaxed) {
                let _ = conn.await;
            }
            drop(slot);
        });
    }
}

async fn answer(app: &Arc<App>, ip: IpAddr, known: &AtomicBool, req: Request<Incoming>) -> Response<Body> {
    let (head, body) = req.into_parts();
    let text = |name: header::HeaderName| head.headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let https = head.headers.get("x-forwarded-proto").is_some_and(|v| v == "https");
    let path = head.uri.path();
    if head.method == Method::GET {
        let file = match path {
            "/" => Some(("text/html; charset=utf-8", include_str!("page.html"))),
            "/page.js" => Some(("text/javascript; charset=utf-8", include_str!("page.js"))),
            "/shaka-player.js" => Some(("text/javascript; charset=utf-8", include_str!("../vendor/shaka-player.js"))),
            _ => None,
        };
        if let Some((kind, content)) = file {
            return reply(200, kind, content);
        }
        if path == "/api/ping" {
            return ok(json!({ "app": "hyperbolic-player", "version": env!("CARGO_PKG_VERSION") }));
        }
    }
    let signed_in = app.signed_in(text(header::COOKIE), path != "/api/lists" && !path.starts_with("/t/"), Instant::now());
    if !signed_in && path != "/api/login" {
        return error(401, "Bitte anmelden");
    }
    if signed_in {
        known.store(true, Ordering::Relaxed);
    }
    if head.method == Method::HEAD && path.starts_with("/v/") && path.ends_with("/segment") {
        // Shaka fragt vor dem ersten Abschnitt nach dem Dateityp
        return reply(200, segment_type(head.uri.query().unwrap_or_default()), "");
    }
    if head.method == Method::GET {
        if path == "/api/lists" {
            let (subs, unknown) = app.sync.subs();
            let work = tokio::spawn(app.feeds.clone().refresh(app.videos.clone(), subs.iter().map(|s| s.channel.clone()).collect()));
            // Der erste Abruf vieler Kanäle dauert; dann erst einmal zeigen, was da ist
            let _ = tokio::time::timeout(Duration::from_secs(3), work).await;
            let (new, loading, unreachable) = app.feeds.list(&subs, &app.sync.watched());
            let mut l = app.sync.lists();
            l["new"] = new.into();
            l["loading"] = loading.into();
            l["unreachable"] = unreachable.into();
            l["version"] = crate::version().into();
            l["skip"] = json!(app.videos.categories);
            l["unknown"] = unknown.into();
            l["subs"] = subs.iter().map(|s| json!({ "id": s.channel, "name": s.name })).collect();
            return ok(l);
        }
        if let Some(id) = path.strip_prefix("/t/").and_then(youtube_id) {
            return match app.videos.thumbnail(&id).await {
                Some(r) => {
                    let mut out = reply(200, "image/jpeg", r);
                    out.headers_mut().insert(header::CACHE_CONTROL, header::HeaderValue::from_static("private, max-age=86400"));
                    out
                }
                None => error(404, "Kein Bild"),
            };
        }
        let Some((id, file)) = path.strip_prefix("/v/").and_then(|p| p.split_once('/')) else { return error(404, "Gibt es nicht") };
        let Some(id) = youtube_id(id) else { return error(404, "Gibt es nicht") };
        let text_reply = |kind: &str, r: Result<String, String>| match r {
            Ok(t) => reply(200, kind, t),
            Err(e) => error(502, &e),
        };
        let stream_reply = |kind: &str, r: Result<reqwest::Response, String>| match r {
            Ok(r) => reply(200, kind, r),
            Err(e) => error(502, &e),
        };
        const HLS: &str = "application/vnd.apple.mpegurl";
        if file == "live.m3u8" {
            return text_reply(HLS, app.videos.get(&id).await.map(|v| v.live_manifest()));
        }
        if let Some(itag) = file.strip_prefix("live/").and_then(|f| f.strip_suffix(".m3u8")) {
            return text_reply(HLS, app.videos.live_playlist(&id, itag).await);
        }
        if file == "segment" {
            let query = Url::parse(&format!("http://x/?{}", head.uri.query().unwrap_or_default())).ok();
            let Some(u) = query.and_then(|q| q.query_pairs().find(|(k, _)| k == "u").map(|(_, v)| v.into_owned())) else { return error(400, "Adresse fehlt") };
            return stream_reply(segment_type(&u), app.videos.live_segment(&id, &u).await);
        }
        if let Some(lang) = file.strip_prefix("sub/") {
            return stream_reply("text/vtt; charset=utf-8", app.videos.subtitle(&id, lang).await);
        }
        if file == "manifest.mpd" {
            return match app.videos.get(&id).await {
                Ok(v) => reply(200, "application/dash+xml", v.manifest()),
                Err(e) => error(502, &e),
            };
        }
        let range = text(header::RANGE);
        if !range.strip_prefix("bytes=").and_then(|r| r.split_once('-')).is_some_and(|(a, b)| a.parse::<u64>().is_ok() && b.parse::<u64>().is_ok()) {
            return error(416, "Nur einzelne Bereiche");
        }
        return match app.videos.stream(&id, file, range).await {
            Ok(r) => {
                let mut b = Response::builder().status(206).header(header::CACHE_CONTROL, "no-store").header(header::CONTENT_TYPE, "application/octet-stream");
                for h in [header::CONTENT_LENGTH, header::CONTENT_RANGE] {
                    if let Some(v) = r.headers().get(&h) {
                        b = b.header(h, v);
                    }
                }
                b.body(r.into()).unwrap_or_else(|_| error(502, "Unlesbare Antwort"))
            }
            Err(e) => error(502, &e),
        };
    }
    if head.method != Method::POST {
        return error(405, "Geht nicht");
    }
    // Fremde Webseiten können JSON nicht ohne Rückfrage des Browsers schicken
    if text(header::CONTENT_TYPE) != "application/json" {
        return error(415, "Nur JSON");
    }
    let read = tokio::time::timeout(Duration::from_secs(10), Limited::new(body, MAX_BODY).collect()).await;
    let Ok(Ok(body)) = read else { return error(400, "Anfrage unvollständig oder zu groß") };
    let Ok(v) = serde_json::from_slice::<Value>(&body.to_bytes()) else { return error(400, "Kein JSON") };
    let with_cookie = |c: String| {
        let mut r = ok(json!({}));
        r.headers_mut().insert(header::SET_COOKIE, c.parse().expect("nur ASCII"));
        r
    };
    match path {
        "/api/login" => match app.login(v["password"].as_str().unwrap_or_default(), v["remember"] == true, ip) {
            Ok(token) => with_cookie(cookie(&token, if v["remember"] == true { REMEMBER } else { SESSION.as_secs() }, https)),
            Err((status, e)) => error(status, e),
        },
        "/api/logout" => {
            app.logout(text(header::COOKIE), v["all"] == true);
            with_cookie(cookie("", 0, https))
        }
        "/api/prepare" => {
            if let Some(id) = youtube_id(v["url"].as_str().unwrap_or_default()) {
                let app = app.clone();
                tokio::spawn(async move { app.videos.prepare(&id).await });
            }
            ok(json!({}))
        }
        "/api/search" => match v["q"].as_str().unwrap_or_default().trim() {
            "" => error(400, "Wonach?"),
            q => match app.videos.search(q).await {
                Ok(found) => ok(json!({ "found": found })),
                Err(e) => error(502, &e),
            },
        },
        "/api/channels" => match v["q"].as_str().unwrap_or_default().trim() {
            "" => error(400, "Wonach?"),
            q => match app.videos.channels(q).await {
                Ok(found) => ok(json!({ "found": found })),
                Err(e) => error(502, &e),
            },
        },
        "/api/open" => {
            let Some(id) = youtube_id(v["url"].as_str().unwrap_or_default()) else { return error(400, "Das ist kein Link zu einem YouTube-Video") };
            // Gleichzeitig die neueste Stelle holen; ein lahmer Sync-Server hält das Video nicht auf
            let (video, _) = tokio::join!(app.videos.get(&id), tokio::time::timeout(Duration::from_secs(5), app.sync.sync()));
            match video {
                Ok(o) => ok(json!({ "id": o.id, "title": o.title, "duration": o.duration, "position": app.sync.position(&id), "segments": o.segments, "live": o.is_live(), "channel": o.channel, "channel_id": o.channel_id, "chapters": o.chapters,
                    "subtitles": o.subtitles.iter().map(|s| json!({ "lang": s.lang, "name": s.name })).collect::<Vec<_>>() })),
                Err(e) => error(502, &e),
            }
        }
        "/api/subscribe" | "/api/unsubscribe" => {
            if !app.sync.enabled() {
                return error(400, "Dafür braucht der Player den Sync-Server");
            }
            let input: String = v["channel"].as_str().unwrap_or_default().chars().take(300).collect();
            let mut name = String::new();
            if path == "/api/unsubscribe" {
                app.sync.unsubscribe(&input);
            } else {
                // Beim laufenden Video ist der Kanal schon bekannt
                let known = match v["id"].as_str().and_then(youtube_id) {
                    Some(id) => app.videos.get(&id).await.ok().filter(|o| crate::feeds::channel_id(&o.channel_id).is_some()).map(|o| (o.channel_id.clone(), o.channel.clone(), format!("https://www.youtube.com/channel/{}/videos", o.channel_id))),
                    // Aus der Kanalsuche kommt der Name gleich mit
                    None => crate::feeds::channel_id(&input).zip(v["name"].as_str().map(str::trim).filter(|n| !n.is_empty()))
                        .map(|(id, n)| (id.to_string(), n.chars().take(300).collect(), format!("https://www.youtube.com/channel/{id}/videos"))),
                };
                let found = match known {
                    Some(k) => Ok(k),
                    None => app.videos.channel(&input).await,
                };
                let (id, n, url) = match found {
                    Ok(f) => f,
                    Err(e) => return error(502, &e),
                };
                app.sync.subscribe(&id, &n, &url);
                name = n;
            }
            let sync = app.sync.clone();
            tokio::spawn(async move { sync.sync().await });
            ok(json!({ "name": name }))
        }
        "/api/mark" => {
            let text = |k: &str| v[k].as_str().unwrap_or_default().chars().take(300).collect::<String>();
            let (Some(id), Some(on)) = (youtube_id(&text("id")), v["on"].as_bool()) else { return error(400, "Angaben fehlen") };
            match (app.sync.enabled(), text("what").as_str()) {
                (false, _) => return error(400, "Dafür braucht der Player den Sync-Server"),
                (_, "watched") => app.sync.set_watched(&id, &text("title"), on),
                (_, "later") => app.sync.set_later(&id, &text("title"), &text("channel"), on),
                _ => return error(400, "Angaben fehlen"),
            }
            let sync = app.sync.clone();
            tokio::spawn(async move { sync.sync().await });
            ok(json!({}))
        }
        "/api/progress" => {
            let (Some(id), Some(pos)) = (youtube_id(v["id"].as_str().unwrap_or_default()), v["pos"].as_f64()) else { return error(400, "Angaben fehlen") };
            // Titel und Länge kennt der Server selbst
            let Ok(o) = app.videos.get(&id).await else { return error(404, "Video ist nicht offen") };
            // Livestreams haben keine Stelle und keine Länge, sie zählen nirgends mit
            if !o.is_live() {
                let skipped = v["skipped"].as_array().into_iter().flatten().filter_map(|i| o.segments.get(i.as_u64()? as usize).cloned()).collect();
                let played = Played { seconds: v["played"].as_f64().unwrap_or(0.0).clamp(0.0, 3600.0), skipped, bytes: app.videos.take_bytes(&id) };
                app.sync.count(&id, &o.title, o.duration, &played, v["sponsorblock"] == true);
                app.sync.progress(&id, &o.title, pos, o.duration);
                app.sync.sync().await;
            }
            ok(json!({}))
        }
        _ => error(404, "Gibt es nicht"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_sessions_survive_restarts() {
        let dir = std::env::temp_dir().join(format!("hyperbolic-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let start = |password: &str| App::new(password.into(), dir.clone(), vec![], Arc::new(Videos::new(vec![])), Arc::new(Sync::new(None)));
        let valid = |app: &App, t: &str| app.signed_in(&format!("{COOKIE}={t}"), true, Instant::now());
        let app = start("richtig-lang");
        let ip = IpAddr::from([1, 1, 1, 1]);
        let login = |app: &App, remember| app.login("richtig-lang", remember, ip).unwrap();
        let (a, b, short) = (login(&app, true), login(&app, true), login(&app, false));
        assert!(!std::fs::read_to_string(dir.join("sessions.json")).unwrap().contains(&a));
        let app = start("richtig-lang");
        assert!(valid(&app, &a) && valid(&app, &b) && !valid(&app, &short) && !valid(&app, ""));
        assert!(!valid(&start("ein-neues-passwort"), &a));
        app.logout(&format!("{COOKIE}={a}"), false);
        let app = start("richtig-lang");
        assert!(!valid(&app, &a) && valid(&app, &b));
        app.logout("", true);
        assert!(!valid(&start("richtig-lang"), &b));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn visitors_behind_a_proxy() {
        let (proxy, other) = (IpAddr::from([172, 18, 0, 2]), IpAddr::from([10, 0, 0, 9]));
        let app = App::new("richtig-lang".into(), "/gibt/es/nicht".into(), vec![proxy], Arc::new(Videos::new(vec![])), Arc::new(Sync::new(None)));
        let headers = |v: &str| header::HeaderMap::from_iter([(header::HeaderName::from_static("x-forwarded-for"), v.parse().unwrap())]);
        assert_eq!(app.visitor(proxy, &headers("1.1.1.1, 203.0.113.7")), IpAddr::from([203, 0, 113, 7]), "nur was der Proxy angehängt hat");
        assert_eq!(app.visitor(other, &headers("203.0.113.7")), other, "alle anderen können viel behaupten");
        assert_eq!((app.visitor(proxy, &headers("unsinn")), app.visitor(proxy, &Default::default())), (proxy, proxy));
    }

    #[test]
    fn login_and_lockout() {
        let app = App::new("richtig-lang".into(), "/gibt/es/nicht".into(), vec![], Arc::new(Videos::new(vec![])), Arc::new(Sync::new(None)));
        let (a, b) = (IpAddr::from([1, 1, 1, 1]), IpAddr::from([2, 2, 2, 2]));
        let token = app.login("richtig-lang", false, a).unwrap();
        let now = Instant::now();
        let cookie = format!("x=1; {COOKIE}={token}");
        assert!(app.signed_in(&cookie, true, now));
        for bad in [String::new(), format!("{COOKIE}="), format!("{COOKIE}={}", &token[1..])] {
            assert!(!app.signed_in(&bad, true, now));
        }
        // Listen nachladen hält die Anmeldung nicht am Leben, Bedienung schon, aber höchstens eine Woche
        assert!(app.signed_in(&cookie, false, now + IDLE / 2) && !app.signed_in(&cookie, false, now + IDLE));
        assert!(app.signed_in(&cookie, true, now + IDLE / 2) && app.signed_in(&cookie, true, now + IDLE));
        for i in 2..14 {
            app.signed_in(&cookie, true, now + IDLE / 2 * i);
        }
        assert!(!app.signed_in(&cookie, true, now + SESSION));
        for _ in 0..TRIES {
            assert_eq!(app.login("falsch", false, a).unwrap_err().0, 401);
        }
        assert_eq!(app.login("richtig-lang", false, a).unwrap_err().0, 429);
        assert!(app.login("richtig-lang", false, b).is_ok());
    }
}
