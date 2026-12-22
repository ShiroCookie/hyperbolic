//! Alles rund um yt-dlp: Binary finden, Argumente bauen, Prozess starten,
//! Ausgabe parsen. Bewusst ohne GUI-Abhängigkeiten, damit es testbar bleibt.

use crate::config::{Config, Quality, SbAction};
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

pub const PROGRESS_PREFIX: &str = "HYPDL|";
/// Erwartete Größe (Video + Audio), kurz vor dem Download
const SIZE_PREFIX: &str = "HYPSIZE|";
const YTDLP_RELEASE_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Title(String),
    Progress {
        fraction: Option<f32>,
        speed: Option<f64>,
        eta: Option<u64>,
    },
    Phase(String),
    /// Erwartete Download-Größe in Bytes (oft nur geschätzt)
    Size(u64),
    /// Titel aus dem Dateinamen, falls yt-dlp (z. B. mit aria2c) keinen Fortschritt mit Titel meldet
    TitleHint(String),
    Finished(Result<Vec<VideoInfo>, String>),
}

/// Ein SponsorBlock-Segment, wie yt-dlp es in `sponsorblock_chapters` ablegt.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SbChapter {
    pub start_time: f64,
    pub end_time: f64,
    pub category: String,
    /// "skip", "poi" (Highlight-Punkt), "mute", …
    #[serde(rename = "type", default)]
    pub kind: String,
}

/// Infos zu einem fertig verarbeiteten Video (eine JSON-Zeile pro Video).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct VideoInfo {
    pub filepath: PathBuf,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub webpage_url: String,
    #[serde(default)]
    pub extractor_key: String,
    /// Dauer NACH evtl. Schnitten
    pub duration: Option<f64>,
    /// Fehlt, wenn SponsorBlock aus ist oder die Seite nicht unterstützt wird
    pub sponsorblock_chapters: Option<Vec<SbChapter>>,
}

/// Fallback: alte Zeilen bestanden nur aus dem Pfad.
pub fn parse_info_line(line: &str) -> Option<VideoInfo> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    serde_json::from_str(line).ok().or_else(|| {
        Some(VideoInfo {
            filepath: PathBuf::from(line),
            id: String::new(),
            title: String::new(),
            webpage_url: String::new(),
            extractor_key: String::new(),
            duration: None,
            sponsorblock_chapters: None,
        })
    })
}

// ---------------------------------------------------------------- Tools ----

fn which(name: &str) -> Option<PathBuf> {
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            // Nicht versehentlich Dinge aus dem AppImage selbst finden
            .filter(|p| appdir.as_ref().is_none_or(|a| !p.starts_with(a)))
            .map(|p| p.join(name))
            .find(|p| p.is_file())
    })
}

/// Von Hyperbolic verwaltete yt-dlp-Kopie (aktualisierbar per `-U`).
pub fn managed_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hyperbolic")
        .join("bin")
        .join("yt-dlp")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Custom,
    Managed,
    System,
    Bundled,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Custom => "eigener Pfad",
            Source::Managed => "von Hyperbolic verwaltet",
            Source::System => "System (PATH)",
            Source::Bundled => "im AppImage enthalten",
        }
    }
}

/// Reihenfolge: eigener Pfad > verwaltete Kopie > System > gebündelt.
pub fn resolve(cfg: &Config) -> Option<(PathBuf, Source)> {
    let custom = cfg.ytdlp_path.trim();
    if !custom.is_empty() {
        return Some((PathBuf::from(custom), Source::Custom));
    }
    let managed = managed_path();
    if managed.is_file() {
        return Some((managed, Source::Managed));
    }
    if let Some(p) = which("yt-dlp") {
        return Some((p, Source::System));
    }
    let bundled = PathBuf::from(std::env::var_os("APPDIR")?).join("usr/bin/yt-dlp");
    bundled.is_file().then_some((bundled, Source::Bundled))
}

#[derive(Debug, Clone, Default)]
pub struct ToolStatus {
    pub ytdlp: Option<(PathBuf, Source, String)>,
    pub ffmpeg: Option<String>,
    /// JS-Runtime für YouTube (deno, node, bun)
    pub js_runtime: Option<String>,
    /// aria2c-Version, falls installiert (optional)
    pub aria2: Option<String>,
}

fn first_line(cmd: &Path, arg: &str) -> Option<String> {
    let out = Command::new(cmd).arg(arg).stdin(Stdio::null()).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").trim().to_string())
}

pub fn js_runtime() -> Option<&'static str> {
    ["deno", "node", "bun"].into_iter().find(|n| which(n).is_some())
}

pub fn check_tools(cfg: &Config) -> ToolStatus {
    let ytdlp = resolve(cfg).and_then(|(p, s)| {
        let v = first_line(&p, "--version")?;
        Some((p, s, v))
    });
    let ffmpeg = which("ffmpeg").and_then(|p| first_line(&p, "-version")).map(|l| {
        l.split_whitespace().nth(2).unwrap_or("?").to_string()
    });
    let aria2 = which("aria2c")
        .and_then(|p| first_line(&p, "--version"))
        .map(|l| l.trim_start_matches("aria2 version").trim().to_string());
    ToolStatus { ytdlp, ffmpeg, js_runtime: js_runtime().map(String::from), aria2 }
}

fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"))
}

fn aria2_wrapper_script(real: &Path, stdbuf: Option<&Path>) -> String {
    let run = match stdbuf {
        Some(sb) => format!("exec {} -oL {} \"$@\"", sh_quote(sb), sh_quote(real)),
        None => format!("exec {} \"$@\"", sh_quote(real)),
    };
    format!(
        "#!/bin/sh\n# Von Hyperbolic angelegt: startet aria2c ohne Ausgabepuffer,\n# damit der Fortschritt live in der App ankommt.\n{run}\n"
    )
}

/// Startskript für aria2c (yt-dlp erkennt den Downloader am Dateinamen "aria2c").
/// aria2c puffert seine Ausgabe in eine Pipe sonst bis zum Ende des Downloads.
pub fn aria2_wrapper() -> Option<PathBuf> {
    let real = which("aria2c")?;
    let path = managed_path().with_file_name("aria2c");
    let script = aria2_wrapper_script(&real, which("stdbuf").as_deref());
    if std::fs::read_to_string(&path).ok().as_deref() != Some(script.as_str()) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(&path, &script).ok()?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).ok()?;
    }
    Some(path)
}

/// Neueste veröffentlichte yt-dlp-Version, z. B. "2026.12.10".
/// Erst über die Weiterleitung von /releases/latest (kein API-Limit), sonst über die GitHub-API.
/// `HYPERBOLIC_LATEST_YTDLP` überschreibt das (nur zum Testen).
pub fn latest_version() -> Option<String> {
    if let Ok(v) = std::env::var("HYPERBOLIC_LATEST_YTDLP") {
        return version_key(&v).map(|_| v);
    }
    let curl = |args: &[&str]| -> Option<String> {
        let out = Command::new("curl").args(["-s", "--max-time", "10"]).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    curl(&["-IL", "--fail", "-o", "/dev/null", "-w", "%{url_effective}", "https://github.com/yt-dlp/yt-dlp/releases/latest"])
        .and_then(|url| tag_from_release_url(&url))
        .or_else(|| {
            curl(&["--fail", "-H", "Accept: application/vnd.github+json", "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest"])
                .and_then(|json| tag_from_api(&json))
        })
}

fn tag_from_release_url(url: &str) -> Option<String> {
    let tag = url.trim().rsplit_once("/tag/")?.1.to_string();
    version_key(&tag).map(|_| tag)
}

fn tag_from_api(json: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let tag = v.get("tag_name")?.as_str()?.to_string();
    version_key(&tag).map(|_| tag)
}

/// "2026.12.10" / "2026.12.10.1" -> vergleichbare Zahlenfolge
fn version_key(v: &str) -> Option<Vec<u64>> {
    let v = v.trim().trim_start_matches(|c: char| !c.is_ascii_digit());
    let parts: Option<Vec<u64>> = v.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() >= 3)
}

/// `installed` älter als `latest`? Unbekannte Formate gelten als aktuell.
pub fn is_outdated(installed: &str, latest: &str) -> bool {
    matches!((version_key(installed), version_key(latest)), (Some(i), Some(l)) if i < l)
}

/// Lädt bzw. aktualisiert die verwaltete yt-dlp-Kopie. Blockierend.
pub fn install_or_update() -> Result<String, String> {
    let target = managed_path();
    if target.is_file() {
        let out = Command::new(&target)
            .arg("-U")
            .output()
            .map_err(|e| format!("yt-dlp -U fehlgeschlagen: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        let last = text.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("").to_string();
        return if out.status.success() { Ok(last) } else { Err(last) };
    }
    let dir = target.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = target.with_extension("download");
    let status = Command::new("curl")
        .args(["-L", "--fail", "--silent", "--show-error", "-o"])
        .arg(&tmp)
        .arg(YTDLP_RELEASE_URL)
        .status()
        .map_err(|e| format!("curl nicht gefunden: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err("Download von GitHub fehlgeschlagen".into());
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    let v = first_line(&target, "--version").unwrap_or_default();
    Ok(format!("yt-dlp {v} installiert"))
}

// ------------------------------------------------------------ Argumente ----

/// YouTube-Links (inkl. youtu.be, Music, Shorts, nocookie)
pub fn is_youtube(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host_port.split(':').next().unwrap_or("").to_ascii_lowercase();
    host == "youtu.be"
        || ["youtube.com", "youtube-nocookie.com"]
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Formatwahl für yt-dlp (`-f`)
fn format_selector(quality: Quality) -> String {
    match quality.max_height() {
        _ if quality.is_audio() => "ba/b".to_string(),
        Some(h) => format!("bv*[height<={h}]+ba/b[height<={h}]/bv*+ba/b"),
        None => "bv*+ba/b".to_string(),
    }
}

/// mpv-Optionen, um einen Link zu streamen: mpv ruft damit selbst yt-dlp auf.
/// "Schneiden" heißt beim Streamen überspringen (siehe sponsorblock.lua).
pub fn stream_options(cfg: &Config, quality: Quality) -> crate::player::Stream {
    let mut raw: Vec<(String, String)> = vec![];
    let mut push = |k: &str, v: &str| raw.push((k.to_string(), v.to_string()));
    for (key, action) in [("sponsorblock-mark", SbAction::Mark), ("sponsorblock-remove", SbAction::Remove)] {
        let cats = cfg.sb_categories(action).join(",");
        if !cats.is_empty() {
            push(key, &cats);
        }
    }
    if cfg.embed_subs && !cfg.sub_langs.trim().is_empty() {
        push("sub-langs", cfg.sub_langs.trim());
    }
    if !cfg.cookies_browser.is_empty() {
        push("cookies-from-browser", &cfg.cookies_browser);
    }
    if let Some(rt) = js_runtime().filter(|rt| *rt != "deno") {
        push("js-runtimes", rt);
    }
    push("remote-components", "ejs:github");
    crate::player::Stream { format: format_selector(quality), raw }
}

pub fn build_args(cfg: &Config, quality: Quality, url: &str, print_file: &Path) -> Vec<String> {
    // Bei YouTube ist yt-dlp allein deutlich schneller (gemessen: 43 MB/s gegenüber
    // höchstens ~27 MB/s mit aria2c) – YouTube bremst parallele Teil-Anfragen aus.
    let aria2 = if cfg.use_aria2 && !is_youtube(url) { aria2_wrapper() } else { None };
    build_args_with(cfg, quality, url, print_file, aria2.as_deref())
}

fn build_args_with(cfg: &Config, quality: Quality, url: &str, print_file: &Path, aria2: Option<&Path>) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&["--newline", "--no-colors", "--ignore-errors"]);
    if cfg.concurrent_fragments > 1 {
        push(&["-N", &cfg.concurrent_fragments.min(16).to_string()]);
    }
    if let Some(aria2) = aria2 {
        // aria2c nur für einzelne Dateien (http/https); Streams aus vielen Teilen
        // (HLS/DASH) lädt yt-dlp selbst – dort greift bereits -N
        let n = cfg.aria2_connections.clamp(1, 16);
        push(&[
            "--downloader",
            &aria2.to_string_lossy(),
            "--downloader",
            "dash,m3u8:native",
            "--downloader-args",
            &format!("aria2c:-x {n} -s {n} -k 1M"),
        ]);
    }
    push(&[if cfg.download_playlists { "--yes-playlist" } else { "--no-playlist" }]);
    let template = match cfg.filename_template.trim() {
        "" => "%(title)s [%(id)s].%(ext)s",
        t => t,
    };
    push(&["-P", &cfg.output_dir.to_string_lossy(), "-o", template]);

    // ---- Format ----
    let fmt = format_selector(quality);
    match quality {
        Quality::AudioBest => push(&["-f", &fmt, "-x", "--audio-format", "best"]),
        Quality::AudioMp3 => {
            push(&["-f", &fmt, "-x", "--audio-format", "mp3", "--audio-quality", "0"])
        }
        _ => {
            push(&["-f", &fmt]);
            // Merge/Remux = nur Container wechseln, nie neu kodieren
            if let Some(ext) = cfg.container.ext() {
                push(&["--merge-output-format", ext, "--remux-video", ext]);
            }
            if cfg.embed_subs {
                push(&["--write-subs", "--embed-subs", "--sub-langs", &cfg.sub_langs]);
            }
        }
    }

    if cfg.embed_metadata {
        push(&["--embed-metadata"]);
    }
    if cfg.embed_thumbnail {
        push(&["--embed-thumbnail"]);
    }
    if cfg.embed_chapters {
        push(&["--embed-chapters"]);
    }

    // ---- SponsorBlock ----
    let mark = cfg.sb_categories(SbAction::Mark).join(",");
    let remove = cfg.sb_categories(SbAction::Remove).join(",");
    if !mark.is_empty() {
        push(&["--sponsorblock-mark", &mark]);
    }
    if !remove.is_empty() {
        push(&["--sponsorblock-remove", &remove]);
        // Ohne diese Option schneidet ffmpeg per Stream-Copy (schnell,
        // kein Qualitätsverlust, Schnitt am nächsten Keyframe).
        if cfg.sponsor_precise_cuts {
            push(&["--force-keyframes-at-cuts"]);
        }
    }

    if !cfg.cookies_browser.is_empty() {
        push(&["--cookies-from-browser", &cfg.cookies_browser]);
    }

    // YouTube braucht inzwischen eine JS-Runtime; deno ist yt-dlps Standard.
    if let Some(rt) = js_runtime().filter(|rt| *rt != "deno") {
        push(&["--js-runtimes", rt]);
    }
    push(&["--remote-components", "ejs:github"]);

    push(&[
        "--print-to-file",
        "after_move:%(.{filepath,id,title,webpage_url,extractor_key,duration,sponsorblock_chapters})j",
        &print_file.to_string_lossy(),
    ]);
    // Nach stdout statt per --print: das würde yt-dlp stumm schalten
    push(&["--print-to-file", &format!("before_dl:{SIZE_PREFIX}%(filesize,filesize_approx)s"), "/dev/stdout"]);
    let tmpl = format!(
        "download:{PROGRESS_PREFIX}%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(info.title)s"
    );
    push(&["--progress-template", &tmpl]);
    push(&["--", url]);
    a
}

// -------------------------------------------------------------- Parsing ----

fn num(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// "13MiB" / "512KiB" / "1.5GiB" / "830B" -> Bytes
fn aria2_bytes(s: &str) -> Option<f64> {
    let units = [("TiB", 1u64 << 40), ("GiB", 1 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10), ("B", 1)];
    units.iter().find_map(|(u, f)| s.strip_suffix(u).and_then(num).map(|v| v * *f as f64))
}

/// "1h2m3s" / "45s" -> Sekunden
fn aria2_eta(s: &str) -> Option<u64> {
    let (mut total, mut cur) = (0u64, String::new());
    for c in s.chars() {
        match c {
            '0'..='9' => cur.push(c),
            'h' | 'm' | 's' => {
                let v: u64 = cur.parse().ok()?;
                total += v * match c { 'h' => 3600, 'm' => 60, _ => 1 };
                cur.clear();
            }
            _ => return None,
        }
    }
    cur.is_empty().then_some(total)
}

/// aria2c-Fortschritt, z. B. "[#799135 27MiB/83MiB(33%) CN:8 DL:13MiB ETA:4s]"
fn parse_aria2(line: &str) -> Option<Event> {
    let inner = line.strip_prefix("[#")?.strip_suffix(']')?;
    let mut parts = inner.split_whitespace();
    parts.next()?; // GID
    let (mut fraction, mut speed, mut eta) = (None, None, None);
    for p in parts {
        if let Some(v) = p.strip_prefix("DL:") {
            speed = aria2_bytes(v);
        } else if let Some(v) = p.strip_prefix("ETA:") {
            eta = aria2_eta(v);
        } else if let Some((done, rest)) = p.split_once('/') {
            let total = rest.split('(').next().unwrap_or(rest);
            if let (Some(d), Some(t)) = (aria2_bytes(done), aria2_bytes(total))
                && t > 0.0
            {
                fraction = Some((d / t).clamp(0.0, 1.0) as f32);
            }
        }
    }
    Some(Event::Progress { fraction, speed, eta })
}

/// Titel aus "[download] Destination: /pfad/Titel [id].f137.mp4"
fn title_from_destination(line: &str) -> Option<String> {
    let path = line.strip_prefix("[download] Destination:")?.trim();
    let mut stem = Path::new(path).file_stem()?.to_string_lossy().into_owned();
    // Format-Suffix von Teil-Downloads (".f137") entfernen
    if let Some((base, fmt)) = stem.rsplit_once(".f")
        && !fmt.is_empty()
        && fmt.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        stem = base.to_string();
    }
    // " [VideoID]" aus der Standard-Dateinamensvorlage entfernen
    if stem.ends_with(']')
        && let Some(i) = stem.rfind(" [")
    {
        stem.truncate(i);
    }
    (!stem.trim().is_empty()).then_some(stem)
}

/// Wandelt eine Ausgabezeile von yt-dlp in Events um.
pub fn parse_line(line: &str) -> Vec<Event> {
    let line = line.trim();
    if let Some(ev) = parse_aria2(line) {
        return vec![ev];
    }
    if let Some(t) = title_from_destination(line) {
        return vec![Event::TitleHint(t), Event::Phase("Lade herunter…".into())];
    }
    if let Some(size) = line.strip_prefix(SIZE_PREFIX) {
        return num(size).filter(|s| *s > 0.0).map(|s| Event::Size(s as u64)).into_iter().collect();
    }
    if let Some(rest) = line.strip_prefix(PROGRESS_PREFIX) {
        let f: Vec<&str> = rest.splitn(7, '|').collect();
        if f.len() < 7 {
            return vec![];
        }
        let done = num(f[1]);
        let total = num(f[2]).or_else(|| num(f[3]));
        let fraction = match (f[0], done, total) {
            ("finished", _, _) => Some(1.0),
            (_, Some(d), Some(t)) if t > 0.0 => Some((d / t).clamp(0.0, 1.0) as f32),
            _ => None,
        };
        let mut ev = vec![Event::Progress { fraction, speed: num(f[4]), eta: num(f[5]).map(|e| e as u64) }];
        let title = f[6].trim();
        if !title.is_empty() && title != "NA" {
            ev.insert(0, Event::Title(title.to_string()));
        }
        return ev;
    }
    let phase = if line.starts_with("[download] Destination") {
        "Lade herunter…"
    } else if line.starts_with("[Merger]") {
        "Video und Audio zusammenführen…"
    } else if line.starts_with("[SponsorBlock]") {
        "SponsorBlock-Segmente abfragen…"
    } else if line.starts_with("[ModifyChapters]") {
        "SponsorBlock: Segmente bearbeiten…"
    } else if line.starts_with("[ExtractAudio]") {
        "Audio extrahieren…"
    } else if line.starts_with("[VideoRemuxer]") {
        "Container umpacken…"
    } else if line.starts_with("[EmbedSubtitle]") {
        "Untertitel einbetten…"
    } else if line.starts_with("[EmbedThumbnail]") {
        "Thumbnail einbetten…"
    } else if line.starts_with("[Metadata]") {
        "Metadaten schreiben…"
    } else if line.starts_with("[info]") || line.starts_with("[youtube") || line.starts_with("[generic]") {
        "Analysiere…"
    } else {
        return vec![];
    };
    vec![Event::Phase(phase.to_string())]
}

/// Laufende Zahlen (Fortschritt, Größe, aria2c-Zusammenfassung) – zu viel fürs Protokoll
fn is_progress(line: &str, events: &[Event]) -> bool {
    line.starts_with(PROGRESS_PREFIX) || line.starts_with(SIZE_PREFIX) || line.starts_with("[#") || events.iter().any(|e| matches!(e, Event::Progress { .. }))
}

// ---------------------------------------------------------------- Runner ----

/// Startet yt-dlp und liefert die PID (= Prozessgruppe) zurück.
pub fn spawn(
    bin: &Path,
    args: Vec<String>,
    print_file: PathBuf,
    job_id: usize,
    tx: Sender<(usize, Event)>,
) -> std::io::Result<u32> {
    let _ = std::fs::remove_file(&print_file);
    let mut child = Command::new(bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONUNBUFFERED", "1")
        .process_group(0)
        .spawn()?;
    let pid = child.id();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let tx_err = tx.clone();
    let err_thread = std::thread::spawn(move || {
        let mut last_error = None;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(msg) = line.strip_prefix("ERROR:") {
                last_error = Some(msg.trim().to_string());
            }
            crate::log::ytdlp_line(&line);
            for ev in parse_line(&line) {
                let _ = tx_err.send((job_id, ev));
            }
        }
        last_error
    });

    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let events = parse_line(&line);
            if !is_progress(&line, &events) {
                crate::log::ytdlp_line(&line);
            }
            for ev in events {
                let _ = tx.send((job_id, ev));
            }
        }
        let last_error = err_thread.join().ok().flatten();
        let status = child.wait();
        let mut files: Vec<VideoInfo> = std::fs::read_to_string(&print_file)
            .unwrap_or_default()
            .lines()
            .filter_map(parse_info_line)
            .collect();
        // Direkte Datei-Links o. Ä.: Länge fehlt -> an der fertigen Datei messen
        for f in files.iter_mut().filter(|f| f.duration.is_none_or(|d| d <= 0.0)) {
            f.duration = probe_duration(&f.filepath);
        }
        let _ = std::fs::remove_file(&print_file);
        let result = match status {
            // --ignore-errors: Exit-Code 1, wenn bei Playlists einzelne Videos scheitern
            Ok(s) if s.success() || !files.is_empty() => Ok(files),
            Ok(s) => Err(last_error.unwrap_or_else(|| format!("yt-dlp beendet mit {s}"))),
            Err(e) => Err(e.to_string()),
        };
        let _ = tx.send((job_id, Event::Finished(result)));
    });
    Ok(pid)
}

/// Länge einer Mediendatei per ffprobe (Teil von ffmpeg).
pub fn probe_duration(file: &Path) -> Option<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(file)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    num(&String::from_utf8_lossy(&out.stdout)).filter(|d| *d > 0.0)
}

/// Bricht einen Download ab (ganze Prozessgruppe, inkl. ffmpeg).
pub fn kill(pid: u32) {
    // Nie die eigene/eine fremde Gruppe treffen: -0 bzw. -1 hätten eine ganz andere Bedeutung
    if pid <= 1 {
        return;
    }
    let _ = Command::new("kill").args(["-s", "TERM", "--", &format!("-{pid}")]).status();
    // Angehaltene Prozesse sehen das Ende erst, wenn sie weiterlaufen
    pause(pid, false);
}

/// Hält einen Download an bzw. lässt ihn weiterlaufen (ganze Prozessgruppe).
pub fn pause(pid: u32, stop: bool) {
    if pid <= 1 {
        return;
    }
    // SAFETY: nur ein Signal an die eigene Download-Gruppe
    unsafe { libc::killpg(pid as libc::pid_t, if stop { libc::SIGSTOP } else { libc::SIGCONT }) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_line() {
        let ev = parse_line("HYPDL|downloading|50|200|NA|1024.5|7|Mein | Titel");
        assert_eq!(ev[0], Event::Title("Mein | Titel".into()));
        assert_eq!(ev[1], Event::Progress { fraction: Some(0.25), speed: Some(1024.5), eta: Some(7) });
        assert_eq!(parse_line("HYPSIZE|1234567.8"), [Event::Size(1234567)]);
        assert_eq!(parse_line("HYPSIZE|NA"), []);
        let ev = parse_line("HYPDL|downloading|50|NA|NA|NA|NA|NA");
        assert_eq!(ev, vec![Event::Progress { fraction: None, speed: None, eta: None }]);
    }

    #[test]
    fn info_line() {
        let l = r#"{"filepath": "/v/a [x].mkv", "id": "x", "title": "A", "webpage_url": "https://y/x", "extractor_key": "Youtube", "duration": 300.5, "sponsorblock_chapters": [{"start_time": 10, "end_time": 70.5, "category": "sponsor", "title": "Sponsor", "type": "skip", "_categories": [["sponsor", 10, 70.5, "Sponsor"]]}]}"#;
        let i = parse_info_line(l).unwrap();
        assert_eq!(i.filepath, PathBuf::from("/v/a [x].mkv"));
        let ch = i.sponsorblock_chapters.unwrap();
        assert_eq!(ch[0].end_time - ch[0].start_time, 60.5);
        assert_eq!(ch[0].kind, "skip");
        assert_eq!(parse_info_line("/old/path.mkv").unwrap().filepath, PathBuf::from("/old/path.mkv"));
    }

    #[test]
    fn version_compare() {
        assert!(is_outdated("2026.11.23", "2026.12.10"));
        assert!(is_outdated("2026.12.10", "2026.12.10.1"));
        assert!(!is_outdated("2026.12.10", "2026.12.10"));
        assert!(!is_outdated("2026.12.10.1", "2026.12.10"));
        assert!(!is_outdated("unbekannt", "2026.12.10"));
        assert_eq!(tag_from_release_url("https://github.com/yt-dlp/yt-dlp/releases/tag/2026.12.10").as_deref(), Some("2026.12.10"));
        assert_eq!(tag_from_release_url("https://github.com/yt-dlp/yt-dlp/releases/latest"), None);
        assert_eq!(tag_from_api(r#"{"tag_name":"2026.12.10.1","name":"yt-dlp 2026.12.10.1"}"#).as_deref(), Some("2026.12.10.1"));
        assert_eq!(tag_from_api(r#"{"message":"API rate limit exceeded"}"#), None);
    }

    #[test]
    fn aria2_progress() {
        assert_eq!(
            parse_line("[#799135 27MiB/83MiB(33%) CN:8 DL:13MiB ETA:4s]"),
            vec![Event::Progress { fraction: Some(27.0 / 83.0), speed: Some(13.0 * 1048576.0), eta: Some(4) }]
        );
        assert_eq!(
            parse_line("[#a1 1.5GiB/3.0GiB(50%) CN:16 DL:512KiB ETA:1h2m3s]"),
            vec![Event::Progress { fraction: Some(0.5), speed: Some(512.0 * 1024.0), eta: Some(3723) }]
        );
        // Anfang (Größe noch unbekannt) und Ende ohne ETA
        assert_eq!(parse_line("[#a1 0B/0B CN:1 DL:0B]"), vec![Event::Progress { fraction: None, speed: Some(0.0), eta: None }]);
        // Normale yt-dlp-Zeilen sind kein aria2-Fortschritt
        assert!(parse_line("[download] 100% of   83.48MiB in 00:00:06 at 13.15MiB/s").is_empty());
    }

    #[test]
    fn title_hint_from_destination() {
        assert_eq!(
            parse_line("[download] Destination: /v/Mein Video [dQw4w9WgXcQ].f137.mp4")[0],
            Event::TitleHint("Mein Video".into())
        );
        assert_eq!(title_from_destination("[download] Destination: /v/clip.webm").as_deref(), Some("clip"));
    }

    #[test]
    fn aria2_args() {
        let cfg = Config { use_aria2: true, aria2_connections: 32, ..Config::default() };
        let a = build_args_with(&cfg, Quality::Best, "https://x", Path::new("/tmp/p"), Some(Path::new("/d/bin/aria2c")));
        let joined = a.join(" ");
        assert!(joined.contains("--downloader /d/bin/aria2c --downloader dash,m3u8:native"));
        assert!(joined.contains("--downloader-args aria2c:-x 16 -s 16 -k 1M"));
        // Ohne installiertes aria2c: normale Downloads
        assert!(!build_args_with(&cfg, Quality::Best, "https://x", Path::new("/tmp/p"), None).join(" ").contains("aria2c"));
    }

    #[test]
    fn youtube_detection() {
        for u in [
            "https://www.youtube.com/watch?v=x",
            "https://youtube.com/shorts/x",
            "https://m.youtube.com/watch?v=x",
            "https://music.youtube.com/watch?v=x",
            "https://youtu.be/x",
            "http://www.youtube-nocookie.com/embed/x",
            "https://WWW.YOUTUBE.COM:443/watch?v=x",
        ] {
            assert!(is_youtube(u), "{u}");
        }
        for u in ["https://vimeo.com/1", "https://notyoutube.com/x", "https://example.com/?u=youtube.com", "https://youtube.com.evil.example/x"] {
            assert!(!is_youtube(u), "{u}");
        }
    }

    #[test]
    fn aria2_wrapper_quotes_paths() {
        let s = aria2_wrapper_script(Path::new("/opt/my tools/it's/aria2c"), Some(Path::new("/usr/bin/stdbuf")));
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.ends_with("exec '/usr/bin/stdbuf' -oL '/opt/my tools/it'\\''s/aria2c' \"$@\"\n"));
        assert!(aria2_wrapper_script(Path::new("/usr/bin/aria2c"), None).ends_with("exec '/usr/bin/aria2c' \"$@\"\n"));
    }

    #[test]
    fn best_quality_default_args() {
        let cfg = Config::default();
        let a = build_args(&cfg, Quality::Best, "https://x", Path::new("/tmp/p"));
        let i = a.iter().position(|s| s == "-f").unwrap();
        assert_eq!(a[i + 1], "bv*+ba/b");
        let arg = |k: &str| a.iter().position(|s| s == k).map(|i| a[i + 1].clone());
        assert_eq!(arg("--sponsorblock-remove").unwrap(), "sponsor,selfpromo,interaction");
        assert_eq!(arg("--sponsorblock-mark").unwrap(), "intro,outro,preview");
        assert!(!a.contains(&"--force-keyframes-at-cuts".to_string()));
        assert_eq!(&a[a.len() - 2..], ["--", "https://x"]);
        assert_eq!(arg("-N").unwrap(), "4");
        let single = Config { concurrent_fragments: 1, ..Config::default() };
        assert!(!build_args(&single, Quality::Best, "https://x", Path::new("/tmp/p")).contains(&"-N".to_string()));
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    /// HYP_YTDLP=/pfad/yt-dlp HYP_URL=http://... cargo test -- --ignored live
    #[test]
    #[ignore]
    fn live_download() {
        let bin = PathBuf::from(std::env::var("HYP_YTDLP").unwrap());
        let url = std::env::var("HYP_URL").unwrap();
        let out = std::env::temp_dir().join("hyp-live");
        let _ = std::fs::remove_dir_all(&out);
        let cfg = Config { output_dir: out.clone(), ..Config::default() };
        let pf = std::env::temp_dir().join("hyp-live-print.txt");
        let args = build_args(&cfg, Quality::Best, &url, &pf);
        let (tx, rx) = std::sync::mpsc::channel();
        spawn(&bin, args, pf, 1, tx).unwrap();
        let mut progress = 0;
        loop {
            let (_, ev) = rx.recv().unwrap();
            println!("{ev:?}");
            match ev {
                Event::Progress { .. } => progress += 1,
                Event::Finished(r) => {
                    let files = r.expect("download failed");
                    assert_eq!(files.len(), 1);
                    assert!(files[0].filepath.is_file());
                    assert_eq!(files[0].filepath.extension().unwrap(), "mkv");
                    assert_eq!(files[0].extractor_key, "Generic");
                    // Direkter Link: Länge kommt per ffprobe
                    assert!((files[0].duration.unwrap() - 20.0).abs() < 0.5);
                    break;
                }
                _ => {}
            }
        }
        assert!(progress > 0);
    }
}
