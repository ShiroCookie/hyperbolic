//! Abspielen: mpv mit Warteschlange (über mpvs IPC-Socket), sonst Standard-Player.
//!
//! Erstes Video -> Hyperbolic startet mpv mit eigenem Steuer-Socket.
//! Jedes weitere Video, solange dieses mpv läuft -> `loadfile … append`
//! (hinten an die Playlist). Schließt du mpv, startet das nächste Video ein neues.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Verhindert, dass zwei schnelle Klicks zwei mpv-Fenster starten. Hält außerdem fest,
/// ob das von Hyperbolic gestartete mpv noch läuft: Dann wartet ein weiterer Klick auf
/// dessen Socket (der erste Start kann einige Sekunden dauern), statt ein zweites zu starten.
static STARTED: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// Wie lange auf den Socket eines gerade gestarteten mpv gewartet wird
const START_TIMEOUT: Duration = Duration::from_secs(20);

pub fn mpv_available() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("mpv").is_file()))
}

/// Socket des von Hyperbolic gestarteten mpv. `HYPERBOLIC_MPV_SOCKET` nur für Tests.
fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HYPERBOLIC_MPV_SOCKET") {
        return PathBuf::from(p);
    }
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("hyperbolic-mpv.sock")
}

/// Ergebnis eines Befehls an mpv
#[derive(Debug, PartialEq)]
enum Sent {
    /// Kein mpv erreichbar (Socket fehlt oder niemand hört zu)
    NotRunning,
    /// Befehl wurde übergeben (bestätigt oder nicht). Nicht wiederholen, sonst landet
    /// ein Video doppelt in der Playlist, wenn mpv nur langsam antwortet.
    Delivered,
}

/// Einen Befehl an mpv schicken; wartet kurz auf die Bestätigung, ohne davon abzuhängen.
fn send(sock: &Path, command: serde_json::Value) -> Sent {
    let Ok(mut stream) = UnixStream::connect(sock) else { return Sent::NotRunning };
    let msg = serde_json::json!({ "command": command, "request_id": 1 });
    if stream.write_all(format!("{msg}\n").as_bytes()).is_err() {
        return Sent::NotRunning;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = wait_for_reply(stream);
    Sent::Delivered
}

fn wait_for_reply(stream: UnixStream) -> std::io::Result<()> {
    // mpv schickt auch Ereignisse; auf die Antwort mit unserer request_id warten
    for line in BufReader::new(stream).lines() {
        let v: serde_json::Value = serde_json::from_str(&line?).unwrap_or_default();
        if v.get("request_id").and_then(|r| r.as_i64()) == Some(1) {
            return match v.get("error").and_then(|e| e.as_str()) {
                Some("success") => Ok(()),
                other => Err(std::io::Error::other(format!("mpv: {}", other.unwrap_or("?")))),
            };
        }
    }
    Err(std::io::Error::other("mpv hat nicht geantwortet"))
}

fn enqueue(sock: &Path, file: &Path) -> Sent {
    let path = file.to_string_lossy();
    // "append" statt "append-play": unser mpv beendet sich am Ende der Playlist (kein --idle),
    // läuft es also, spielt es etwas. append-play würde während des Ladens des ersten Videos
    // sofort zum neuen springen.
    if send(sock, serde_json::json!(["loadfile", path, "append"])) == Sent::NotRunning {
        return Sent::NotRunning;
    }
    let name = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Kurzer Hinweis im mpv-Fenster; schlägt das fehl, ist es egal
    send(sock, serde_json::json!(["show-text", format!("Eingereiht: {name}"), 3000]));
    Sent::Delivered
}

/// Startet mpv; das Flag ist `true`, solange der Prozess läuft.
fn start_mpv(sock: &Path, file: &Path) -> std::io::Result<Arc<AtomicBool>> {
    let _ = std::fs::remove_file(sock); // Reste eines beendeten mpv
    let mut child = Command::new("mpv")
        .arg(format!("--input-ipc-server={}", sock.display()))
        .args(["--force-window=immediate", "--keep-open=no", "--"])
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Eigene Prozessgruppe: mpv läuft weiter, wenn Hyperbolic beendet wird
        .process_group(0)
        .spawn()?;
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    // Auf das Ende warten (räumt den Prozess ab) und dann als beendet markieren
    std::thread::spawn(move || {
        let _ = child.wait();
        flag.store(false, Ordering::SeqCst);
    });
    Ok(running)
}

/// Wartet, bis mpv den Socket annimmt – höchstens bis `deadline` oder bis mpv endet.
fn wait_for_socket(sock: &Path, running: &AtomicBool) -> bool {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline && running.load(Ordering::SeqCst) {
        if UnixStream::connect(sock).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn system_open(file: &Path) {
    let _ = Command::new("xdg-open").arg(file).stdin(Stdio::null()).spawn();
}

/// Blockierend; aus der Oberfläche über `play_in_background` aufrufen.
pub fn play(file: &Path, use_mpv: bool) {
    if !use_mpv || !mpv_available() {
        system_open(file);
        return;
    }
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    let sock = socket_path();
    if enqueue(&sock, file) == Sent::Delivered {
        return;
    }
    // Unser mpv läuft noch, ist aber noch nicht bereit (erster Start) -> abwarten, dann einreihen
    if let Some(running) = started.as_ref().filter(|r| r.load(Ordering::SeqCst))
        && wait_for_socket(&sock, running)
        && enqueue(&sock, file) == Sent::Delivered
    {
        return;
    }
    match start_mpv(&sock, file) {
        Ok(running) => {
            // Socket abwarten, solange wir die Sperre halten: ein direkt folgender Klick reiht ein
            wait_for_socket(&sock, &running);
            *started = Some(running);
        }
        Err(_) => system_open(file),
    }
}

pub fn play_in_background(file: PathBuf, use_mpv: bool) {
    std::thread::spawn(move || play(&file, use_mpv));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(sock: &Path, prop: &str) -> serde_json::Value {
        // Ein gerade startendes mpv kann die erste Verbindung kurz abweisen -> erneut fragen
        for _ in 0..10 {
            if let Ok(mut s) = UnixStream::connect(sock) {
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let req = serde_json::json!({"command": ["get_property", prop], "request_id": 7});
                if s.write_all(format!("{req}\n").as_bytes()).is_ok() {
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                        if v["request_id"] == 7 {
                            return v["data"].clone();
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        panic!("keine Antwort");
    }

    /// Braucht mpv und ein Display: HYP_VIDEO1=… HYP_VIDEO2=… cargo test mpv_queue -- --ignored
    #[test]
    #[ignore]
    fn mpv_queue() {
        let sock = std::env::temp_dir().join(format!("hyp-mpv-test-{}.sock", std::process::id()));
        unsafe { std::env::set_var("HYPERBOLIC_MPV_SOCKET", &sock) };
        let (a, b) = (PathBuf::from(std::env::var("HYP_VIDEO1").unwrap()), PathBuf::from(std::env::var("HYP_VIDEO2").unwrap()));
        // Zwei "Klicks" direkt hintereinander aus zwei Threads: darf nur EIN mpv starten
        let t1 = { let a = a.clone(); std::thread::spawn(move || play(&a, true)) };
        std::thread::sleep(Duration::from_millis(50));
        let t2 = { let b = b.clone(); std::thread::spawn(move || play(&b, true)) };
        t1.join().unwrap();
        t2.join().unwrap();
        // Warten, bis mpv wirklich abspielt; dann muss das ERSTE Video laufen
        let t0 = Instant::now();
        let list = loop {
            let l = get(&sock, "playlist");
            if l.as_array().unwrap().iter().any(|e| e["current"] == true) || t0.elapsed() > Duration::from_secs(10) {
                break l;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        println!("Playlist: {list}");
        assert_eq!(list[0]["current"], true, "erstes Video muss weiterlaufen");
        let files: Vec<String> = list.as_array().unwrap().iter().map(|e| e["filename"].as_str().unwrap().to_string()).collect();
        assert_eq!(files, [a.to_string_lossy(), b.to_string_lossy()]);

        // mpv vom Nutzer geschlossen -> nächstes Video startet ein neues mpv
        send(&sock, serde_json::json!(["quit"]));
        let t0 = Instant::now();
        while STARTED.lock().unwrap().as_ref().is_some_and(|r| r.load(Ordering::SeqCst)) {
            assert!(t0.elapsed() < Duration::from_secs(10), "mpv endet nicht");
            std::thread::sleep(Duration::from_millis(100));
        }
        play(&b, true);
        let list = get(&sock, "playlist");
        println!("Nach Neustart: {list}");
        assert_eq!(list.as_array().unwrap().len(), 1);
        send(&sock, serde_json::json!(["quit"]));
    }
}
