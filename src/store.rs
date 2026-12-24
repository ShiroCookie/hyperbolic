//! Dateien laden und speichern. Eine unlesbare Datei wird nie überschrieben, sondern beiseitegelegt
//! und gemeldet. Geschrieben wird erst daneben, dann umbenannt: nie steht eine halbe Datei da.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Beiseitegelegte Dateien, für den Hinweis beim Start
static DAMAGED: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);

/// Vorhanden, aber nicht zu öffnen (Rechte, Lesefehler) – samt Grund. Sie kann heil sein, darum bleibt sie
/// liegen, und `write` rührt sie bis zum nächsten Start nicht an.
static LOCKED: Mutex<Vec<(PathBuf, String)>> = Mutex::new(vec![]);

pub fn locked() -> Vec<(PathBuf, String)> {
    LOCKED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn is_locked(path: &Path) -> bool {
    locked().iter().any(|(p, _)| p == path)
}

/// Bis zum nächsten Start nicht mehr schreiben
pub fn lock(path: &Path, why: &str) {
    if !is_locked(path) {
        crate::log::push(crate::log::Level::Error, "Hyperbolic", &format!("{} wird nicht angerührt: {why}", path.display()));
        LOCKED.lock().unwrap_or_else(|e| e.into_inner()).push((path.to_path_buf(), why.into()));
    }
}

/// Die Datei hinter einem Link, z. B. in einem Dotfiles-Ordner. Auch wenn es sie (noch) nicht gibt.
fn target(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).or_else(|_| std::fs::read_link(path).map(|l| path.parent().unwrap_or(Path::new("")).join(l))).unwrap_or_else(|_| path.to_path_buf())
}

/// `None`: Es gibt keine Datei, oder sie ist unlesbar
pub fn load<T>(path: &Path, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        // Kein Text: der Inhalt ist kaputt
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => None,
        Err(e) => {
            lock(path, &e.to_string());
            return None;
        }
        Ok(text) => Some(text),
    };
    if let Some(v) = text.and_then(|t| parse(&t)) {
        return Some(v);
    }
    let path = &target(path);
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".defekt-{}", crate::stats::now()));
    let aside = PathBuf::from(aside);
    let shown = if std::fs::rename(path, &aside).is_ok() { aside } else { path.to_path_buf() };
    crate::log::push(crate::log::Level::Error, "Hyperbolic", &format!("{} ist nicht lesbar, aufgehoben als {}", path.display(), shown.display()));
    DAMAGED.lock().unwrap_or_else(|e| e.into_inner()).push(shown);
    None
}

pub fn json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    load(path, |t| serde_json::from_str(t).ok())
}

/// Seit dem letzten Aufruf beiseitegelegt
pub fn take_damaged() -> Vec<PathBuf> {
    std::mem::take(&mut DAMAGED.lock().unwrap_or_else(|e| e.into_inner()))
}

/// `private`: nur für den Nutzer lesbar
pub fn write(path: &Path, text: &str, private: bool) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if is_locked(path) {
        return Err(std::io::Error::other("Die vorhandene Datei ist nicht lesbar und bleibt unangetastet"));
    }
    let path = &target(path);
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // Neu anlegen, sonst behielte ein Rest seine Rechte
    let _ = std::fs::remove_file(&tmp);
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(if private { 0o600 } else { 0o666 }).open(&tmp)?;
        if !private && let Ok(old) = std::fs::metadata(path) {
            f.set_permissions(old.permissions())?;
        }
        f.write_all(text.as_bytes())?;
        // Erst wirklich auf der Platte, dann umbenennen: hält auch einen Stromausfall aus
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_files_are_kept() {
        let dir = std::env::temp_dir().join(format!("hyp-store-{}", std::process::id()));
        let p = dir.join("x.json");
        assert_eq!(json::<Vec<u32>>(&p), None);
        write(&p, "[1,2]", true).unwrap();
        assert_eq!(json::<Vec<u32>>(&p), Some(vec![1, 2]));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        for bad in [&b"[1,"[..], &[0, 159, 146]] {
            std::fs::write(&p, bad).unwrap();
            assert_eq!(json::<Vec<u32>>(&p), None);
            assert!(!p.exists());
            let aside = take_damaged().into_iter().find(|a| a.starts_with(&dir)).unwrap();
            assert_eq!(std::fs::read(aside).unwrap(), bad);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn links_and_permissions_stay() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("hyp-link-{}", std::process::id()));
        let (real, link) = (dir.join("dotfiles/x.toml"), dir.join("x.toml"));
        std::fs::create_dir_all(&dir).unwrap();
        symlink("dotfiles/x.toml", &link).unwrap();
        // Auch wenn das Ziel noch fehlt
        write(&link, "1", false).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        write(&link, "2", false).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "2");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files_that_cannot_be_opened_stay() {
        // Ein Ordner lässt sich nie als Datei lesen, auch nicht als root
        let p = std::env::temp_dir().join(format!("hyp-locked-{}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        assert_eq!(json::<Vec<u32>>(&p), None);
        assert!(p.is_dir() && is_locked(&p) && write(&p, "[]", false).is_err());
        std::fs::remove_dir_all(p).unwrap();
    }
}
