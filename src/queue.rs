//! Download-Liste über Neustarts hinweg (~/.local/share/hyperbolic/queue.json).

use crate::config::{Quality, SbAction};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SavedState {
    /// Wartend oder unterbrochen (lief beim Beenden noch) -> wird fortgesetzt
    Queued,
    Done,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedJob {
    pub url: String,
    pub title: Option<String>,
    pub quality: Quality,
    pub state: SavedState,
    #[serde(default)]
    pub files: Vec<PathBuf>,
    #[serde(default)]
    pub sb_actions: BTreeMap<String, SbAction>,
    /// Wann der Download fertig wurde (Unix-Zeit)
    #[serde(default)]
    pub finished_at: Option<u64>,
}

pub fn path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hyperbolic")
        .join("queue.json")
}

pub fn load() -> Vec<SavedJob> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Bereitet die gespeicherte Liste für den Start auf:
/// fertige Einträge ohne Datei (z. B. RAM-Disk nach Neustart) fallen weg;
/// unterbrochene werden fortgesetzt oder, wenn das abgeschaltet ist, als abgebrochen markiert.
pub fn restore(saved: Vec<SavedJob>, resume: bool) -> Vec<SavedJob> {
    saved
        .into_iter()
        .filter(|j| j.state != SavedState::Done || j.files.iter().any(|f| f.exists()))
        .map(|mut j| {
            if j.state == SavedState::Queued && !resume {
                j.state = SavedState::Cancelled;
            }
            j
        })
        .collect()
}

/// Schreibt nur, wenn sich etwas geändert hat. `last` merkt sich den zuletzt
/// geschriebenen Inhalt, damit der 150-ms-Takt nicht ständig auf die Platte schreibt.
pub fn save_if_changed(jobs: &[SavedJob], last: &mut String) {
    let Ok(json) = serde_json::to_string_pretty(jobs) else { return };
    if json == *last {
        return;
    }
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Erst Temp-Datei, dann umbenennen: kein halbes JSON bei Absturz
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, &json).is_ok() && std::fs::rename(&tmp, &p).is_ok() {
        *last = json;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(state: SavedState, files: Vec<PathBuf>) -> SavedJob {
        SavedJob { url: "https://x".into(), title: None, quality: Quality::Best, state, files, sb_actions: BTreeMap::new(), finished_at: None }
    }

    #[test]
    fn restore_drops_missing_files_and_handles_resume() {
        let existing = std::env::temp_dir().join(format!("hyp-q-{}", std::process::id()));
        std::fs::write(&existing, b"x").unwrap();
        let saved = vec![
            job(SavedState::Done, vec![existing.clone()]),
            job(SavedState::Done, vec![PathBuf::from("/gibt/es/nicht.mkv")]),
            job(SavedState::Queued, vec![]),
            job(SavedState::Failed("x".into()), vec![]),
        ];
        let r = restore(saved.clone(), true);
        assert_eq!(r.len(), 3);
        assert_eq!(r[1].state, SavedState::Queued);
        let r = restore(saved, false);
        assert_eq!(r[1].state, SavedState::Cancelled);
        let _ = std::fs::remove_file(existing);
    }

    #[test]
    fn old_entries_without_optional_fields_load() {
        let j: SavedJob = serde_json::from_str(r#"{"url":"https://x","title":null,"quality":"P1080","state":"Queued"}"#).unwrap();
        assert_eq!(j.quality, Quality::P1080);
        assert!(j.files.is_empty());
    }
}
