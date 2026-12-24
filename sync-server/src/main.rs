//! Sync-Server für Hyperbolic: ein Programm, eine SQLite-Datei, zwei Ports.
//! Der Sync-Port darf (hinter einem Reverse-Proxy mit HTTPS) ins Internet, die Webseite bleibt intern.
//! Schnittstelle: siehe PROTOKOLL.md.

mod app;
mod db;
mod http;
mod overview;

use app::{App, Side};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn port(name: &str, default: u16) -> u16 {
    match std::env::var(name).ok().filter(|p| !p.is_empty()) {
        None => default,
        Some(p) => p.parse().unwrap_or_else(|_| fail(name, &"keine gültige Portnummer")),
    }
}

fn fail(what: &str, e: &dyn std::fmt::Display) -> ! {
    eprintln!("{what}: {e}");
    std::process::exit(1)
}

/// Wert aus `NAME` oder aus der Datei in `NAME_FILE` (Docker Secrets)
fn secret(name: &str) -> Option<String> {
    let file = format!("{name}_FILE");
    let v = match std::env::var(&file).ok().filter(|f| !f.is_empty()) {
        Some(f) => Some(std::fs::read_to_string(&f).unwrap_or_else(|e| fail(&file, &e))),
        None => std::env::var(name).ok(),
    };
    v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Als PID 1 im Container gibt es sonst keine Reaktion auf "docker stop". SQLite (WAL) verträgt das jederzeit.
extern "C" fn stop(_: libc::c_int) {
    unsafe { libc::_exit(0) }
}

fn main() {
    let command = std::env::args().nth(1).unwrap_or_default();
    let (sync_port, web_port) = (port("PORT", 8080), port("WEB_PORT", 8081));
    if command == "--health" {
        std::process::exit(if healthy(web_port) { 0 } else { 1 });
    }
    if sync_port == web_port {
        fail("WEB_PORT", &"muss sich von PORT unterscheiden");
    }
    unsafe {
        libc::umask(0o077); // Datenbank nur für den eigenen Benutzer lesbar
        libc::signal(libc::SIGTERM, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
    let silent = match std::env::var("SILENT").unwrap_or_default().trim().to_lowercase().as_str() {
        "" | "0" | "false" | "no" | "nein" => false,
        "1" | "true" | "yes" | "ja" => true,
        v => fail("SILENT", &format!("{v} ist unbekannt, möglich sind true und false")),
    };
    let url = |name: &str| std::env::var(name).ok().map(|u| u.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
    let (sync_url, web_url) = (url("SYNC_URL"), url("WEB_URL"));
    for (name, u) in [("SYNC_URL", &sync_url), ("WEB_URL", &web_url)] {
        if u.as_ref().is_some_and(|u| !u.starts_with("http://") && !u.starts_with("https://")) {
            fail(name, &"muss mit http:// oder https:// beginnen");
        }
    }
    let dir = PathBuf::from(std::env::var("DATA_DIR").unwrap_or_else(|_| "data".into()));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        fail(&format!("Ordner {} nicht nutzbar", dir.display()), &e);
    }
    if command == "--restore" {
        let new = dir.join("eingespielt.tmp");
        let copied = std::fs::File::create(&new).and_then(|mut f| std::io::copy(&mut std::io::stdin(), &mut f).and_then(|_| f.sync_all()));
        let done = copied.map_err(|e| e.to_string()).and_then(|_| db::Db::restore(&dir, &new));
        let _ = std::fs::remove_file(&new);
        return match done {
            Ok(r) => {
                println!("Wiederhergestellt: {} Einträge.", r.records);
                if let Some(b) = r.before {
                    println!("Der bisherige Stand liegt daneben: {}", b.display());
                }
                println!("Zugangsschlüssel und Passwort gelten jetzt wie in der Sicherung.");
                println!("Gültige Geräteschlüssel: {}. Fremde oder verlorene auf der Webseite löschen.", if r.keys.is_empty() { "keine".into() } else { r.keys.join(", ") });
            }
            Err(e) => fail("--restore", &e),
        };
    }
    let db = db::Db::open(&dir.join("sync.db")).unwrap_or_else(|e| fail(&format!("Datenbank in {} nicht nutzbar (Schreibrechte?)", dir.display()), &e));
    let or_fail = |r: rusqlite::Result<String>| r.unwrap_or_else(|e| fail("Datenbank", &e));

    let fixed_key = secret("SYNC_KEY");
    match &fixed_key {
        Some(k) if k.len() < 12 => fail("SYNC_KEY", &"mindestens 12 Zeichen"),
        // Er reist in einem HTTP-Header; dort sind Umlaute und Leerzeichen nicht erlaubt
        Some(k) if !k.bytes().all(|b| b.is_ascii_graphic()) => fail("SYNC_KEY", &"nur Buchstaben ohne Umlaute, Ziffern und Satzzeichen, keine Leerzeichen"),
        // Gegen Erraten hilft nur Länge, ein Proxy lässt alle Angreifer wie eine Adresse aussehen
        Some(k) if k.len() < 20 && (silent || sync_url.is_some()) => fail("SYNC_KEY", &"für den Zugriff von außen (SILENT oder SYNC_URL) mindestens 20 zufällige Zeichen, oder weglassen und erzeugen lassen"),
        Some(k) if k.len() < 20 => eprintln!("Hinweis: SYNC_KEY hat weniger als 20 Zeichen. Nur im Heimnetz oder per VPN benutzen."),
        _ => {}
    }
    let fixed_password = secret("ADMIN_PASSWORD");
    if fixed_password.as_ref().is_some_and(|p| p.chars().count() < 10) {
        fail("ADMIN_PASSWORD", &"mindestens 10 Zeichen");
    }
    match command.as_str() {
        "" => {}
        "--backup" => {
            let copy = dir.join("sicherung.tmp");
            let _ = std::fs::remove_file(&copy);
            let done = db.backup(&copy).map_err(|e| e.to_string()).and_then(|()| std::fs::File::open(&copy).and_then(|mut f| std::io::copy(&mut f, &mut std::io::stdout())).map_err(|e| e.to_string()));
            let _ = std::fs::remove_file(&copy);
            return done.map_or_else(|e| fail("--backup", &e), drop);
        }
        "--key" => return println!("{}", fixed_key.unwrap_or_else(|| or_fail(db.own("key")))),
        "--new-password" if fixed_password.is_some() => fail("--new-password", &"Das Passwort ist über ADMIN_PASSWORD vorgegeben"),
        "--new-password" => return println!("Neues Passwort für die Webseite: {}", or_fail(db.renew("password"))),
        c => fail(c, &"unbekannt. Es gibt --key, --new-password, --backup, --restore und --health"),
    }
    // Nur beim Erzeugen zeigen, nicht bei jedem Start
    if fixed_password.is_none() && !db.has("password").unwrap_or_else(|e| fail("Datenbank", &e)) {
        println!("Passwort für die Webseite: {}", or_fail(db.renew("password")));
        println!("Es wird nur jetzt angezeigt. Ein neues gibt es mit --new-password.");
    }
    let key = fixed_key.clone().unwrap_or_else(|| or_fail(db.own("key")));
    let web = web_url.unwrap_or_else(|| format!(":{web_port}"));
    let app = Arc::new(App::new(db, key, fixed_key.is_some(), fixed_password, sync_url.unwrap_or_else(|| format!(":{sync_port}")), web));

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).max_blocking_threads(8).enable_all().build().unwrap_or_else(|e| fail("Start", &e));
    rt.block_on(async {
        let bind = async |p: u16| tokio::net::TcpListener::bind(("0.0.0.0", p)).await.unwrap_or_else(|e| fail(&format!("Port {p} nicht nutzbar"), &e));
        let (sync, web) = (bind(sync_port).await, bind(web_port).await);
        println!("Hyperbolic Sync {} · Abgleich auf Port {sync_port}, Webseite auf Port {web_port}", env!("CARGO_PKG_VERSION"));
        if silent {
            println!("Stiller Betrieb: Der Sync-Port antwortet nur auf den richtigen Schlüssel");
        }
        tokio::spawn(http::serve(web, app.clone(), Side::Web, false));
        http::serve(sync, app, Side::Sync, silent).await
    })
}

fn healthy(port: u16) -> bool {
    use std::io::{Read, Write};
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0; 12];
    s.write_all(b"GET /api/ping HTTP/1.0\r\n\r\n").is_ok() && s.read_exact(&mut buf).is_ok() && buf.ends_with(b"200")
}
