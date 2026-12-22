//! Persistente Einstellungen (~/.config/hyperbolic/config.toml).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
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

    /// Kurz für Badges: "Beste", "1080p", "MP3" …
    pub fn short(self) -> &'static str {
        match self {
            Quality::Best => "Beste",
            Quality::P2160 => "4K",
            Quality::P1440 => "1440p",
            Quality::P1080 => "1080p",
            Quality::P720 => "720p",
            Quality::P480 => "480p",
            Quality::AudioBest => "Audio",
            Quality::AudioMp3 => "MP3",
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

/// Grunddesign der Oberfläche
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Design {
    /// Hell/Dunkel wie der Desktop
    System,
    Light,
    Grey,
    #[default]
    Dark,
}

impl Design {
    pub fn label(self) -> &'static str {
        match self {
            Design::System => "System",
            Design::Light => "Hell",
            Design::Grey => "Grau",
            Design::Dark => "Dunkel",
        }
    }
}

/// Seite, mit der Hyperbolic aufgeht
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StartPage {
    #[default]
    Home,
    Downloads,
    Subs,
}

impl StartPage {
    pub const ALL: [StartPage; 3] = [StartPage::Home, StartPage::Downloads, StartPage::Subs];
    pub fn label(self) -> &'static str {
        match self {
            StartPage::Home => "Weiterschauen",
            StartPage::Downloads => "Downloads",
            StartPage::Subs => "Abos",
        }
    }
}

/// Was mit einer SponsorBlock-Kategorie passieren soll.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SbAction {
    #[default]
    Ignore,
    /// Als Kapitel markieren (nichts wird geschnitten)
    Mark,
    /// Herausschneiden (ffmpeg Stream-Copy, kein Neu-Rendern)
    Remove,
}

impl SbAction {
    pub const ALL: [SbAction; 3] = [SbAction::Ignore, SbAction::Mark, SbAction::Remove];
    pub fn label(self) -> &'static str {
        match self {
            SbAction::Ignore => "Ignorieren",
            SbAction::Mark => "Markieren",
            SbAction::Remove => "Schneiden",
        }
    }
}

/// Alter, globaler Modus – nur noch zum Übernehmen alter Einstellungen/Statistiken.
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
    pub fn action(self) -> SbAction {
        match self {
            SponsorMode::Off => SbAction::Ignore,
            SponsorMode::Mark => SbAction::Mark,
            SponsorMode::Remove => SbAction::Remove,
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
    /// Kategorie (yt-dlp-Name) -> Aktion; fehlende Kategorien = ignorieren
    pub sponsor_actions: BTreeMap<String, SbAction>,
    /// Exakte Schnitte: erzwingt Keyframes an den Schnittstellen = Neukodierung (langsam)
    pub sponsor_precise_cuts: bool,
    pub embed_metadata: bool,
    pub embed_thumbnail: bool,
    pub embed_chapters: bool,
    pub embed_subs: bool,
    pub sub_langs: String,
    pub download_playlists: bool,
    pub max_parallel: usize,
    /// yt-dlp -N: gleichzeitige Fragmente pro Download (wirkt bei HLS/DASH, z. B.
    /// Livestreams, Twitch, Vimeo; normale YouTube-Videos laden ohnehin am Stück)
    pub concurrent_fragments: u32,
    /// Einzelne Dateien über aria2c mit mehreren Verbindungen laden (muss installiert sein)
    pub use_aria2: bool,
    /// yt-dlp beim Start aktualisieren (eigene Kopie) bzw. veraltetes System-yt-dlp melden
    pub auto_update_ytdlp: bool,
    /// Benachrichtigung bei fertigen/fehlgeschlagenen Downloads
    pub notifications: bool,
    /// Beim Beenden unterbrochene Downloads beim nächsten Start fortsetzen
    pub resume_downloads: bool,
    /// Mit mpv abspielen: erstes Video startet mpv, weitere werden an die Playlist angehängt
    pub use_mpv: bool,
    /// Datei löschen, sobald das Video in mpv zu Ende gesehen und verlassen wurde
    pub delete_watched: bool,
    /// Akzentfarbe als Hex, z. B. "#7c5cff"
    pub accent: String,
    /// Abos als Kacheln statt Liste (hieß bis 0.10 `subs_grid`; neuer Name, damit die
    /// neuen großen Kacheln einmal für alle zum Standard werden)
    pub subs_tiles: bool,
    /// Seitenleiste nur mit Symbolen
    pub sidebar_slim: bool,
    pub start_page: StartPage,
    /// Abos: gesehene Videos ausblenden (hieß bis 0.6 "geladene ausblenden")
    #[serde(alias = "subs_hide_downloaded")]
    pub subs_hide_watched: bool,
    /// Abos: Videos nur für Kanalmitglieder ausblenden
    pub subs_hide_members: bool,
    /// Abos: Videos mit diesen Wörtern im Titel ausblenden (mit Komma getrennt)
    pub subs_hide_words: String,
    /// Reicht der Platz nicht, den Download anhalten, bis wieder genug frei ist
    pub wait_for_space: bool,
    /// Beim Schauen Stelle und Statistik alle x Minuten speichern; 0 = nur beim Schließen von mpv/Hyperbolic
    pub save_minutes: u64,
    /// Verbindungen pro Datei für aria2c (-x/-s, max. 16)
    pub aria2_connections: u32,
    pub filename_template: String,
    pub cookies_browser: String,
    /// Eigener Pfad zu yt-dlp (leer = automatisch)
    pub ytdlp_path: String,
    pub design: Design,
    /// Fenster schließen = in den Tray statt beenden
    pub close_to_tray: bool,
    /// Hinweis "läuft im Tray weiter" wurde schon gezeigt
    pub tray_hint_shown: bool,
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
            sponsor_actions: [
                ("sponsor", SbAction::Remove),
                ("selfpromo", SbAction::Remove),
                ("interaction", SbAction::Remove),
                ("intro", SbAction::Mark),
                ("outro", SbAction::Mark),
                ("preview", SbAction::Mark),
            ]
            .into_iter()
            .map(|(k, a)| (k.to_string(), a))
            .collect(),
            sponsor_precise_cuts: false,
            embed_metadata: true,
            embed_thumbnail: true,
            embed_chapters: true,
            embed_subs: false,
            sub_langs: "de,en".into(),
            download_playlists: false,
            max_parallel: 2,
            concurrent_fragments: 4,
            use_aria2: false,
            auto_update_ytdlp: true,
            notifications: true,
            resume_downloads: true,
            use_mpv: true,
            delete_watched: false,
            accent: crate::accent::DEFAULT.to_string(),
            subs_tiles: true,
            sidebar_slim: false,
            start_page: StartPage::Home,
            subs_hide_watched: false,
            subs_hide_members: true,
            subs_hide_words: String::new(),
            wait_for_space: true,
            save_minutes: 5,
            aria2_connections: 8,
            filename_template: "%(title)s [%(id)s].%(ext)s".into(),
            cookies_browser: String::new(),
            ytdlp_path: String::new(),
            design: Design::Dark,
            close_to_tray: true,
            tray_hint_shown: false,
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
            .and_then(|s| Self::parse(&s))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut cfg: Config = toml::from_str(text).ok()?;
        // Alte Versionen: ein Modus für alle angehakten Kategorien
        #[derive(Deserialize)]
        struct Legacy {
            sponsor_actions: Option<toml::Value>,
            sponsor_mode: Option<SponsorMode>,
            sponsor_categories: Option<Vec<String>>,
        }
        if let Ok(Legacy { sponsor_actions: None, sponsor_mode: Some(mode), sponsor_categories }) = toml::from_str(text) {
            cfg.sponsor_actions = sponsor_categories
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c, mode.action()))
                .collect();
        }
        // Bis 0.9 gab es nur dunkel an/aus
        #[derive(Deserialize)]
        struct LegacyDark {
            design: Option<toml::Value>,
            dark_mode: Option<bool>,
        }
        if let Ok(LegacyDark { design: None, dark_mode: Some(false) }) = toml::from_str(text) {
            cfg.design = Design::Light;
        }
        Some(cfg)
    }

    pub fn sb_action(&self, category: &str) -> SbAction {
        self.sponsor_actions.get(category).copied().unwrap_or_default()
    }

    /// Kategorien mit der gegebenen Aktion, in fester Reihenfolge
    pub fn sb_categories(&self, action: SbAction) -> Vec<&'static str> {
        SB_CATEGORIES.iter().map(|(k, _)| *k).filter(|k| self.sb_action(k) == action).collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_old_global_mode() {
        let cfg = Config::parse("sponsor_mode = \"Remove\"\nsponsor_categories = [\"sponsor\", \"intro\"]\n").unwrap();
        assert_eq!(cfg.sb_categories(SbAction::Remove), ["sponsor", "intro"]);
        assert!(cfg.sb_categories(SbAction::Mark).is_empty());
        let cfg = Config::parse("sponsor_mode = \"Off\"\nsponsor_categories = [\"sponsor\"]\n").unwrap();
        assert!(cfg.sb_categories(SbAction::Remove).is_empty());
    }

    #[test]
    fn old_hide_downloaded_becomes_hide_watched() {
        assert!(Config::parse("subs_hide_downloaded = true\n").unwrap().subs_hide_watched);
    }

    #[test]
    fn old_dark_mode_becomes_design() {
        assert_eq!(Config::parse("dark_mode = false\n").unwrap().design, Design::Light);
        assert_eq!(Config::parse("dark_mode = true\n").unwrap().design, Design::Dark);
        assert_eq!(Config::parse("dark_mode = false\ndesign = \"Grey\"\n").unwrap().design, Design::Grey);
        assert!(Config::parse("").unwrap().close_to_tray);
    }

    #[test]
    fn new_format_roundtrip() {
        let mut cfg = Config::default();
        cfg.sponsor_actions.insert("filler".into(), SbAction::Mark);
        let back = Config::parse(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back.sponsor_actions, cfg.sponsor_actions);
        assert_eq!(back.sb_categories(SbAction::Remove), ["sponsor", "selfpromo", "interaction"]);
    }
}
