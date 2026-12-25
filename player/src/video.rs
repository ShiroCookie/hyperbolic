//! Video auflösen (yt-dlp), daraus ein DASH-Manifest bauen und die Streams durchreichen.

use reqwest::{Client, StatusCode, Url, header};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::Semaphore;

/// So viele aufgelöste Videos bleiben im Speicher (je wenige KB)
const KEEP: usize = 32;
/// Die Adressen von YouTube gelten rund sechs Stunden
const MAX_AGE: Duration = Duration::from_secs(4 * 3600);
pub const CATEGORIES: [&str; 9] = ["sponsor", "selfpromo", "interaction", "intro", "outro", "preview", "hook", "music_offtopic", "filler"];
const NOTHING: &str = "YouTube liefert für dieses Video gerade keine passenden Streams";
const EXTRACT_TIME: Duration = Duration::from_secs(90);

/// Livestream: eine HLS-Playlist je Qualität
struct Live {
    itag: String,
    url: Url,
    codecs: String,
    bandwidth: u64,
    size: (u64, u64, u64),
}

#[derive(Clone)]
pub struct Subtitle {
    pub lang: String,
    pub name: String,
    url: Url,
}

struct Track {
    itag: String,
    url: Url,
    codecs: String,
    bandwidth: u64,
    /// (Breite, Höhe, Bilder pro Sekunde), None = Ton
    video: Option<(u64, u64, u64)>,
    /// Verzeichnis der Abschnitte (sidx): erstes und letztes Byte. Davor steht die Initialisierung.
    index: (u64, u64),
}

pub struct Video {
    pub id: String,
    pub title: String,
    pub duration: f64,
    pub segments: Vec<(f64, f64, String)>,
    agent: String,
    tracks: Vec<Track>,
    live: Vec<Live>,
    pub channel: String,
    pub channel_id: String,
    pub subtitles: Vec<Subtitle>,
    /// (Anfang, Titel)
    pub chapters: Vec<(f64, String)>,
    at: Instant,
}

pub struct Videos {
    client: Client,
    /// Voreinstellung, was übersprungen wird; geholt wird immer alles
    pub categories: Vec<String>,
    known: Mutex<HashMap<String, Arc<Video>>>,
    extracting: Semaphore,
    /// Für die Listen der Kanäle. Eigene Schlange, damit Klicks nicht warten.
    listing: Semaphore,
    /// Je Video nur eine Abfrage: Wer klickt, während es vorgeladen wird, wartet darauf
    busy: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Durchgereichte Bytes je Video, für die Statistik
    bytes: Mutex<HashMap<String, u64>>,
}

/// Nur YouTube-IDs kommen weiter; ein eingefügter Link erreicht yt-dlp nie selbst
pub fn youtube_id(input: &str) -> Option<String> {
    let input = input.trim();
    let id = |s: &str| {
        let s: String = s.chars().take_while(|c| c.is_ascii_alphanumeric() || "-_".contains(*c)).collect();
        (s.len() == 11).then_some(s)
    };
    let link = input.trim_start_matches("https://").trim_start_matches("http://");
    if link == input && !input.contains('/') {
        return id(input).filter(|i| i == input);
    }
    let (host, rest) = link.split_once('/')?;
    match host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.") {
        "youtu.be" => id(rest),
        "youtube.com" | "youtube-nocookie.com" => match rest.split_once('/') {
            Some(("shorts" | "live" | "embed", rest)) => id(rest),
            _ => rest.strip_prefix("watch?")?.split('&').find_map(|p| id(p.strip_prefix("v=")?)),
        },
        _ => None,
    }
}

/// Streams kommen nur von YouTubes eigenen Servern
fn allowed(url: &Url) -> bool {
    let local = cfg!(debug_assertions) && url.host_str() == Some("127.0.0.1"); // Testserver
    local || url.scheme() == "https" && url.host_str().is_some_and(|h| h.ends_with(".googlevideo.com"))
}

/// Nur für die Browser-Tests; im Image wirkungslos
pub fn test_setting(name: &str) -> Option<String> {
    if cfg!(debug_assertions) { std::env::var(name).ok() } else { None }
}

/// So lange gilt ein Video als gerade erst aufgelöst
fn fresh() -> Duration {
    Duration::from_secs(test_setting("TEST_FRESH").and_then(|s| s.parse().ok()).unwrap_or(30))
}

impl Videos {
    pub fn new(categories: Vec<String>) -> Self {
        let redirects = reqwest::redirect::Policy::custom(|a| if a.previous().len() < 5 && allowed(a.url()) { a.follow() } else { a.error("fremdes Ziel") });
        let client = Client::builder().redirect(redirects).connect_timeout(Duration::from_secs(10)).read_timeout(Duration::from_secs(20)).build().expect("HTTP-Client");
        Self { client, categories, known: Default::default(), extracting: Semaphore::new(2), listing: Semaphore::new(1), busy: Default::default(), bytes: Default::default() }
    }

    fn cached(&self, id: &str) -> Option<Arc<Video>> {
        self.known.lock().unwrap_or_else(|e| e.into_inner()).get(id).filter(|v| v.at.elapsed() < MAX_AGE).cloned()
    }

    pub async fn get(&self, id: &str) -> Result<Arc<Video>, String> {
        self.load(id, None).await
    }

    /// Vorladen, damit es beim Klick schon bereitliegt. Nur wenn sonst nichts läuft: Klicks haben Vorrang.
    pub async fn prepare(&self, id: &str) {
        if self.extracting.available_permits() == 2 {
            let _ = self.get(id).await;
        }
    }

    /// `stale`: dieser Stand funktioniert nicht mehr
    async fn load(&self, id: &str, stale: Option<&Arc<Video>>) -> Result<Arc<Video>, String> {
        let usable = |v: &Arc<Video>| stale.is_none_or(|s| !Arc::ptr_eq(s, v));
        if let Some(v) = self.cached(id).filter(usable) {
            return Ok(v);
        }
        let own = {
            let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
            busy.retain(|_, l| Arc::strong_count(l) > 1);
            busy.entry(id.into()).or_default().clone()
        };
        let _own = own.lock().await;
        let _turn = self.extracting.acquire().await.map_err(|e| e.to_string())?;
        // Währenddessen kann es eine andere Anfrage erledigt haben
        if let Some(v) = self.cached(id).filter(usable) {
            return Ok(v);
        }
        let start = Instant::now();
        let (json, segments) = tokio::join!(extract(id), self.sponsorblock(id));
        let mut asked = start.elapsed().as_secs_f32();
        let mut built = self.build(id, json?, segments.clone()).await;
        if matches!(&built, Err(e) if e.starts_with(NOTHING)) {
            // Manchmal lehnt YouTube frische Adressen ab, eine zweite Abfrage bringt dann neue
            tokio::time::sleep(Duration::from_secs(1)).await;
            let again = Instant::now();
            let json = extract(id).await?;
            asked += again.elapsed().as_secs_f32();
            built = self.build(id, json, segments).await;
        }
        let v = Arc::new(built?);
        println!("Video bereit nach {:.1} s, davon yt-dlp {asked:.1} s", start.elapsed().as_secs_f32());
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if known.len() >= KEEP && !known.contains_key(id) {
            let oldest = known.values().min_by_key(|v| v.at).map(|v| v.id.clone());
            oldest.map(|o| known.remove(&o));
        }
        known.insert(id.into(), v.clone());
        Ok(v)
    }

    async fn build(&self, id: &str, mut json: Value, segments: Vec<(f64, f64, String)>) -> Result<Video, String> {
        if json["live_status"] == "is_upcoming" {
            return Err("Der Livestream hat noch nicht angefangen".into());
        }
        let text = |k: &str| json[k].as_str().unwrap_or_default().to_string();
        let agent = json["formats"].as_array().and_then(|f| f.iter().find_map(|f| f["http_headers"]["User-Agent"].as_str())).unwrap_or("Mozilla/5.0").to_string();
        let mut video = Video { id: id.into(), title: json["title"].as_str().unwrap_or(id).into(), duration: 0.0, segments, agent, tracks: vec![], live: vec![], channel: text("channel"), channel_id: text("channel_id"), subtitles: subtitles(&json), chapters: chapters(&json), at: Instant::now() };
        prefer_ready(&mut json, SystemTime::now());
        let pause = wait(&json, SystemTime::now());
        if !pause.is_zero() {
            println!("YouTube gibt das Video erst in {:.0} s frei (Länge der Werbung)", pause.as_secs_f32());
            tokio::time::sleep(pause).await;
        }
        if json["live_status"] == "is_live" {
            video.live = live(&json);
            // yt-dlp hängt bei Livestreams die Uhrzeit an den Titel
            if let Some((t, _)) = video.title.rsplit_once(" 20").filter(|(_, d)| d.len() == 14 && d.bytes().all(|b| b.is_ascii_digit() || b" -:".contains(&b))) {
                video.title = t.to_string();
            }
            return if video.live.is_empty() { Err("YouTube liefert für diesen Livestream gerade keine passenden Streams".into()) } else { Ok(video) };
        }
        video.duration = json["duration"].as_f64().filter(|d| *d > 0.0).ok_or("Länge unbekannt")?;
        let mut probes = tokio::task::JoinSet::new();
        let picked = pick(&json);
        let asked = picked.len();
        for (i, t) in picked.into_iter().enumerate() {
            let request = || self.client.get(t.url.clone()).header(header::USER_AGENT, &video.agent).header(header::RANGE, "bytes=0-65535").timeout(Duration::from_secs(20));
            let requests = [request(), request(), request()];
            probes.spawn(async move {
                let mut answer = Err("keine Antwort".to_string());
                for (n, r) in requests.into_iter().enumerate() {
                    // 403 heißt oft nur: noch nicht freigegeben
                    tokio::time::sleep(Duration::from_secs(2 * n as u64)).await;
                    answer = r.send().await.map_err(|e| if e.is_timeout() { "keine Antwort" } else { "keine Verbindung" }.to_string());
                    if !matches!(&answer, Ok(a) if a.status() == StatusCode::FORBIDDEN) {
                        break;
                    }
                }
                let bytes = answer?;
                // Ohne Antwort auf den Bereich käme die ganze Datei
                if bytes.status() != StatusCode::PARTIAL_CONTENT {
                    return Err(format!("Antwort {}", bytes.status().as_u16()));
                }
                let index = find_index(&bytes.bytes().await.map_err(|_| "abgebrochen")?).ok_or("kein Verzeichnis der Abschnitte")?;
                Ok((i, Track { index, ..t }))
            });
        }
        let (mut tracks, mut refused) = (vec![], vec![]);
        for r in probes.join_all().await {
            match r {
                Ok(t) => tracks.push(t),
                Err(e) => refused.push(e),
            }
        }
        refused.sort();
        refused.dedup();
        tracks.sort_by_key(|(i, _)| *i);
        video.tracks = tracks.into_iter().map(|(_, t)| t).collect();
        if !video.tracks.iter().any(|t| t.video.is_some()) || !video.tracks.iter().any(|t| t.video.is_none()) {
            let why = nothing(&json, asked, &refused);
            println!("{id}: {why}");
            for w in json["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                println!("  {w}");
            }
            return Err(why);
        }
        Ok(video)
    }

    /// Fragt nur mit den ersten vier Zeichen des Hashs, SponsorBlock erfährt das Video also nicht
    async fn sponsorblock(&self, id: &str) -> Vec<(f64, f64, String)> {
        let hash = format!("{:x}", Sha256::digest(id));
        let Ok(mut url) = Url::parse(&format!("{}/api/skipSegments/{}", test_setting("TEST_SPONSORBLOCK").unwrap_or("https://sponsor.ajay.app".into()), &hash[..4])) else { return vec![] };
        url.query_pairs_mut().append_pair("categories", &serde_json::json!(CATEGORIES).to_string()).append_pair("actionTypes", r#"["skip"]"#);
        let json = async { self.client.get(url).timeout(Duration::from_secs(5)).send().await.ok()?.error_for_status().ok()?.bytes().await.ok() }.await;
        json.and_then(|b| serde_json::from_slice(&b).ok()).map(|j| segments(&j, id)).unwrap_or_default()
    }

    /// Suche bei YouTube, im selben Format wie die Kacheln
    pub async fn search(&self, query: &str) -> Result<Vec<Value>, String> {
        let query: String = query.chars().map(|c| if c.is_control() { ' ' } else { c }).take(120).collect();
        let _turn = self.extracting.acquire().await.map_err(|e| e.to_string())?;
        let j = ytdlp("Suche", &["--flat-playlist"], &format!("ytsearch24:{}", query.trim())).await?;
        Ok(j["entries"].as_array().into_iter().flatten().filter_map(|e| {
            let id = youtube_id(e["id"].as_str()?)?;
            Some(serde_json::json!({ "id": id, "title": e["title"], "channel": e["channel"], "duration": e["duration"], "live": e["live_status"] == "is_live" }))
        }).collect())
    }

    /// Beendete Hilfsprozesse abräumen: Bricht eine Abfrage ab, bleibt Deno sonst als Karteileiche beim Player
    /// (PID 1) hängen, bis die Höchstzahl an Prozessen erreicht ist. Nur wenn yt-dlp gerade nicht läuft, sonst fehlte dort das Ergebnis.
    pub async fn tidy(self: Arc<Self>) {
        while std::process::id() == 1 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let (Ok(_a), Ok(_b)) = (self.extracting.try_acquire_many(2), self.listing.try_acquire()) {
                while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
            }
        }
    }

    /// Die neuesten Videos eines Kanals über yt-dlp: (ID, Titel, ungefähre Unixzeit)
    pub async fn uploads(&self, channel: &str) -> Option<Vec<(String, String, i64)>> {
        let _turn = self.listing.acquire().await.ok()?;
        let url = format!("https://www.youtube.com/channel/{channel}/videos");
        let j = ytdlp("Kanal", &["--flat-playlist", "--playlist-end", "15", "--extractor-args", "youtubetab:approximate_date"], &url).await.ok()?;
        Some(uploads(&j))
    }

    /// Kanäle nach Namen suchen
    pub async fn channels(&self, query: &str) -> Result<Vec<Value>, String> {
        let query: String = query.chars().map(|c| if c.is_control() { ' ' } else { c }).take(120).collect();
        // `sp` ist YouTubes Filter „nur Kanäle“
        let url = Url::parse_with_params("https://www.youtube.com/results", [("search_query", query.trim()), ("sp", "EgIQAg==")]).map_err(|e| e.to_string())?;
        let _turn = self.extracting.acquire().await.map_err(|e| e.to_string())?;
        Ok(channels(&ytdlp("Kanalsuche", &["--flat-playlist", "--playlist-end", "8"], url.as_str()).await?))
    }

    pub async fn channel(&self, input: &str) -> Result<(String, String, String), String> {
        let _turn = self.extracting.acquire().await.map_err(|e| e.to_string())?;
        channel(input).await
    }

    fn count(&self, id: &str, r: &reqwest::Response) {
        *self.bytes.lock().unwrap_or_else(|e| e.into_inner()).entry(id.into()).or_default() += r.content_length().unwrap_or(0);
    }

    /// Seit dem letzten Aufruf durchgereicht
    pub fn take_bytes(&self, id: &str) -> u64 {
        self.bytes.lock().unwrap_or_else(|e| e.into_inner()).remove(id).unwrap_or(0)
    }

    /// Playlist eines Livestreams; die Abschnitte darin zeigen danach auf den Player
    pub async fn live_playlist(&self, id: &str, itag: &str) -> Result<String, String> {
        let mut v = self.get(id).await?;
        for last in [false, true] {
            let l = v.live.iter().find(|l| l.itag == itag).ok_or("Diese Qualität gibt es nicht mehr")?;
            let r = self.client.get(l.url.clone()).header(header::USER_AGENT, &v.agent).timeout(Duration::from_secs(20)).send().await.map_err(|e| e.without_url().to_string())?;
            if r.status().is_success() {
                let base = r.url().clone();
                return Ok(rewrite(&r.text().await.map_err(|e| e.without_url().to_string())?, &base));
            }
            if last || v.at.elapsed() < fresh() {
                return Err(format!("YouTube antwortet mit {}", r.status()));
            }
            v = self.load(id, Some(&v)).await?;
        }
        unreachable!()
    }

    /// Abschnitt eines Livestreams. Die Adresse kommt vom Browser, erlaubt sind nur YouTubes Videoserver.
    pub async fn live_segment(&self, id: &str, url: &str) -> Result<reqwest::Response, String> {
        let url = Url::parse(url).ok().filter(allowed).ok_or("Fremde Adresse")?;
        let r = self.client.get(url).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.without_url().to_string())?;
        self.count(id, &r);
        Ok(r)
    }

    pub async fn subtitle(&self, id: &str, lang: &str) -> Result<reqwest::Response, String> {
        let v = self.get(id).await?;
        let s = v.subtitles.iter().find(|s| s.lang == lang).ok_or("Diese Untertitel gibt es nicht")?;
        self.client.get(s.url.clone()).header(header::USER_AGENT, &v.agent).timeout(Duration::from_secs(20)).send().await.and_then(|r| r.error_for_status()).map_err(|e| e.without_url().to_string())
    }

    pub async fn thumbnail(&self, id: &str) -> Option<reqwest::Response> {
        let r = self.client.get(format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")).timeout(Duration::from_secs(15)).send().await.ok()?;
        (r.status() == StatusCode::OK).then_some(r)
    }

    /// Einen Bereich eines Streams holen. Abgelaufene Adressen werden einmal erneuert.
    pub async fn stream(&self, id: &str, itag: &str, range: &str) -> Result<reqwest::Response, String> {
        let mut v = self.get(id).await?;
        for last in [false, true] {
            let t = v.tracks.iter().find(|t| t.itag == itag).ok_or("Diese Qualität gibt es nicht mehr")?;
            let r = self.client.get(t.url.clone()).header(header::USER_AGENT, &v.agent).header(header::RANGE, range).send().await.map_err(|e| e.without_url().to_string())?;
            if r.status() == StatusCode::PARTIAL_CONTENT {
                self.count(id, &r);
                return Ok(r);
            }
            // Ein gerade erst aufgelöstes Video noch einmal aufzulösen, hilft nicht
            if last || v.at.elapsed() < fresh() {
                return Err(format!("YouTube antwortet mit {}", r.status()));
            }
            v = self.load(id, Some(&v)).await?;
        }
        unreachable!()
    }
}

fn segments(json: &Value, id: &str) -> Vec<(f64, f64, String)> {
    let mut out: Vec<(f64, f64, String)> = json.as_array().into_iter().flatten().filter(|v| v["videoID"] == id)
        .flat_map(|v| v["segments"].as_array().cloned().unwrap_or_default())
        .filter_map(|s| Some((s["segment"][0].as_f64()?, s["segment"][1].as_f64()?, s["category"].as_str()?.to_string())))
        .filter(|(a, b, _)| b > a).collect();
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

async fn extract(id: &str) -> Result<Value, String> {
    ytdlp(id, &["--no-playlist"], &format!("https://www.youtube.com/watch?v={id}")).await
}

/// Ohne Angekündigtes, Laufendes und Videos nur für Mitglieder
fn uploads(j: &Value) -> Vec<(String, String, i64)> {
    j["entries"].as_array().into_iter().flatten().filter(|e| !matches!(e["live_status"].as_str(), Some("is_upcoming" | "is_live")) && e["availability"] != "subscriber_only")
        .filter_map(|e| Some((youtube_id(e["id"].as_str()?)?, e["title"].as_str()?.to_string(), e["timestamp"].as_f64()? as i64))).collect()
}

/// Treffer der Kanalsuche; außer ID und Name kann alles fehlen
fn channels(j: &Value) -> Vec<Value> {
    j["entries"].as_array().into_iter().flatten().filter_map(|e| {
        let id = crate::feeds::channel_id(e["channel_id"].as_str().or(e["id"].as_str())?)?;
        let name = e["channel"].as_str().or(e["title"].as_str())?;
        Some(serde_json::json!({ "id": id, "name": name, "handle": e["uploader_id"], "followers": e["channel_follower_count"], "verified": e["channel_is_verified"] == true }))
    }).collect()
}

/// Kanal zu einem Link: (Kanal-ID, Name, Link)
async fn channel(input: &str) -> Result<(String, String, String), String> {
    if let Some(id) = youtube_id(input) {
        let j = extract(&id).await?;
        let (c, name) = (j["channel_id"].as_str().and_then(crate::feeds::channel_id).ok_or("Kein Kanal gefunden")?, j["channel"].as_str().unwrap_or("Kanal"));
        return Ok((c.into(), name.into(), format!("https://www.youtube.com/channel/{c}/videos")));
    }
    let url = format!("https://www.youtube.com/{}/videos", channel_path(input).ok_or("Das ist kein YouTube-Kanal. Möglich sind @name, ein Link zum Kanal oder zu einem seiner Videos.")?);
    let j = ytdlp(input, &["--flat-playlist", "--playlist-end", "1"], &url).await?;
    let c = j["channel_id"].as_str().and_then(crate::feeds::channel_id).ok_or("Kein Kanal gefunden")?;
    Ok((c.into(), j["channel"].as_str().unwrap_or(c).into(), url))
}

/// `@name`, `channel/UC…`, `c/name` oder `user/name`, neu zusammengesetzt aus geprüften Teilen
fn channel_path(input: &str) -> Option<String> {
    let input = input.trim();
    let name = |s: &str| (!s.is_empty() && s.len() <= 200 && s.chars().all(|c| c.is_alphanumeric() || "-_.%·".contains(c)) && !s.contains("..")).then(|| s.to_string());
    if let Some(id) = crate::feeds::channel_id(input) {
        return Some(format!("channel/{id}"));
    }
    let path = if input.starts_with('@') {
        input
    } else {
        let (host, path) = input.trim_start_matches("https://").trim_start_matches("http://").split_once('/')?;
        ["youtube.com", "www.youtube.com", "m.youtube.com"].contains(&host).then_some(path)?
    };
    let mut parts = path.split(['/', '?', '#']);
    match parts.next()? {
        handle if handle.starts_with('@') => Some(format!("@{}", name(&handle[1..])?)),
        "channel" => Some(format!("channel/{}", crate::feeds::channel_id(parts.next()?)?)),
        kind @ ("c" | "user") => Some(format!("{kind}/{}", name(parts.next()?)?)),
        _ => None,
    }
}

async fn ytdlp(what: &str, options: &[&str], url: &str) -> Result<Value, String> {
    let program = std::env::var("YTDLP").unwrap_or_else(|_| "yt-dlp".into());
    let run = tokio::process::Command::new(program)
        .args(["--ignore-config", "--js-runtimes", "deno", "--js-runtimes", "quickjs", "-J"])
        .args(options).arg("--").arg(url)
        // Schlüssel und Passwort gehen yt-dlp nichts an
        .env_remove("SYNC_KEY").env_remove("PLAYER_PASSWORD").env_remove("SYNC_KEY_FILE").env_remove("PLAYER_PASSWORD_FILE")
        .stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(EXTRACT_TIME, run).await.map_err(|_| "yt-dlp antwortet nicht")?.map_err(|e| format!("yt-dlp startet nicht: {e}"))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let line = text.lines().rev().find(|l| l.starts_with("ERROR")).unwrap_or("unbekannter Fehler").to_string();
        println!("{what}: {line}");
        if line.contains("not a bot") {
            return Err("YouTube hält den Server gerade für einen Bot und verlangt eine Anmeldung. Meist hilft es, später noch einmal zu versuchen.".into());
        }
        return Err(line.chars().take(300).collect());
    }
    let mut json: Value = serde_json::from_slice(&out.stdout).map_err(|_| "yt-dlp lieferte nichts Lesbares")?;
    // Warnungen sind nur wichtig, wenn danach nichts Brauchbares da ist
    if json.is_object() {
        json["warnings"] = String::from_utf8_lossy(&out.stderr).lines().filter(|l| l.starts_with("WARNING")).map(|l| l.chars().take(300).collect::<String>()).collect();
    }
    Ok(json)
}

/// H.264 und AV1 je Höhe einmal, dazu die beste Tonspur in der Originalsprache.
/// Nur MP4: Dort steht das Verzeichnis der Abschnitte am Anfang, umgewandelt werden muss nichts.
fn pick(json: &Value) -> Vec<Track> {
    let mut best: HashMap<(bool, u64), (i64, Track)> = HashMap::new();
    let mut audio: Option<((i64, u64), Track)> = None;
    for f in json["formats"].as_array().into_iter().flatten() {
        let text = |k: &str| f[k].as_str().unwrap_or("none");
        let num = |k: &str| f[k].as_f64().unwrap_or(0.0).round() as u64;
        let itag = text("format_id").to_string();
        let Some(url) = Url::parse(text("url")).ok().filter(allowed) else { continue };
        if !text("protocol").starts_with("http") || text("protocol").contains("dash") || itag.contains("drc") || !itag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            continue;
        }
        let (v, a) = (text("vcodec"), text("acodec"));
        let codecs = if v == "none" { a } else { v }.to_string();
        if !codecs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') {
            continue;
        }
        let bandwidth = (f["tbr"].as_f64().unwrap_or(1.0) * 1000.0) as u64;
        let track = |video| Track { itag: itag.clone(), url: url.clone(), codecs: codecs.clone(), bandwidth: bandwidth.max(1), video, index: (0, 0) };
        if v == "none" && text("ext") == "m4a" {
            let rank = (f["language_preference"].as_i64().unwrap_or(-1), bandwidth);
            if audio.as_ref().is_none_or(|(r, _)| rank > *r) {
                audio = Some((rank, track(None)));
            }
        } else if a == "none" && text("ext") == "mp4" && (v.starts_with("avc1") || v.starts_with("av01")) && matches!(text("dynamic_range"), "SDR" | "none") {
            let slot = (v.starts_with("av01"), num("height"));
            if best.get(&slot).is_none_or(|(b, _)| bandwidth as i64 > *b) {
                best.insert(slot, (bandwidth as i64, track(Some((num("width"), num("height"), num("fps").max(1))))));
            }
        }
    }
    let mut out: Vec<_> = best.into_iter().collect();
    out.sort_by_key(|(slot, _)| *slot);
    out.into_iter().map(|(_, (_, t))| t).chain(audio.map(|(_, t)| t)).collect()
}

/// YouTube gibt frische Adressen erst frei, wenn die Werbung davor vorbei wäre, vorher kommt 403. yt-dlp nennt den Zeitpunkt.
fn wait(json: &Value, now: SystemTime) -> Duration {
    let from = json["formats"].as_array().into_iter().flatten().filter_map(|f| f["available_at"].as_f64()).fold(0.0, f64::max);
    let now = now.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs_f64();
    Duration::from_secs_f64((from - now).clamp(0.0, 60.0))
}

/// Was noch gesperrt ist, weglassen, wenn es dasselbe auch sofort gibt
fn prefer_ready(json: &mut Value, now: SystemTime) {
    let Some(all) = json["formats"].as_array() else { return };
    let ready: Vec<Value> = all.iter().filter(|f| wait(&serde_json::json!({ "formats": [f] }), now).is_zero()).cloned().collect();
    let ready = serde_json::json!({ "formats": ready });
    let best = |j: &Value| {
        let t = pick(j);
        t.iter().any(|t| t.video.is_none()).then(|| t.iter().filter_map(|t| Some(t.video?.1)).max()).flatten()
    };
    let same = if json["live_status"] == "is_live" { !live(&ready).is_empty() } else { best(&ready).is_some() && best(&ready) >= best(json) };
    if same {
        json["formats"] = ready["formats"].clone();
    }
}

/// Warum es nicht geht, in einem Satz
fn nothing(json: &Value, asked: usize, refused: &[String]) -> String {
    let mut kinds: Vec<_> = json["formats"].as_array().into_iter().flatten().filter(|f| f["vcodec"] != "none" || f["acodec"] != "none")
        .map(|f| format!("{}/{}", f["protocol"].as_str().unwrap_or("?"), f["ext"].as_str().unwrap_or("?"))).collect();
    kinds.sort();
    kinds.dedup();
    let what = if json["live_status"] == "post_live" {
        "der Livestream ist gerade erst vorbei und wird noch umgewandelt".into()
    } else if asked > 0 && !refused.is_empty() {
        format!("{asked} gefunden, beim Abruf: {}", refused.join(", "))
    } else if kinds.is_empty() {
        "keine Formate".into()
    } else {
        format!("nur {}", kinds.join(", "))
    };
    format!("{NOTHING} ({what})")
}

fn chapters(json: &Value) -> Vec<(f64, String)> {
    json["chapters"].as_array().into_iter().flatten().filter_map(|c| Some((c["start_time"].as_f64()?, c["title"].as_str()?.to_string()))).take(200).collect()
}

fn live(json: &Value) -> Vec<Live> {
    let mut best: HashMap<u64, Live> = HashMap::new();
    for f in json["formats"].as_array().into_iter().flatten() {
        let text = |k: &str| f[k].as_str().unwrap_or("none");
        let num = |k: &str| f[k].as_f64().unwrap_or(0.0).round() as u64;
        let (v, a, itag) = (text("vcodec"), text("acodec"), text("format_id"));
        let Some(url) = Url::parse(text("url")).ok().filter(allowed) else { continue };
        let plain = |s: &str, extra: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c));
        if !text("protocol").starts_with("m3u8") || v == "none" || a == "none" || !plain(itag, "-") || !plain(v, ".") || !plain(a, ".") {
            continue;
        }
        let bandwidth = (f["tbr"].as_f64().unwrap_or(1.0) * 1000.0).max(1.0) as u64;
        if best.get(&num("height")).is_none_or(|b| bandwidth > b.bandwidth) {
            best.insert(num("height"), Live { itag: itag.into(), url, codecs: format!("{v},{a}"), bandwidth, size: (num("width"), num("height"), num("fps").max(1)) });
        }
    }
    let mut out: Vec<_> = best.into_values().collect();
    out.sort_by_key(|l| l.size.1);
    out
}

/// Adressen in einer HLS-Playlist auf den Player umbiegen
fn rewrite(playlist: &str, base: &Url) -> String {
    let ours = |u: &str| base.join(u).ok().filter(allowed).map(|u| {
        let q: String = u.as_str().bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        format!("../segment?u={q}")
    }).unwrap_or_default();
    playlist.lines().map(|l| {
        let l = l.trim();
        if l.is_empty() {
            String::new()
        } else if !l.starts_with('#') {
            ours(l)
        } else if let Some((a, (u, b))) = l.split_once("URI=\"").and_then(|(a, r)| Some((a, r.split_once('"')?))) {
            format!("{a}URI=\"{}\"{b}", ours(u))
        } else {
            l.to_string()
        }
    }).collect::<Vec<_>>().join("\n") + "\n"
}

/// Alle echten Untertitel, automatische nur im Original, auf Deutsch und Englisch
fn subtitles(json: &Value) -> Vec<Subtitle> {
    let mut out: Vec<Subtitle> = vec![];
    let track = |lang: &str, formats: &Value, auto: bool| {
        let f = formats.as_array()?.iter().find(|f| f["ext"] == "vtt")?;
        let url = Url::parse(f["url"].as_str()?).ok()?;
        let local = cfg!(debug_assertions) && url.host_str() == Some("127.0.0.1");
        if !local && !(url.scheme() == "https" && url.host_str() == Some("www.youtube.com") && url.path() == "/api/timedtext") || !lang.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
            return None;
        }
        let name = f["name"].as_str().unwrap_or(lang);
        Some(Subtitle { lang: if auto { format!("auto-{lang}") } else { lang.into() }, name: if auto { format!("{name} (automatisch)") } else { name.into() }, url })
    };
    out.extend(json["subtitles"].as_object().into_iter().flatten().filter_map(|(l, f)| track(l, f, false)));
    let auto = json["automatic_captions"].as_object();
    for (l, f) in auto.into_iter().flatten().filter(|(l, _)| l.ends_with("-orig") || ["de", "en"].contains(&l.as_str())) {
        // Was es schon richtig oder im Original gibt, nicht noch einmal
        if !out.iter().any(|s| s.lang == *l) && !auto.is_some_and(|a| a.contains_key(&format!("{l}-orig"))) {
            out.extend(track(l, f, true));
        }
    }
    out
}

/// Sucht den sidx-Block am Dateianfang
fn find_index(b: &[u8]) -> Option<(u64, u64)> {
    let mut at = 0usize;
    loop {
        let head = b.get(at..at + 8)?;
        let size = u32::from_be_bytes(head[..4].try_into().ok()?) as usize;
        if size < 8 {
            return None;
        }
        if &head[4..] == b"sidx" {
            return Some((at as u64, (at + size) as u64 - 1));
        }
        at += size;
    }
}

impl Video {
    pub fn is_live(&self) -> bool {
        !self.live.is_empty()
    }

    pub fn live_manifest(&self) -> String {
        let mut m = String::from("#EXTM3U\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        for l in &self.live {
            let _ = writeln!(m, "#EXT-X-STREAM-INF:BANDWIDTH={},CODECS=\"{}\",RESOLUTION={}x{},FRAME-RATE={}\nlive/{}.m3u8", l.bandwidth, l.codecs, l.size.0, l.size.1, l.size.2, l.itag);
        }
        m
    }

    pub fn manifest(&self) -> String {
        let mut m = format!("<?xml version=\"1.0\"?>\n<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\" minBufferTime=\"PT2S\" mediaPresentationDuration=\"PT{}S\"><Period>", self.duration);
        let groups: [(&str, &dyn Fn(&Track) -> bool); 3] = [
            ("video/mp4", &|t| t.video.is_some() && t.codecs.starts_with("avc1")),
            ("video/mp4", &|t| t.video.is_some() && t.codecs.starts_with("av01")),
            ("audio/mp4", &|t| t.video.is_none()),
        ];
        for (mime, belongs) in groups {
            let tracks: Vec<_> = self.tracks.iter().filter(|t| belongs(t)).collect();
            if tracks.is_empty() {
                continue;
            }
            let _ = write!(m, "<AdaptationSet mimeType=\"{mime}\" subsegmentAlignment=\"true\">");
            for t in tracks {
                let size = t.video.map(|(w, h, f)| format!(" width=\"{w}\" height=\"{h}\" frameRate=\"{f}\"")).unwrap_or_default();
                let (from, to) = t.index;
                let _ = write!(m, "<Representation id=\"{0}\" codecs=\"{1}\" bandwidth=\"{2}\"{size}><BaseURL>{0}</BaseURL><SegmentBase indexRange=\"{from}-{to}\"><Initialization range=\"0-{3}\"/></SegmentBase></Representation>", t.itag, t.codecs, t.bandwidth, from.saturating_sub(1));
            }
            m.push_str("</AdaptationSet>");
        }
        m.push_str("</Period></MPD>");
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_youtube_ids_pass() {
        for ok in ["dQw4w9WgXcQ", "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=9", "https://m.youtube.com/watch?app=x&v=dQw4w9WgXcQ", "https://youtu.be/dQw4w9WgXcQ?si=x", "youtube.com/shorts/dQw4w9WgXcQ", " https://www.youtube.com/live/dQw4w9WgXcQ "] {
            assert_eq!(youtube_id(ok).as_deref(), Some("dQw4w9WgXcQ"), "{ok}");
        }
        for bad in ["", "--exec=reboot", "https://evil.de/watch?v=dQw4w9WgXcQ", "https://youtube.com.evil.de/watch?v=dQw4w9WgXcQ", "https://youtu.be/kurz", "file:///etc/passwd", "https://www.youtube.com/@kanal"] {
            assert_eq!(youtube_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn streams_only_from_youtube() {
        let ok = |u: &str| allowed(&Url::parse(u).unwrap());
        assert!(ok("https://rr4---sn-x.googlevideo.com/videoplayback?x=1"));
        assert!(!ok("http://rr4---sn-x.googlevideo.com/a") && !ok("https://googlevideo.com.evil.de/") && !ok("https://192.168.1.1/") && !ok("https://evilgooglevideo.com/"));
    }

    #[test]
    fn picks_original_audio_and_one_track_per_height() {
        let u = "https://a.googlevideo.com/x";
        let v = |id: &str, codec: &str, h: u64, tbr: f64, range: &str| json!({ "format_id": id, "url": u, "protocol": "https", "ext": "mp4", "vcodec": codec, "acodec": "none", "height": h, "width": h * 2, "fps": 30, "tbr": tbr, "dynamic_range": range });
        let a = |id: &str, pref: i64, tbr: f64| json!({ "format_id": id, "url": u, "protocol": "https", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "language_preference": pref, "tbr": tbr });
        let j = json!({ "formats": [v("136", "avc1.4d401f", 720, 900.0, "SDR"), v("298", "avc1.4d4020", 720, 2000.0, "SDR"), v("398", "av01.0.08M.08", 720, 800.0, "SDR"), v("698", "av01.0.08M.10", 720, 999.0, "HDR10"),
            a("139", 10, 48.0), a("140-0", -1, 129.0), a("140-1", 10, 129.0), a("140-drc", 10, 130.0),
            json!({ "format_id": "18", "url": u, "protocol": "https", "ext": "mp4", "vcodec": "avc1.42001E", "acodec": "mp4a.40.2", "height": 360 })] });
        assert_eq!(pick(&j).iter().map(|t| t.itag.as_str()).collect::<Vec<_>>(), ["298", "398", "140-1"]);
    }

    #[test]
    fn live_playlist_points_to_us() {
        let base = Url::parse("https://manifest.googlevideo.com/api/x/index.m3u8").unwrap();
        let out = rewrite("#EXTM3U\n#EXT-X-MAP:URI=\"init?a=1&b\",X=1\n#EXTINF:5.0,\nhttps://rr1.googlevideo.com/seg/1.ts\nhttps://evil.de/2.ts\n", &base);
        assert_eq!(out.lines().collect::<Vec<_>>(), ["#EXTM3U", "#EXT-X-MAP:URI=\"../segment?u=https%3A%2F%2Fmanifest.googlevideo.com%2Fapi%2Fx%2Finit%3Fa%3D1%26b\",X=1", "#EXTINF:5.0,", "../segment?u=https%3A%2F%2Frr1.googlevideo.com%2Fseg%2F1.ts", ""]);
    }

    #[test]
    fn channels_from_links() {
        for (i, o) in [("@Fireship", Some("@Fireship")), ("https://www.youtube.com/@Fireship/videos?x=1", Some("@Fireship")), ("youtube.com/c/Name", Some("c/Name")), ("https://m.youtube.com/channel/UCsBjURrPoezykLs9EqgamOA", Some("channel/UCsBjURrPoezykLs9EqgamOA")), ("UCsBjURrPoezykLs9EqgamOA", Some("channel/UCsBjURrPoezykLs9EqgamOA")),
            ("@", None), ("@a b", None), ("@..", None), ("https://evil.de/@x", None), ("--exec", None), ("https://www.youtube.com/feed/subscriptions", None)] {
            assert_eq!(channel_path(i).as_deref(), o, "{i}");
        }
    }

    #[test]
    fn channels_from_search() {
        let id = "UCsBjURrPoezykLs9EqgamOA";
        let found = channels(&json!({ "entries": [
            { "id": id, "channel_id": id, "channel": "Fireship", "uploader_id": "@Fireship", "channel_follower_count": 4000000, "channel_is_verified": true },
            { "id": id, "title": "Nur das Nötigste" }, { "id": "dQw4w9WgXcQ", "title": "Ein Video" }, { "id": id }, null] }));
        assert_eq!(found, [json!({ "id": id, "name": "Fireship", "handle": "@Fireship", "followers": 4000000, "verified": true }),
            json!({ "id": id, "name": "Nur das Nötigste", "handle": null, "followers": null, "verified": false })]);
        assert!(channels(&json!({})).is_empty());
    }

    #[test]
    fn waits_until_available() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let w = |a: Value| wait(&json!({ "formats": a }), now).as_secs();
        assert_eq!(w(json!([{ "available_at": 1003 }, { "available_at": 1006 }, {}, { "available_at": null }])), 6);
        assert_eq!((w(json!([{ "available_at": 990 }])), w(json!([])), w(json!([{ "available_at": 9e9 }]))), (0, 0, 60));
        let f = |id: &str, height: u64, at: u64| json!({ "format_id": id, "url": "https://rr1.googlevideo.com/v", "protocol": "https", "ext": if height > 0 { "mp4" } else { "m4a" },
            "vcodec": if height > 0 { "avc1.4d401f" } else { "none" }, "acodec": if height > 0 { "none" } else { "mp4a.40.2" }, "height": height, "width": height, "available_at": at });
        let left = |formats: Value| {
            let mut j = json!({ "formats": formats });
            prefer_ready(&mut j, now);
            wait(&j, now).as_secs()
        };
        assert_eq!(left(json!([f("1", 720, 1009), f("2", 720, 0), f("3", 0, 0)])), 0, "gleich gut und sofort da");
        assert_eq!(left(json!([f("1", 1080, 1009), f("2", 720, 0), f("3", 0, 0)])), 9, "bessere Qualität ist das Warten wert");
        assert_eq!(left(json!([f("1", 720, 1009), f("2", 720, 0), f("3", 0, 1009)])), 9, "Ton fehlt sonst");
    }

    #[test]
    fn chooses_subtitles() {
        let t = |n: &str| json!([{ "ext": "json3", "url": "x" }, { "ext": "vtt", "name": n, "url": "https://www.youtube.com/api/timedtext?v=x" }]);
        let j = json!({ "subtitles": { "de": t("Deutsch"), "live_chat": [{ "ext": "json" }], "fr": [{ "ext": "vtt", "url": "https://evil.de/api/timedtext" }] },
            "automatic_captions": { "en-orig": t("English (Original)"), "en": t("English"), "de": t("German"), "ja": t("Japanese") } });
        assert_eq!(subtitles(&j).iter().map(|s| s.lang.as_str()).collect::<Vec<_>>(), ["de", "auto-en-orig"]);
    }

    #[test]
    fn finds_the_index() {
        let mut b = vec![0, 0, 0, 12, b'f', b't', b'y', b'p', 0, 0, 0, 0, 0, 0, 0, 20, b's', b'i', b'd', b'x'];
        assert_eq!(find_index(&b), Some((12, 31)));
        b[15] = 0;
        assert_eq!(find_index(&b), None);
        assert_eq!(find_index(b"kurz"), None);
    }

    #[test]
    fn sponsorblock_answer_is_filtered_by_video() {
        let s = |a: f64, b: f64| json!({ "segment": [a, b], "category": "sponsor" });
        let j = json!([{ "videoID": "fremd", "segments": [s(1.0, 2.0)] }, { "videoID": "meins", "segments": [s(50.0, 60.0), s(5.0, 9.0), s(3.0, 3.0)] }]);
        assert_eq!(segments(&j, "meins").iter().map(|s| s.0).collect::<Vec<_>>(), [5.0, 50.0]);
    }
}
