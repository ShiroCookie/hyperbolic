//! Start per Link (`hyperbolic://download?url=…`) und Desktop-Integration.

use crate::server::PORT;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const SCHEME: &str = "hyperbolic";
const DESKTOP_FILE: &str = "hyperbolic.desktop";
const ICON_SVG: &str = include_str!("../packaging/hyperbolic.svg");

// ------------------------------------------------------------ Argumente ----

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match (hex, b[i]) {
            (Some(v), _) => {
                out.push(v);
                i += 3;
                continue;
            }
            (None, b'+') => out.push(b' '),
            (None, c) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_web_url(s: &str) -> bool {
    (s.starts_with("https://") || s.starts_with("http://")) && !s.contains(char::is_whitespace)
}

/// Video-Links aus den Startargumenten: `hyperbolic://download?url=…` oder direkte http(s)-Links.
pub fn urls_from_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    args.into_iter()
        .filter_map(|arg| {
            if let Some(rest) = arg.strip_prefix(&format!("{SCHEME}://")) {
                let query = rest.split_once('?')?.1;
                let url = query.split('&').find_map(|kv| kv.strip_prefix("url="))?;
                Some(percent_decode(url))
            } else {
                Some(arg)
            }
        })
        .filter(|u| is_web_url(u))
        .collect()
}

/// Gibt Links an eine bereits laufende Hyperbolic-Instanz weiter.
/// `true`, wenn eine Instanz läuft und alle Links angenommen hat.
pub fn forward_to_running(urls: &[String]) -> bool {
    urls.iter().all(|url| {
        let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], PORT).into(), Duration::from_secs(1)) else {
            return false;
        };
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let body = serde_json::json!({ "url": url }).to_string();
        let req = format!(
            "POST /download HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nX-Hyperbolic: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut resp = String::new();
        s.write_all(req.as_bytes()).is_ok() && s.read_to_string(&mut resp).is_ok() && resp.starts_with("HTTP/1.1 200")
    })
}

// -------------------------------------------------- Desktop-Integration ----

/// Pfad, unter dem Hyperbolic gestartet werden soll. Nur beim AppImage
/// (sonst würde z. B. `cargo run` einen Eintrag auf target/debug anlegen).
fn launcher_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())
}

/// Pfad für das Exec-Feld einer .desktop-Datei quoten (Desktop Entry Spec).
fn desktop_quote(p: &Path) -> String {
    let mut s = String::from("\"");
    for c in p.to_string_lossy().chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('"');
    s
}

pub fn desktop_entry(exec: &Path) -> String {
    format!(
        "[Desktop Entry]
Type=Application
Name=Hyperbolic
GenericName=Video-Downloader
Comment=Videos mit yt-dlp in bester Qualität herunterladen
Exec={} %u
Icon=hyperbolic
Terminal=false
Categories=AudioVideo;Network;
Keywords=youtube;yt-dlp;download;video;sponsorblock;
MimeType=x-scheme-handler/{SCHEME};
StartupWMClass=io.github.hyperbolic
",
        desktop_quote(exec)
    )
}

fn write_if_changed(path: &Path, content: &str) -> std::io::Result<bool> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == content) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, content)?;
    Ok(true)
}

fn is_default_handler() -> bool {
    Command::new("xdg-mime")
        .args(["query", "default", &format!("x-scheme-handler/{SCHEME}")])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == DESKTOP_FILE)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Integration {
    /// Startmenü-Eintrag und hyperbolic://-Links eingerichtet
    Active,
    /// Nicht im AppImage gestartet – nichts geändert
    NotAppImage,
    Failed(String),
}

/// Legt Startmenü-Eintrag + Icon an und registriert hyperbolic:// (nur AppImage).
pub fn install_desktop_integration() -> Integration {
    let Some(exec) = launcher_path() else { return Integration::NotAppImage };
    let Some(data) = dirs::data_dir() else { return Integration::Failed("kein Datenordner".into()) };
    let desktop = data.join("applications").join(DESKTOP_FILE);
    let icon = data.join("icons/hicolor/scalable/apps/hyperbolic.svg");
    let result = (|| -> std::io::Result<bool> {
        let changed = write_if_changed(&desktop, &desktop_entry(&exec))?;
        write_if_changed(&icon, ICON_SVG)?;
        Ok(changed)
    })();
    match result {
        Err(e) => Integration::Failed(e.to_string()),
        Ok(changed) => {
            if changed {
                let _ = Command::new("update-desktop-database").arg("-q").arg(desktop.parent().unwrap()).status();
            }
            if changed || !is_default_handler() {
                let _ = Command::new("xdg-mime")
                    .args(["default", DESKTOP_FILE, &format!("x-scheme-handler/{SCHEME}")])
                    .status();
            }
            if is_default_handler() {
                Integration::Active
            } else {
                Integration::Failed("xdg-mime konnte hyperbolic:// nicht registrieren".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        urls_from_args(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn scheme_and_plain_links() {
        assert_eq!(
            args(&["hyperbolic://download?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DdQw4w9WgXcQ"]),
            ["https://www.youtube.com/watch?v=dQw4w9WgXcQ"]
        );
        assert_eq!(args(&["https://youtu.be/x", "--irgendwas"]), ["https://youtu.be/x"]);
        // Nur Web-Links werden angenommen
        assert!(args(&["hyperbolic://download?url=file%3A%2F%2F%2Fetc%2Fpasswd"]).is_empty());
        assert!(args(&["hyperbolic://download"]).is_empty());
        assert_eq!(percent_decode("a%2"), "a%2");
    }

    #[test]
    fn desktop_exec_is_quoted() {
        let e = desktop_entry(Path::new("/home/u/Apps/Hyper $bolic \"x\".AppImage"));
        assert!(e.contains(r#"Exec="/home/u/Apps/Hyper \$bolic \"x\".AppImage" %u"#));
        assert!(e.contains("MimeType=x-scheme-handler/hyperbolic;"));
    }
}
