//! Sync-Server für Hyperbolic: ein Programm, eine SQLite-Datei, eine Webseite.
//! Schnittstelle: siehe PROTOKOLL.md.

mod db;
mod overview;

use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tiny_http::{Header, Method, Request, Response, Server};

const PAGE: &str = include_str!("page.html");
const MAX_BODY: u64 = 32 << 20;
const THREADS: usize = 4;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn port() -> u16 {
    std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080)
}

/// Als PID 1 im Container gibt es sonst keine Reaktion auf "docker stop". SQLite (WAL) verträgt das jederzeit.
extern "C" fn stop(_: libc::c_int) {
    unsafe { libc::_exit(0) }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--health") {
        std::process::exit(if healthy() { 0 } else { 1 });
    }
    unsafe {
        libc::signal(libc::SIGTERM, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let dir = PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| "data".into()));
    let fail = |what: &str, e: &dyn std::fmt::Display| -> ! {
        eprintln!("{what}: {e}");
        std::process::exit(1)
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fail(&format!("Ordner {} nicht nutzbar", dir.display()), &e);
    }
    let db = db::Db::open(&dir.join("sync.db")).unwrap_or_else(|e| fail(&format!("Datenbank in {} nicht nutzbar (Schreibrechte?)", dir.display()), &e));
    let token = match std::env::var("SYNC_KEY").ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        Some(k) if k.len() < 12 => fail("SYNC_KEY", &"mindestens 12 Zeichen"),
        // Er reist in einem HTTP-Header; dort sind Umlaute und Leerzeichen nicht erlaubt
        Some(k) if !k.bytes().all(|b| b.is_ascii_graphic()) => fail("SYNC_KEY", &"nur Buchstaben ohne Umlaute, Ziffern und Satzzeichen, keine Leerzeichen"),
        Some(k) => k,
        None => {
            let k = db.own_key().unwrap_or_else(|e| fail("Schlüssel", &e));
            println!("Zugangsschlüssel: {k}");
            k
        }
    };
    let server = Arc::new(Server::http(("0.0.0.0", port())).unwrap_or_else(|e| fail("Port nicht nutzbar", &e)));
    println!("Hyperbolic Sync {} auf Port {}", env!("CARGO_PKG_VERSION"), port());
    let app = Arc::new(App { db: Mutex::new(db), token });
    let threads: Vec<_> = (0..THREADS)
        .map(|_| {
            let (server, app) = (server.clone(), app.clone());
            std::thread::spawn(move || {
                while let Ok(req) = server.recv() {
                    app.handle(req);
                }
            })
        })
        .collect();
    for t in threads {
        let _ = t.join();
    }
}

fn healthy() -> bool {
    use std::io::Write;
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port()).into(), Duration::from_secs(2)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0; 12];
    s.write_all(b"GET /api/ping HTTP/1.0\r\n\r\n").is_ok() && s.read_exact(&mut buf).is_ok() && buf.ends_with(b"200")
}

struct App {
    db: Mutex<db::Db>,
    token: String,
}

#[derive(Deserialize)]
pub struct SyncRequest {
    /// Zufällige, gleichbleibende Kennung des Geräts
    device: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    app: String,
    /// `seq` der letzten Antwort, 0 = alles
    #[serde(default)]
    since: i64,
    #[serde(default)]
    changes: Vec<Change>,
}

#[derive(Deserialize)]
pub struct Change {
    kind: String,
    key: String,
    /// Unix-Zeit der Änderung in Millisekunden
    updated: i64,
    /// null = gelöscht
    data: Value,
}

impl App {
    fn handle(&self, mut req: Request) {
        let (path, query) = req.url().split_once('?').map_or((req.url().to_string(), String::new()), |(p, q)| (p.into(), q.to_string()));
        let (status, body) = match (req.method(), path.as_str()) {
            (Method::Get, "/") => return page(req),
            (Method::Get, "/api/ping") => (200, json!({ "app": "hyperbolic-sync", "version": env!("CARGO_PKG_VERSION") })),
            (_, p) if !p.starts_with("/api/") => (404, json!({ "error": "Nicht gefunden" })),
            _ if !self.allowed(&req) => {
                // Bremst Ausprobieren
                std::thread::sleep(Duration::from_millis(500));
                (401, json!({ "error": "Zugangsschlüssel falsch" }))
            }
            (Method::Post, "/api/sync") => self.sync(&mut req),
            (Method::Get, "/api/overview") => {
                let tz = query.strip_prefix("tz=").and_then(|v| v.parse().ok()).unwrap_or(0);
                result(overview::build(&self.db.lock().unwrap(), tz, now_ms()))
            }
            (Method::Get, "/api/export") => result(self.db.lock().unwrap().since(0, i64::MAX).map(|(records, _)| json!({ "app": "hyperbolic-sync", "format": 1, "records": records }))),
            _ => (404, json!({ "error": "Nicht gefunden" })),
        };
        let res = Response::from_string(body.to_string()).with_status_code(status).with_header(header("Content-Type", "application/json")).with_header(header("Cache-Control", "no-store"));
        let _ = req.respond(res);
    }

    fn allowed(&self, req: &Request) -> bool {
        let given = req.headers().iter().find(|h| h.field.equiv("Authorization")).and_then(|h| h.value.as_str().strip_prefix("Bearer ")).unwrap_or_default();
        // Vergleich in gleichbleibender Zeit
        given.len() == self.token.len() && given.bytes().zip(self.token.bytes()).fold(0, |a, (x, y)| a | (x ^ y)) == 0
    }

    fn sync(&self, req: &mut Request) -> (u16, Value) {
        let mut body = vec![];
        if req.as_reader().take(MAX_BODY + 1).read_to_end(&mut body).is_err() {
            return (400, json!({ "error": "Anfrage unvollständig" }));
        }
        if body.len() as u64 > MAX_BODY {
            return (413, json!({ "error": "Anfrage zu groß" }));
        }
        let r: SyncRequest = match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => return (400, json!({ "error": format!("Anfrage nicht verstanden: {e}") })),
        };
        if r.device.is_empty() || r.device.len() > 64 || r.changes.iter().any(|c| c.key.is_empty() || c.key.len() > 2048 || c.kind.len() > 32) {
            return (400, json!({ "error": "Gerät oder Schlüssel ungültig" }));
        }
        result(self.db.lock().unwrap().sync(&r, now_ms()))
    }
}

fn result(r: rusqlite::Result<Value>) -> (u16, Value) {
    r.map_or_else(
        |e| {
            eprintln!("Datenbank: {e}");
            (500, json!({ "error": "Datenbankfehler, siehe Server-Protokoll" }))
        },
        |v| (200, v),
    )
}

fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k, v).unwrap()
}

fn page(req: Request) {
    let res = Response::from_string(PAGE)
        .with_header(header("Content-Type", "text/html; charset=utf-8"))
        .with_header(header("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"))
        .with_header(header("X-Content-Type-Options", "nosniff"))
        .with_header(header("Referrer-Policy", "no-referrer"));
    let _ = req.respond(res);
}
