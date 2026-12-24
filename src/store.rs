//! Dateien laden und speichern. Eine unlesbare Datei wird nie überschrieben, sondern beiseitegelegt
//! und gemeldet. Geschrieben wird erst daneben, dann umbenannt: nie steht eine halbe Datei da.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Beiseitegelegte Dateien, für den Hinweis beim Start
static DAMAGED: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);

/// `None`: Es gibt keine Datei, oder sie ist unlesbar
pub fn load<T>(path: &Path, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let text = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        text => text,
    };
    if let Some(v) = text.ok().and_then(|t| parse(&t)) {
        return Some(v);
    }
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
}
