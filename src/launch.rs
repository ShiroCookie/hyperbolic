//! Start per Link (`hyperbolic://download?url=…`) und Desktop-Integration.

use crate::server::PORT;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub const SCHEME: &str = "hyperbolic";
/// Wayland-App-ID des Fensters. Die .desktop-Datei MUSS genauso heißen, sonst findet
/// die Taskleiste (KDE, GNOME, …) kein Icon und zeigt das Wayland-Standardsymbol.
pub const APP_ID: &str = "io.github.hyperbolic";
const DESKTOP_FILE: &str = "io.github.hyperbolic.desktop";
/// Name aus Version 0.1.x – wird aufgeräumt, wenn wir ihn selbst angelegt hatten
const LEGACY_DESKTOP_FILE: &str = "hyperbolic.desktop";
const MANAGED_MARKER: &str = "X-Hyperbolic-Managed=true";
const ICON_SVG: &str = include_str!("../packaging/hyperbolic.svg");
pub const ICON_PNG: &[u8] = include_bytes!("../packaging/io.github.hyperbolic.png");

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

#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub url: String,
    /// `hyperbolic://subscribe?url=…`: Kanal abonnieren statt laden
    pub subscribe: bool,
}

/// Links aus den Startargumenten: `hyperbolic://download?url=…`, `hyperbolic://subscribe?url=…`
/// oder direkte http(s)-Links.
pub fn urls_from_args(args: impl IntoIterator<Item = String>) -> Vec<Link> {
    args.into_iter()
        .filter_map(|arg| {
            if let Some(rest) = arg.strip_prefix(&format!("{SCHEME}://")) {
                let query = rest.split_once('?')?.1;
                let url = query.split('&').find_map(|kv| kv.strip_prefix("url="))?;
                Some(Link { url: percent_decode(url), subscribe: rest.starts_with("subscribe") })
            } else {
                Some(Link { url: arg, subscribe: false })
            }
        })
        .filter(|l| is_web_url(&l.url))
        .collect()
}

/// Gibt Links an eine bereits laufende Hyperbolic-Instanz weiter.
/// `true`, wenn eine Instanz läuft und alle Links angenommen hat.
pub fn forward_to_running(links: &[Link]) -> bool {
    links.iter().all(|l| post(if l.subscribe { "/subscribe" } else { "/download" }, &serde_json::json!({ "url": l.url }).to_string()))
}

/// Holt das Fenster einer laufenden Instanz nach vorn (auch aus dem Tray).
pub fn show_running() -> bool {
    post("/show", &serde_json::json!({ "token": crate::activation::startup_token() }).to_string())
}

fn post(path: &str, body: &str) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], PORT).into(), Duration::from_secs(1)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nX-Hyperbolic: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut resp = String::new();
    s.write_all(req.as_bytes()).is_ok() && s.read_to_string(&mut resp).is_ok() && resp.starts_with("HTTP/1.1 200")
}

// -------------------------------------------------- Desktop-Integration ----

/// Pfad, unter dem Hyperbolic gestartet werden soll. Nur beim AppImage
/// (sonst würde z. B. `cargo run` einen Eintrag auf target/debug anlegen).
fn launcher_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())
}

/// Die gestartete AppImage-Datei: wird sie durch ein Update ersetzt, läuft noch die alte Version
pub struct AppFile {
    path: PathBuf,
    started_as: FileId,
    last: FileId,
}

/// Inode, Größe und Änderungszeit
type FileId = (u64, u64, i64);

fn file_id(p: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().filter(|m| m.is_file() && m.mode() & 0o111 != 0).map(|m| (m.ino(), m.len(), m.mtime()))
}

impl AppFile {
    pub fn current() -> Option<Self> {
        Self::at(launcher_path()?)
    }

    fn at(path: PathBuf) -> Option<Self> {
        let id = file_id(&path)?;
        Some(Self { path, started_as: id, last: id })
    }

    /// `true`, wenn eine andere Datei fertig dort liegt (zweimal gleich gesehen, also nicht mehr im Kopieren)
    pub fn replaced(&mut self) -> bool {
        let Some(id) = file_id(&self.path) else { return false };
        let stable = id == self.last;
        self.last = id;
        stable && id != self.started_as
    }

    /// Startet die neue Version, sobald dieser Prozess beendet ist
    pub fn start_after_exit(&self) -> std::io::Result<()> {
        use std::os::unix::process::CommandExt;
        const WAIT: &str = r#"i=0; while kill -0 "$1" 2>/dev/null && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done; exec "$2""#;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", WAIT, "sh", &std::process::id().to_string()]).arg(&self.path);
        // Gehören zur alten Version bzw. sind verbraucht
        for var in ["APPDIR", "APPIMAGE", "ARGV0", "OWD", "XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"] {
            cmd.env_remove(var);
        }
        cmd.process_group(0).spawn().map(drop)
    }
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

/// `hidden`: nicht im Startmenü zeigen, weil schon ein anderes Tool (Gear Lever,
/// AppImageLauncher, …) einen Eintrag angelegt hat. Für Taskleisten-Icon und
/// hyperbolic://-Links wird die Datei trotzdem gebraucht.
pub fn desktop_entry(exec: &Path, hidden: bool) -> String {
    format!(
        "[Desktop Entry]
Type=Application
Name=Hyperbolic
GenericName=Video-Downloader
Comment=Videos mit yt-dlp in bester Qualität herunterladen
Exec={} %u
Icon={APP_ID}
Terminal=false
Categories=AudioVideo;Network;
Keywords=youtube;yt-dlp;download;video;sponsorblock;
MimeType=x-scheme-handler/{SCHEME};
StartupWMClass={APP_ID}
{}{MANAGED_MARKER}
",
        desktop_quote(exec),
        if hidden { "NoDisplay=true\n" } else { "" }
    )
}

/// Von uns (Version 0.1.x) angelegt? Erkennbar am kleinen `%u` + Schema-Handler;
/// eingebettete/von Tools kopierte Einträge nutzen `%U`.
fn is_our_legacy_entry(content: &str) -> bool {
    content.contains(MANAGED_MARKER)
        || (content.contains("\" %u\n") && content.contains(&format!("MimeType=x-scheme-handler/{SCHEME};")))
}

/// Hat schon ein anderes Programm einen sichtbaren Startmenü-Eintrag für dieses AppImage angelegt?
fn other_visible_entry(apps: &Path, exec: &Path) -> bool {
    let exec = exec.to_string_lossy();
    let Ok(dir) = std::fs::read_dir(apps) else { return false };
    dir.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".desktop") || name == DESKTOP_FILE {
            return false;
        }
        let Ok(c) = std::fs::read_to_string(e.path()) else { return false };
        !is_our_legacy_entry(&c)
            && !c.lines().any(|l| l.trim() == "NoDisplay=true" || l.trim() == "Hidden=true")
            && c.lines().any(|l| l.starts_with("Exec=") && l.contains(exec.as_ref()))
    })
}

fn write_if_changed(path: &Path, content: impl AsRef<[u8]>) -> std::io::Result<bool> {
    let content = content.as_ref();
    if std::fs::read(path).is_ok_and(|old| old == content) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, content)?;
    Ok(true)
}

fn mimeapps_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("mimeapps.list"))
}

fn scheme_key() -> String {
    format!("x-scheme-handler/{SCHEME}")
}

/// Liest den Standard-Handler aus `[Default Applications]` (Format der XDG-Spezifikation).
fn default_handler_in(content: &str) -> Option<String> {
    let key = scheme_key();
    let mut in_defaults = false;
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_defaults = line == "[Default Applications]";
        } else if in_defaults && let Some((k, v)) = line.split_once('=') {
            if k.trim() == key {
                return v.split(';').next().map(|s| s.trim().to_string());
            }
        }
    }
    None
}

/// Setzt den Standard-Handler in `[Default Applications]`, alles andere bleibt unverändert.
fn set_default_handler_in(content: &str) -> String {
    let key = scheme_key();
    let entry = format!("{key}={DESKTOP_FILE}");
    let mut out = Vec::new();
    let (mut in_defaults, mut seen_section, mut written) = (false, false, false);
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if in_defaults && !written {
                out.push(entry.clone());
                written = true;
            }
            in_defaults = t == "[Default Applications]";
            seen_section |= in_defaults;
        } else if in_defaults && t.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if !written {
                out.push(entry.clone());
                written = true;
            }
            continue;
        }
        out.push(line.to_string());
    }
    if !written {
        if !seen_section {
            if out.last().is_some_and(|l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.push("[Default Applications]".into());
        }
        out.push(entry);
    }
    out.join("\n") + "\n"
}

/// Hinweis: `xdg-mime query` taugt hier nicht – es hält Exec-Pfade mit Leerzeichen
/// fälschlich für ungültig. GIO (Firefox), KDE und GNOME lesen mimeapps.list direkt.
fn is_default_handler(mimeapps: &Path) -> bool {
    std::fs::read_to_string(mimeapps)
        .ok()
        .and_then(|c| default_handler_in(&c))
        .is_some_and(|h| h == DESKTOP_FILE)
}

fn register_default_handler(mimeapps: &Path) -> std::io::Result<()> {
    let old = std::fs::read_to_string(mimeapps).unwrap_or_default();
    write_if_changed(mimeapps, set_default_handler_in(&old)).map(|_| ())
}

#[derive(Debug, Clone, PartialEq)]
pub enum Integration {
    /// Startmenü-Eintrag und hyperbolic://-Links eingerichtet
    Active,
    /// Nicht im AppImage gestartet – nichts geändert
    NotAppImage,
    Failed(String),
}

/// Legt den Desktop-Eintrag + Icons an und registriert hyperbolic:// (nur AppImage).
pub fn install_desktop_integration() -> Integration {
    let Some(exec) = launcher_path() else { return Integration::NotAppImage };
    let (Some(data), Some(mimeapps)) = (dirs::data_dir(), mimeapps_path()) else {
        return Integration::Failed("kein Daten-/Konfigurationsordner".into());
    };
    install_into(&data, &mimeapps, &exec)
}

fn install_into(data: &Path, mimeapps: &Path, exec: &Path) -> Integration {
    let apps = data.join("applications");
    let icons = data.join("icons/hicolor");
    let result = (|| -> std::io::Result<bool> {
        let mut changed = false;
        let legacy = apps.join(LEGACY_DESKTOP_FILE);
        if std::fs::read_to_string(&legacy).is_ok_and(|c| is_our_legacy_entry(&c)) {
            std::fs::remove_file(&legacy)?;
            changed = true;
        }
        let hidden = other_visible_entry(&apps, exec);
        changed |= write_if_changed(&apps.join(DESKTOP_FILE), desktop_entry(exec, hidden))?;
        changed |= write_if_changed(&icons.join(format!("scalable/apps/{APP_ID}.svg")), ICON_SVG)?;
        changed |= write_if_changed(&icons.join(format!("256x256/apps/{APP_ID}.png")), ICON_PNG)?;
        Ok(changed)
    })();
    match result {
        Err(e) => Integration::Failed(e.to_string()),
        Ok(changed) => {
            if changed {
                let _ = Command::new("update-desktop-database").arg("-q").arg(&apps).status();
                // Icon-Cache auffrischen, falls vorhanden (sonst ignoriert)
                let _ = Command::new("gtk-update-icon-cache").args(["-q", "-t", "-f"]).arg(&icons).status();
            }
            if !is_default_handler(mimeapps)
                && let Err(e) = register_default_handler(mimeapps)
            {
                return Integration::Failed(format!("mimeapps.list nicht schreibbar: {e}"));
            }
            if is_default_handler(mimeapps) {
                Integration::Active
            } else {
                Integration::Failed("hyperbolic:// konnte nicht registriert werden".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        urls_from_args(a.iter().map(|s| s.to_string())).into_iter().map(|l| l.url).collect()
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
        let sub = urls_from_args(["hyperbolic://subscribe?url=https%3A%2F%2Fwww.youtube.com%2F%40x".to_string()]);
        assert_eq!(sub, [Link { url: "https://www.youtube.com/@x".into(), subscribe: true }]);
    }

    #[test]
    fn replaced_appimage_is_noticed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hyp-appfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (p, new) = (dir.join("H.AppImage"), dir.join("neu"));
        let put = |p: &Path, s: &str| {
            std::fs::write(p, s).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        put(&p, "alt");
        let mut f = AppFile::at(p.clone()).unwrap();
        assert!(!f.replaced() && !f.replaced());
        put(&new, "neue version");
        std::fs::rename(&new, &p).unwrap();
        assert!(!f.replaced(), "erst beim zweiten Blick");
        assert!(f.replaced());
        std::fs::remove_file(&p).unwrap();
        assert!(!f.replaced(), "gerade weg");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn desktop_exec_is_quoted() {
        let e = desktop_entry(Path::new("/home/u/Apps/Hyper $bolic \"x\".AppImage"), false);
        assert!(e.contains(r#"Exec="/home/u/Apps/Hyper \$bolic \"x\".AppImage" %u"#));
        assert!(e.contains("MimeType=x-scheme-handler/hyperbolic;"));
        assert!(e.contains("Icon=io.github.hyperbolic\n"));
        assert!(e.contains("StartupWMClass=io.github.hyperbolic\n"));
        assert!(!e.contains("NoDisplay"));
        assert!(desktop_entry(Path::new("/a"), true).contains("NoDisplay=true\n"));
    }

    #[test]
    fn mimeapps_editing() {
        // Leere Datei
        let c = set_default_handler_in("");
        assert_eq!(c, "[Default Applications]\nx-scheme-handler/hyperbolic=io.github.hyperbolic.desktop\n");
        assert_eq!(default_handler_in(&c).as_deref(), Some(DESKTOP_FILE));
        // Bestehende Datei: anderer Handler wird ersetzt, Rest bleibt, andere Sektionen unberührt
        let old = "[Added Associations]\nx-scheme-handler/hyperbolic=gearlever.desktop;\n\n[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/hyperbolic=gearlever.desktop\n\n[Removed Associations]\n";
        let c = set_default_handler_in(old);
        assert_eq!(default_handler_in(old).as_deref(), Some("gearlever.desktop"));
        assert_eq!(default_handler_in(&c).as_deref(), Some(DESKTOP_FILE));
        assert!(c.contains("text/html=firefox.desktop"));
        assert!(c.contains("[Added Associations]\nx-scheme-handler/hyperbolic=gearlever.desktop;"));
        assert!(c.contains("[Removed Associations]"));
        assert_eq!(c.matches("x-scheme-handler/hyperbolic=").count(), 2);
        // Sektion ohne unseren Schlüssel, gefolgt von weiterer Sektion
        let c = set_default_handler_in("[Default Applications]\ntext/html=firefox.desktop\n[Other]\na=b\n");
        assert!(c.starts_with("[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/hyperbolic=io.github.hyperbolic.desktop\n[Other]"));
    }

    #[test]
    fn integration_files_and_cleanup() {
        let tmp = std::env::temp_dir().join(format!("hyp-int-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let apps = tmp.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        let exec = Path::new("/opt/apps/Hyperbolic.AppImage");
        // Alter, von uns angelegter Eintrag -> wird entfernt
        std::fs::write(apps.join(LEGACY_DESKTOP_FILE), desktop_entry(exec, false).replace(MANAGED_MARKER, "")).unwrap();
        install_into(&tmp, &tmp.join("mimeapps.list"), exec);
        assert!(!apps.join(LEGACY_DESKTOP_FILE).exists());
        let ours = std::fs::read_to_string(apps.join(DESKTOP_FILE)).unwrap();
        assert!(!ours.contains("NoDisplay"));
        assert!(is_default_handler(&tmp.join("mimeapps.list")));
        assert!(tmp.join("icons/hicolor/256x256/apps/io.github.hyperbolic.png").is_file());
        assert!(tmp.join("icons/hicolor/scalable/apps/io.github.hyperbolic.svg").is_file());

        // Ein Paket-Tool hat einen eigenen Eintrag angelegt -> unserer wird unsichtbar, ihrer bleibt
        let tool = "[Desktop Entry]\nName=Hyperbolic\nExec=\"/opt/apps/Hyperbolic.AppImage\" %U\nIcon=gearlever_hyperbolic\nMimeType=x-scheme-handler/hyperbolic;\n";
        std::fs::write(apps.join("gearlever_hyperbolic_abc.desktop"), tool).unwrap();
        install_into(&tmp, &tmp.join("mimeapps.list"), exec);
        assert!(std::fs::read_to_string(apps.join(DESKTOP_FILE)).unwrap().contains("NoDisplay=true"));
        assert!(apps.join("gearlever_hyperbolic_abc.desktop").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
