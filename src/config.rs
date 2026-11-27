//! Persistente Einstellungen (~/.config/hyperbolic/config.toml).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Quality {
    #[default]
    Best,
    P2160,
    P1440,
    P1080,
    P720,
    P480,
    /// Bestes Audio, Originalformat (kein Neukodieren)
    AudioBest,
    /// Audio als MP3 (wird kodiert)
    AudioMp3,
}

impl Quality {
    pub const ALL: [Quality; 8] = [
        Quality::Best,
        Quality::P2160,
        Quality::P1440,
        Quality::P1080,
        Quality::P720,
        Quality::P480,
        Quality::AudioBest,
        Quality::AudioMp3,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Best => "Beste Qualität",
            Quality::P2160 => "Max. 2160p (4K)",
            Quality::P1440 => "Max. 1440p",
            Quality::P1080 => "Max. 1080p",
            Quality::P720 => "Max. 720p",
            Quality::P480 => "Max. 480p",
            Quality::AudioBest => "Nur Audio (Original)",
            Quality::AudioMp3 => "Nur Audio (MP3)",
        }
    }

    pub fn max_height(self) -> Option<u32> {
        match self {
            Quality::P2160 => Some(2160),
            Quality::P1440 => Some(1440),
            Quality::P1080 => Some(1080),
            Quality::P720 => Some(720),
            Quality::P480 => Some(480),
            _ => None,
        }
    }

    pub fn is_audio(self) -> bool {
        matches!(self, Quality::AudioBest | Quality::AudioMp3)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Container {
    /// MKV nimmt jeden Codec auf, daher nie Neukodierung nötig.
    #[default]
    Mkv,
    Mp4,
    /// yt-dlp entscheiden lassen (meist webm/mp4)
    Auto,
}

impl Container {
    pub const ALL: [Container; 3] = [Container::Mkv, Container::Mp4, Container::Auto];
    pub fn label(self) -> &'static str {
        match self {
            Container::Mkv => "MKV (empfohlen)",
            Container::Mp4 => "MP4",
            Container::Auto => "Automatisch",
        }
    }
    pub fn ext(self) -> Option<&'static str> {
        match self {
            Container::Mkv => Some("mkv"),
            Container::Mp4 => Some("mp4"),
            Container::Auto => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SponsorMode {
    Off,
    /// Segmente nur als Kapitel markieren (nichts wird geschnitten)
    #[default]
    Mark,
    /// Segmente herausschneiden (ffmpeg Stream-Copy, kein Neu-Rendern)
    Remove,
}

impl SponsorMode {
    pub const ALL: [SponsorMode; 3] = [SponsorMode::Off, SponsorMode::Mark, SponsorMode::Remove];
    pub fn label(self) -> &'static str {
        match self {
            SponsorMode::Off => "Aus",
            SponsorMode::Mark => "Als Kapitel markieren",
            SponsorMode::Remove => "Herausschneiden",
        }
    }
}

/// SponsorBlock-Kategorien: (yt-dlp-Name, Anzeige)
pub const SB_CATEGORIES: [(&str, &str); 9] = [
    ("sponsor", "Sponsor"),
    ("selfpromo", "Eigenwerbung"),
    ("interaction", "Abo-/Like-Aufrufe"),
    ("intro", "Intro"),
    ("outro", "Outro / Abspann"),
    ("preview", "Vorschau / Rückblick"),
    ("hook", "Hook / Teaser"),
    ("filler", "Füller / Abschweifung"),
    ("music_offtopic", "Musik: Nicht-Musik-Teil"),
];

pub const COOKIE_BROWSERS: [&str; 8] = [
    "", "firefox", "chromium", "chrome", "brave", "vivaldi", "opera", "zen",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub output_dir: PathBuf,
    pub quality: Quality,
    pub container: Container,
    pub sponsor_mode: SponsorMode,
    pub sponsor_categories: Vec<String>,
    /// Exakte Schnitte: erzwingt Keyframes an den Schnittstellen = Neukodierung (langsam)
    pub sponsor_precise_cuts: bool,
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    pub embed_chapters: bool,
    pub embed_subs: bool,
    pub sub_langs: String,
    pub download_playlists: bool,
    pub max_parallel: usize,
    pub filename_template: String,
    pub cookies_browser: String,
    /// Eigener Pfad zu yt-dlp (leer = automatisch)
    pub ytdlp_path: String,
    pub dark_mode: bool,
}

impl Default for Config {
    fn default() -> Self {
        let output_dir = dirs::video_dir()
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Hyperbolic");
        Self {
            output_dir,
            quality: Quality::Best,
            container: Container::Mkv,
            sponsor_mode: SponsorMode::Mark,
            sponsor_categories: vec!["sponsor".into(), "selfpromo".into(), "interaction".into()],
            sponsor_precise_cuts: false,
            embed_metadata: true,
            embed_thumbnail: true,
            embed_chapters: true,
            embed_subs: false,
            sub_langs: "de,en".into(),
            download_playlists: false,
            max_parallel: 2,
            filename_template: "%(title)s [%(id)s].%(ext)s".into(),
            cookies_browser: String::new(),
            ytdlp_path: String::new(),
            dark_mode: true,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("hyperbolic")
            .join("config.toml")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, s);
        }
    }
}
