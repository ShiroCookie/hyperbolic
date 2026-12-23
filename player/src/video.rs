//! Video auflösen (yt-dlp), daraus ein DASH-Manifest bauen und die Streams durchreichen.

use reqwest::{Client, StatusCode, Url, header};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// So viele aufgelöste Videos bleiben im Speicher (je wenige KB)
const KEEP: usize = 32;
/// Die Adressen von YouTube gelten rund sechs Stunden
const MAX_AGE: Duration = Duration::from_secs(4 * 3600);
const EXTRACT_TIME: Duration = Duration::from_secs(90);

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
    at: Instant,
}

pub struct Videos {
    client: Client,
    categories: Vec<String>,
    known: Mutex<HashMap<String, Arc<Video>>>,
    extracting: Semaphore,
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

impl Videos {
    pub fn new(categories: Vec<String>) -> Self {
        let redirects = reqwest::redirect::Policy::custom(|a| if a.previous().len() < 5 && allowed(a.url()) { a.follow() } else { a.error("fremdes Ziel") });
        let client = Client::builder().redirect(redirects).connect_timeout(Duration::from_secs(10)).read_timeout(Duration::from_secs(20)).build().expect("HTTP-Client");
        Self { client, categories, known: Default::default(), extracting: Semaphore::new(2) }
    }

    fn cached(&self, id: &str) -> Option<Arc<Video>> {
        self.known.lock().unwrap_or_else(|e| e.into_inner()).get(id).filter(|v| v.at.elapsed() < MAX_AGE).cloned()
    }

    pub async fn get(&self, id: &str) -> Result<Arc<Video>, String> {
        self.load(id, None).await
    }

    /// `stale`: dieser Stand funktioniert nicht mehr
    async fn load(&self, id: &str, stale: Option<&Arc<Video>>) -> Result<Arc<Video>, String> {
        let usable = |v: &Arc<Video>| stale.is_none_or(|s| !Arc::ptr_eq(s, v));
        if let Some(v) = self.cached(id).filter(usable) {
            return Ok(v);
        }
        let _turn = self.extracting.acquire().await.map_err(|e| e.to_string())?;
        // Währenddessen kann es eine andere Anfrage erledigt haben
        if let Some(v) = self.cached(id).filter(usable) {
            return Ok(v);
        }
        let (json, segments) = tokio::join!(extract(id), self.sponsorblock(id));
        let v = Arc::new(self.build(id, json?, segments).await?);
        let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        if known.len() >= KEEP && !known.contains_key(id) {
            let oldest = known.values().min_by_key(|v| v.at).map(|v| v.id.clone());
            oldest.map(|o| known.remove(&o));
        }
        known.insert(id.into(), v.clone());
        Ok(v)
    }

    async fn build(&self, id: &str, json: Value, segments: Vec<(f64, f64, String)>) -> Result<Video, String> {
        if matches!(json["live_status"].as_str(), Some("is_live" | "is_upcoming" | "post_live")) {
            return Err("Livestreams gehen hier noch nicht".into());
        }
        let duration = json["duration"].as_f64().filter(|d| *d > 0.0).ok_or("Länge unbekannt")?;
        let agent = json["formats"].as_array().and_then(|f| f.iter().find_map(|f| f["http_headers"]["User-Agent"].as_str())).unwrap_or("Mozilla/5.0").to_string();
        let mut probes = tokio::task::JoinSet::new();
        for (i, t) in pick(&json).into_iter().enumerate() {
            let request = self.client.get(t.url.clone()).header(header::USER_AGENT, &agent).header(header::RANGE, "bytes=0-65535").timeout(Duration::from_secs(20));
            probes.spawn(async move {
                let bytes = request.send().await.ok()?.error_for_status().ok()?;
                // Ohne Antwort auf den Bereich käme die ganze Datei
                if bytes.status() != StatusCode::PARTIAL_CONTENT {
                    return None;
                }
                Some((i, Track { index: find_index(&bytes.bytes().await.ok()?)?, ..t }))
            });
        }
        let mut tracks: Vec<_> = probes.join_all().await.into_iter().flatten().collect();
        tracks.sort_by_key(|(i, _)| *i);
        let tracks: Vec<Track> = tracks.into_iter().map(|(_, t)| t).collect();
        if !tracks.iter().any(|t| t.video.is_some()) || !tracks.iter().any(|t| t.video.is_none()) {
            return Err("YouTube liefert für dieses Video gerade keine passenden Streams".into());
        }
        Ok(Video { id: id.into(), title: json["title"].as_str().unwrap_or(id).into(), duration, segments, agent, tracks, at: Instant::now() })
    }

    /// Fragt nur mit den ersten vier Zeichen des Hashs, SponsorBlock erfährt das Video also nicht
    async fn sponsorblock(&self, id: &str) -> Vec<(f64, f64, String)> {
        if self.categories.is_empty() {
            return vec![];
        }
        let hash = format!("{:x}", Sha256::digest(id));
        let Ok(mut url) = Url::parse(&format!("https://sponsor.ajay.app/api/skipSegments/{}", &hash[..4])) else { return vec![] };
        url.query_pairs_mut().append_pair("categories", &serde_json::json!(self.categories).to_string()).append_pair("actionTypes", r#"["skip"]"#);
        let json = async { self.client.get(url).timeout(Duration::from_secs(5)).send().await.ok()?.error_for_status().ok()?.bytes().await.ok() }.await;
        json.and_then(|b| serde_json::from_slice(&b).ok()).map(|j| segments(&j, id)).unwrap_or_default()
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
                return Ok(r);
            }
            // Ein gerade erst aufgelöstes Video noch einmal aufzulösen, hilft nicht
            if last || v.at.elapsed() < Duration::from_secs(30) {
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
    let program = std::env::var("YTDLP").unwrap_or_else(|_| "yt-dlp".into());
    let run = tokio::process::Command::new(program)
        .args(["--ignore-config", "--js-runtimes", "quickjs", "--no-playlist", "--no-warnings", "-J", "--"])
        .arg(format!("https://www.youtube.com/watch?v={id}"))
        // Schlüssel und Passwort gehen yt-dlp nichts an
        .env_remove("SYNC_KEY").env_remove("PLAYER_PASSWORD")
        .stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(EXTRACT_TIME, run).await.map_err(|_| "yt-dlp antwortet nicht")?.map_err(|e| format!("yt-dlp startet nicht: {e}"))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let line = text.lines().rev().find(|l| l.starts_with("ERROR")).unwrap_or("unbekannter Fehler").to_string();
        println!("{id}: {line}");
        if line.contains("not a bot") {
            return Err("YouTube hält den Server gerade für einen Bot und verlangt eine Anmeldung. Meist hilft es, später noch einmal zu versuchen.".into());
        }
        return Err(line.chars().take(300).collect());
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "yt-dlp lieferte nichts Lesbares".into())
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
