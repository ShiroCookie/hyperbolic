//! Webplayer für Hyperbolic: löst YouTube-Videos mit yt-dlp auf, reicht die Streams an den Browser
//! durch und gleicht die Stelle mit dem Sync-Server ab. Speichert selbst nur gemerkte Anmeldungen.

mod feeds;
mod sync;
mod video;
mod web;

use std::sync::Arc;
use std::time::Duration;

fn fail(what: &str, e: &dyn std::fmt::Display) -> ! {
    eprintln!("{what}: {e}");
    std::process::exit(1)
}

/// Wert aus `NAME` oder aus der Datei in `NAME_FILE` (Docker Secrets)
fn setting(name: &str) -> Option<String> {
    let file = format!("{name}_FILE");
    let v = match std::env::var(&file).ok().filter(|f| !f.is_empty()) {
        Some(f) => Some(std::fs::read_to_string(&f).unwrap_or_else(|e| fail(&file, &e))),
        None => std::env::var(name).ok(),
    };
    v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Version und, im Image, der Stand des Quelltexts und von yt-dlp. Das Image wird auch ohne neue Version wöchentlich neu gebaut.
pub fn version() -> &'static str {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let build = std::env::var("BUILD").unwrap_or_default();
        let ytdlp = std::fs::read_to_string("/yt-dlp-version").map(|v| format!("yt-dlp {}", v.trim())).unwrap_or_default();
        let more = [build, ytdlp].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        if more.is_empty() { env!("CARGO_PKG_VERSION").into() } else { format!("{} ({more})", env!("CARGO_PKG_VERSION")) }
    })
}

/// Als PID 1 im Container gibt es sonst keine Reaktion auf "docker stop"
extern "C" fn stop(_: libc::c_int) {
    unsafe { libc::_exit(0) }
}

fn main() {
    let port: u16 = setting("PORT").map_or(8082, |p| p.parse().unwrap_or_else(|_| fail("PORT", &"keine gültige Portnummer")));
    if std::env::args().nth(1).as_deref() == Some("--health") {
        std::process::exit(if healthy(port) { 0 } else { 1 });
    }
    unsafe {
        // yt-dlp läuft als derselbe Benutzer: Es soll Passwort und Schlüssel nicht über /proc lesen können
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0 {
            fail("prctl", &std::io::Error::last_os_error());
        }
        libc::signal(libc::SIGTERM, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let password = match setting("PLAYER_PASSWORD") {
        Some(p) if p.chars().count() >= 10 => p,
        Some(_) => fail("PLAYER_PASSWORD", &"mindestens 10 Zeichen"),
        None => fail("PLAYER_PASSWORD", &"fehlt. Ohne Passwort könnte jeder über deinen Anschluss Videos laden"),
    };
    let account = match (setting("SYNC_URL"), setting("SYNC_KEY")) {
        (None, None) => None,
        (Some(u), Some(k)) if u.starts_with("http://") || u.starts_with("https://") => Some((u.trim_end_matches('/').to_string(), k)),
        (Some(_), Some(_)) => fail("SYNC_URL", &"muss mit http:// oder https:// beginnen"),
        _ => fail("SYNC_URL und SYNC_KEY", &"nur zusammen angeben, oder beide weglassen"),
    };
    let categories = setting("SPONSORBLOCK").unwrap_or_else(|| "sponsor,selfpromo,interaction".into());
    let categories: Vec<String> = categories.split(',').map(|c| c.trim().to_string()).filter(|c| !c.is_empty() && c != "off").collect();

    let proxies = setting("TRUSTED_PROXY").unwrap_or_default().split(',').map(str::trim).filter(|p| !p.is_empty())
        .map(|p| p.parse().unwrap_or_else(|_| fail("TRUSTED_PROXY", &format!("{p} ist keine IP-Adresse")))).collect();

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap_or_else(|e| fail("Start", &e));
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.unwrap_or_else(|e| fail(&format!("Port {port} nicht nutzbar"), &e));
        let sync = Arc::new(sync::Sync::new(account));
        let videos = Arc::new(video::Videos::new(categories));
        tokio::spawn(videos.clone().tidy());
        println!("Hyperbolic Player {} auf Port {port}, Abgleich {}", version(), if sync.enabled() { "an" } else { "aus" });
        tokio::spawn(sync.clone().run());
        web::serve(listener, Arc::new(web::App::new(password, setting("DATA_DIR").unwrap_or_else(|| "/data".into()).into(), proxies, videos, sync))).await
    })
}

fn healthy(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0; 12];
    s.write_all(b"GET /api/ping HTTP/1.0\r\n\r\n").is_ok() && s.read_exact(&mut buf).is_ok() && buf.ends_with(b"200")
}
