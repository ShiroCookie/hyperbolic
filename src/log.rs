//! Protokoll nur im Arbeitsspeicher: Es wird nie auf die Platte geschrieben und ist nach dem Beenden weg.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Älteste Zeilen fallen heraus (bei üblichen Zeilen deutlich unter 1 MB)
const MAX: usize = 1000;
const MAX_LINE: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// Ortszeit "HH:MM:SS"
    pub time: String,
    pub level: Level,
    pub source: &'static str,
    pub text: String,
}

static LOG: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static REVISION: AtomicU64 = AtomicU64::new(0);

pub fn push(level: Level, source: &'static str, text: &str) {
    let text: String = text.trim().chars().take(MAX_LINE).collect();
    if text.is_empty() {
        return;
    }
    add(&mut LOG.lock().unwrap_or_else(|e| e.into_inner()), Entry { time: clock(), level, source, text });
    REVISION.fetch_add(1, Ordering::Relaxed);
}

fn add(log: &mut VecDeque<Entry>, entry: Entry) {
    if log.len() >= MAX {
        log.pop_front();
    }
    log.push_back(entry);
}

/// Ausgabezeile von yt-dlp; Fortschrittszeilen gehören nicht hierher
pub fn ytdlp_line(line: &str) {
    push(level_of(line, Level::Info), "yt-dlp", line);
}

/// Fehlermeldung von mpv – darin stecken beim Streamen auch Zeilen von yt-dlp
pub fn mpv_line(line: &str) {
    push(level_of(line, Level::Error), "mpv", line);
}

fn level_of(line: &str, other: Level) -> Level {
    match line {
        l if l.starts_with("ERROR") => Level::Error,
        l if l.starts_with("WARNING") => Level::Warn,
        _ => other,
    }
}

/// Neueste zuerst
pub fn entries() -> Vec<Entry> {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().cloned().collect()
}

pub fn clear() {
    LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
    REVISION.fetch_add(1, Ordering::Relaxed);
}

/// Ändert sich mit jeder neuen Zeile
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// Zum Kopieren, älteste zuerst
pub fn as_text() -> String {
    let lines: Vec<String> = entries().iter().rev().map(|e| format!("{} [{}] {}", e.time, e.source, e.text)).collect();
    lines.join("\n")
}

fn clock() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as libc::time_t;
    // SAFETY: beide Zeiger sind gültig, localtime_r schreibt nur in `tm`
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Hilft eine Anmeldung bei YouTube (Cookies aus dem Browser)?
pub fn needs_login(error: &str) -> bool {
    let e = error.to_lowercase();
    e.contains("not a bot") || e.contains("confirm your age")
}

/// Häufige yt-dlp-Fehler kurz auf Deutsch; alles andere ohne "ERROR: [seite] id:" davor
pub fn readable(error: &str) -> String {
    let e = error.to_lowercase();
    let has = |s: &str| e.contains(s);
    let cookies = "Einstellungen → Werkzeuge → „Cookies aus Browser“";
    if has("not a bot") {
        format!("YouTube verlangt gerade eine Anmeldung (Bot-Prüfung). Abhilfe: {cookies}")
    } else if has("members-only") || has("join this channel") || has("channel's members") {
        format!("Nur für Kanalmitglieder. Bist du Mitglied, hilft {cookies}")
    } else if has("confirm your age") {
        format!("Altersbeschränkt, geht nur angemeldet: {cookies}")
    } else if has("private video") {
        "Das Video ist privat".into()
    } else if has("in your country") {
        "In deinem Land nicht verfügbar".into()
    } else if has("premieres in") || has("live event will begin") {
        "Das Video ist noch nicht gestartet (Premiere oder Livestream)".into()
    } else {
        let text = error.trim().trim_start_matches("ERROR:").trim();
        // "[youtube] abc123: Meldung"
        match text.strip_prefix('[').and_then(|t| t.split_once("] ")).and_then(|(_, t)| t.split_once(": ")) {
            Some((id, msg)) if !id.contains(' ') && !msg.trim().is_empty() => msg.trim().to_string(),
            _ => text.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_become_readable() {
        assert!(readable("[youtube] 4D0: Join this channel to get access to members-only content like this video, and other exclusive perks.").starts_with("Nur für Kanalmitglieder"));
        assert!(readable("[youtube] NgV: Sign in to confirm you’re not a bot. Use --cookies").contains("Cookies aus Browser"));
        assert!(readable("Sign in to confirm your age. This video may be inappropriate").starts_with("Altersbeschränkt"));
        assert_eq!(readable("ERROR: [youtube] xyz: Video unavailable"), "Video unavailable");
        assert_eq!(readable("yt-dlp beendet mit exit status: 1"), "yt-dlp beendet mit exit status: 1");
        assert_eq!(readable("[Errno 28] No space left on device: 'x'"), "[Errno 28] No space left on device: 'x'");
    }

    #[test]
    fn oldest_lines_drop_out() {
        let mut log = VecDeque::new();
        for i in 0..MAX + 5 {
            add(&mut log, Entry { time: clock(), level: Level::Info, source: "t", text: i.to_string() });
        }
        assert_eq!((log.len(), log[0].text.as_str()), (MAX, "5"));
    }
}
