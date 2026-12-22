//! Sicherung in einer Datei: Einstellungen, Abos (samt gesehen, Stellen, Merkliste) und Statistik.
//! Videos, Download-Liste und Browser-Cookies gehören nicht dazu.

use crate::{config::Config, stats::Stats, subs::Subs};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
struct File {
    app: String,
    format: u32,
    version: String,
    created: u64,
    /// Inhalt von config.toml
    config: String,
    subs: Subs,
    stats: Stats,
}

#[derive(Clone)]
pub struct Backup {
    pub created: u64,
    pub config: Config,
    pub subs: Subs,
    pub stats: Stats,
}

pub fn to_json(cfg: &Config, subs: &Subs, stats: &Stats) -> Result<String, String> {
    let file = File {
        app: "hyperbolic".into(),
        format: FORMAT,
        version: env!("CARGO_PKG_VERSION").into(),
        created: crate::stats::now(),
        config: toml::to_string_pretty(cfg).map_err(|e| e.to_string())?,
        subs: subs.clone(),
        stats: stats.clone(),
    };
    serde_json::to_string_pretty(&file).map_err(|e| e.to_string())
}

pub fn parse(json: &str) -> Result<Backup, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| "Das ist kein Hyperbolic-Backup.".to_string())?;
    if v["app"] != "hyperbolic" {
        return Err("Das ist kein Hyperbolic-Backup.".into());
    }
    if v["format"].as_u64().is_none_or(|f| f > FORMAT as u64) {
        return Err("Das Backup stammt aus einer neueren Hyperbolic-Version.".into());
    }
    let f: File = serde_json::from_value(v).map_err(|e| format!("Das Backup ist beschädigt: {e}"))?;
    let config = Config::parse(&f.config).ok_or("Die Einstellungen im Backup sind beschädigt.")?;
    Ok(Backup { created: f.created, config, subs: f.subs, stats: f.stats })
}

/// Hierhin wandert der bisherige Stand, bevor eine Sicherung ihn ersetzt
pub fn safety_path() -> PathBuf {
    Subs::path().with_file_name("vor-wiederherstellung.json")
}

/// Erst Temp-Datei, dann umbenennen: eine vorhandene Datei bleibt bei Fehlern heil
pub fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut cfg = Config::default();
        cfg.accent = "#123456".into();
        let mut subs = Subs::default();
        subs.set_watched("https://youtu.be/dQw4w9WgXcQ", true);
        let b = parse(&to_json(&cfg, &subs, &Stats::default()).unwrap()).unwrap();
        assert_eq!(b.config.accent, "#123456");
        assert!(b.subs.is_watched("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    }

    #[test]
    fn foreign_or_newer_files_are_refused() {
        assert!(parse("hallo").is_err());
        assert!(parse(r#"{"subs":[]}"#).is_err());
        assert!(parse(r#"{"app":"hyperbolic","format":99}"#).err().unwrap().contains("neueren"));
        assert!(parse(r#"{"app":"hyperbolic","format":1}"#).err().unwrap().contains("beschädigt"));
    }
}
