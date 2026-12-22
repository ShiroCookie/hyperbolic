//! Lokale Schnittstelle für das Browser-Add-on (nur 127.0.0.1).
//!
//! POST /download  {"url": "...", "quality": "default|best|2160|1440|1080|720|480|audio|mp3"}
//! POST /subscribe {"url": "..."}  Kanal abonnieren
//! GET  /ping
//! POST /show      Fenster nach vorn holen (zweiter Programmstart)
//!
//! Schutz gegen Missbrauch durch Webseiten:
//! - Host muss 127.0.0.1/localhost:PORT sein (verhindert DNS-Rebinding)
//! - ein gesetzter Origin muss ein Browser-Add-on sein (moz-extension://, chrome-extension://)
//! - Header `X-Hyperbolic: 1` ist Pflicht; Webseiten bräuchten dafür einen CORS-Preflight,
//!   den wir nie erlauben

use crate::config::Quality;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;
use std::time::Duration;

pub const PORT: u16 = 47811;
const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Leer = nur das Fenster zeigen
    pub url: String,
    /// None = Standardqualität aus den Einstellungen
    pub quality: Option<Quality>,
    /// Kanal abonnieren statt laden
    pub subscribe: bool,
    /// Wayland-Token des zweiten Programmstarts (nur /show)
    pub token: Option<String>,
}

pub fn quality_from_key(key: &str) -> Option<Quality> {
    match key {
        "best" => Some(Quality::Best),
        "2160" => Some(Quality::P2160),
        "1440" => Some(Quality::P1440),
        "1080" => Some(Quality::P1080),
        "720" => Some(Quality::P720),
        "480" => Some(Quality::P480),
        "audio" => Some(Quality::AudioBest),
        "mp3" => Some(Quality::AudioMp3),
        _ => None,
    }
}

/// Startet den Server in einem Hintergrund-Thread.
pub fn start(tx: Sender<Request>) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", PORT))?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            std::thread::spawn(move || handle(stream, tx));
        }
    });
    Ok(())
}

fn handle(mut stream: TcpStream, tx: Sender<Request>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some(raw) = read_request(&mut stream) else { return };
    let (status, body, request) = respond(&raw);
    if let Some(r) = request {
        let _ = tx.send(r);
    }
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        _ => "Not Found",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn read_request(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEADER {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_lowercase();
    let len: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return None;
    }
    while buf.len() < header_end + len {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8(buf).ok()
}

fn json(ok: bool, msg: &str) -> String {
    serde_json::json!({ "ok": ok, "app": "hyperbolic", "version": env!("CARGO_PKG_VERSION"), "message": msg }).to_string()
}

/// Reine Logik: rohe HTTP-Anfrage -> (Status, Antwort, evtl. Download-Auftrag)
pub fn respond(raw: &str) -> (u16, String, Option<Request>) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let header = |name: &str| {
        head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };

    let host_ok = header("host").is_some_and(|h| h == format!("127.0.0.1:{PORT}") || h == format!("localhost:{PORT}"));
    let origin_ok = header("origin")
        .is_none_or(|o| o.starts_with("moz-extension://") || o.starts_with("chrome-extension://"));
    let marker_ok = header("x-hyperbolic").as_deref() == Some("1");
    if !(host_ok && origin_ok && marker_ok) || method == "OPTIONS" {
        return (403, json(false, "forbidden"), None);
    }

    match (method, path) {
        ("GET", "/ping") => (200, json(true, "pong"), None),
        ("POST", "/show") => {
            let token = serde_json::from_str::<serde_json::Value>(body).ok().and_then(|v| Some(v.get("token")?.as_str()?.to_string()));
            (200, json(true, "ok"), Some(Request { url: String::new(), quality: None, subscribe: false, token }))
        }
        ("POST", "/download" | "/subscribe") => {
            #[derive(serde::Deserialize)]
            struct Body {
                url: String,
                #[serde(default)]
                quality: String,
            }
            let Ok(b) = serde_json::from_str::<Body>(body) else {
                return (400, json(false, "ungültiges JSON"), None);
            };
            let url = b.url.trim().to_string();
            if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(char::is_whitespace) {
                return (400, json(false, "ungültiger Link"), None);
            }
            let subscribe = path == "/subscribe";
            let req = Request { url, quality: quality_from_key(&b.quality), subscribe, token: None };
            (200, json(true, if subscribe { "Kanal wird abonniert" } else { "Download gestartet" }), Some(req))
        }
        _ => (404, json(false, "not found"), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, headers: &[&str], body: &str) -> String {
        let mut s = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\n");
        for h in headers {
            s += h;
            s += "\r\n";
        }
        s + "\r\n" + body
    }

    #[test]
    fn extension_can_send() {
        let r = req(
            "POST",
            "/download",
            &["X-Hyperbolic: 1", "Origin: moz-extension://abc", "Content-Type: application/json"],
            r#"{"url":"https://www.youtube.com/watch?v=x","quality":"mp3"}"#,
        );
        let (status, _, request) = respond(&r);
        assert_eq!(status, 200);
        assert_eq!(request, Some(Request { url: "https://www.youtube.com/watch?v=x".into(), quality: Some(Quality::AudioMp3), subscribe: false, token: None }));
        let (status, _, request) = respond(&req("POST", "/download", &["X-Hyperbolic: 1"], r#"{"url":"https://y/x"}"#));
        assert_eq!((status, request.unwrap().quality), (200, None));
        let (status, _, request) = respond(&req("POST", "/subscribe", &["X-Hyperbolic: 1"], r#"{"url":"https://www.youtube.com/@x"}"#));
        assert_eq!((status, request.unwrap().subscribe), (200, true));
        let (status, _, request) = respond(&req("POST", "/show", &["X-Hyperbolic: 1"], ""));
        assert_eq!((status, request.unwrap().url.as_str()), (200, ""));
        let (_, _, request) = respond(&req("POST", "/show", &["X-Hyperbolic: 1"], r#"{"token":"kwin-1"}"#));
        assert_eq!(request.unwrap().token.as_deref(), Some("kwin-1"));
    }

    #[test]
    fn websites_are_blocked() {
        let body = r#"{"url":"https://www.youtube.com/watch?v=x"}"#;
        // Webseite (Origin http/https)
        assert_eq!(respond(&req("POST", "/download", &["X-Hyperbolic: 1", "Origin: https://evil.example"], body)).0, 403);
        // Ohne Pflicht-Header (z. B. einfaches Formular)
        assert_eq!(respond(&req("POST", "/download", &[], body)).0, 403);
        // DNS-Rebinding: falscher Host
        let rebinding = format!("POST /download HTTP/1.1\r\nHost: evil.example:{PORT}\r\nX-Hyperbolic: 1\r\n\r\n{body}");
        assert_eq!(respond(&rebinding).0, 403);
        assert_eq!(respond(&req("POST", "/show", &["X-Hyperbolic: 1", "Origin: https://evil.example"], "")).0, 403);
        // CORS-Preflight nie erlauben
        assert_eq!(respond(&req("OPTIONS", "/download", &["X-Hyperbolic: 1"], "")).0, 403);
    }

    #[test]
    fn bad_input() {
        assert_eq!(respond(&req("POST", "/download", &["X-Hyperbolic: 1"], r#"{"url":"file:///etc/passwd"}"#)).0, 400);
        assert_eq!(respond(&req("POST", "/download", &["X-Hyperbolic: 1"], "kein json")).0, 400);
        assert_eq!(respond(&req("GET", "/ping", &["X-Hyperbolic: 1"], "")).0, 200);
    }
}
