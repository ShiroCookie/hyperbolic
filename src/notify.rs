//! Desktop-Benachrichtigungen (freedesktop, z. B. KDE Plasma) mit Knöpfen.

use crate::launch::APP_ID;
use notify_rust::{Hint, Notification, Timeout};
use std::path::{Path, PathBuf};
use std::process::Command;

fn open(path: &Path) {
    let _ = Command::new("xdg-open").arg(path).spawn();
}

fn base(summary: &str, body: &str) -> Notification {
    let mut n = Notification::new();
    n.appname("Hyperbolic")
        .summary(summary)
        .body(body)
        .icon(APP_ID)
        .hint(Hint::DesktopEntry(APP_ID.into()))
        .timeout(Timeout::Default);
    n
}

/// Einmaliger Hinweis beim ersten Schließen
pub fn in_tray() {
    let n = base("Hyperbolic läuft im Tray weiter", "Klick auf das Symbol öffnet das Fenster, Rechtsklick → Beenden. Abschaltbar in den Einstellungen.");
    std::thread::spawn(move || {
        let _ = n.show();
    });
}

pub fn message(text: &str) {
    let n = base("Hyperbolic", text);
    std::thread::spawn(move || {
        let _ = n.show();
    });
}

/// Download angehalten, bis wieder Platz ist
pub fn waiting_for_space(title: &str, warning: &str) {
    let n = base("Download wartet auf freien Platz", &format!("{title}\n{warning}"));
    std::thread::spawn(move || {
        let _ = n.show();
    });
}

/// Reicht der Platz voraussichtlich nicht?
pub fn low_space(title: &str, warning: &str) {
    let n = base("Speicherplatz wird knapp", &format!("{title}\n{warning}"));
    std::thread::spawn(move || {
        let _ = n.show();
    });
}

/// "Fertig" mit Abspielen (auch Klick auf die Meldung) und Ordner öffnen.
pub fn finished(title: &str, files: &[PathBuf], dir: &Path, play: Option<crate::player::Request>) {
    let file = files.first().cloned();
    let dir = file.as_ref().and_then(|f| f.parent().map(Path::to_path_buf)).unwrap_or_else(|| dir.to_path_buf());
    let body = match files.len() {
        0 | 1 => title.to_string(),
        n => format!("{title} ({n} Dateien)"),
    };
    let mut n = base("Download fertig", &body);
    if play.is_some() {
        // "default" = Klick auf die Meldung selbst
        n.action("default", "Abspielen").action("play", "Abspielen");
    }
    n.action("folder", "Im Ordner zeigen");
    // Warten auf einen Klick blockiert -> eigener Thread pro Meldung
    std::thread::spawn(move || {
        if let Ok(handle) = n.show() {
            handle.wait_for_action(|action| match action {
                "default" | "play" => {
                    if let Some(p) = &play {
                        p.play();
                    }
                }
                "folder" => open(&dir),
                _ => {}
            });
        }
    });
}

pub fn failed(title: &str, error: &str) {
    let mut error = error.to_string();
    if error.chars().count() > 200 {
        error = error.chars().take(200).collect::<String>() + "…";
    }
    let n = base("Download fehlgeschlagen", &format!("{title}\n{error}"));
    std::thread::spawn(move || {
        let _ = n.show();
    });
}
