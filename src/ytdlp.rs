//! Alles rund um yt-dlp: Binary finden, Argumente bauen, Prozess starten,
//! Ausgabe parsen. Bewusst ohne GUI-Abhängigkeiten, damit es testbar bleibt.

use crate::config::{Config, Quality, SbAction};
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

pub const PROGRESS_PREFIX: &str = "HYPDL|";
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
    ToolStatus { ytdlp, ffmpeg, js_runtime: js_runtime().map(String::from) }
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

pub fn build_args(cfg: &Config, quality: Quality, url: &str, print_file: &Path) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));

    push(&["--newline", "--no-colors", "--ignore-errors"]);
    if cfg.concurrent_fragments > 1 {
        push(&["-N", &cfg.concurrent_fragments.min(16).to_string()]);
    }
    push(&[if cfg.download_playlists { "--yes-playlist" } else { "--no-playlist" }]);
    let template = match cfg.filename_template.trim() {
        "" => "%(title)s [%(id)s].%(ext)s",
        t => t,
    };
    push(&["-P", &cfg.output_dir.to_string_lossy(), "-o", template]);

    // ---- Format ----
    match quality {
        Quality::AudioBest => push(&["-f", "ba/b", "-x", "--audio-format", "best"]),
        Quality::AudioMp3 => {
            push(&["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0"])
        }
        q => {
            let fmt = match q.max_height() {
                Some(h) => format!("bv*[height<={h}]+ba/b[height<={h}]/bv*+ba/b"),
                None => "bv*+ba/b".to_string(),
            };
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

/// Wandelt eine Ausgabezeile von yt-dlp in Events um.
pub fn parse_line(line: &str) -> Vec<Event> {
    let line = line.trim();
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
            for ev in parse_line(&line) {
                let _ = tx_err.send((job_id, ev));
            }
        }
        last_error
    });

    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            for ev in parse_line(&line) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_line() {
        let ev = parse_line("HYPDL|downloading|50|200|NA|1024.5|7|Mein | Titel");
        assert_eq!(ev[0], Event::Title("Mein | Titel".into()));
        assert_eq!(ev[1], Event::Progress { fraction: Some(0.25), speed: Some(1024.5), eta: Some(7) });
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
