//! Abspielen: mpv mit Warteschlange (über mpvs IPC-Socket), sonst Standard-Player.
//!
//! Erstes Video -> Hyperbolic startet mpv mit eigenem Steuer-Socket.
//! Jedes weitere Video, solange dieses mpv läuft -> `loadfile … append`
//! (hinten an die Playlist). Schließt du mpv, startet das nächste Video ein neues.
//!
//! Über denselben Socket liest ein Beobachter-Thread mit, wo mpv gerade steht:
//! daraus entstehen "gesehen" (ab 90 %) und "weiter an der letzten Stelle".

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Verhindert, dass zwei schnelle Klicks zwei mpv-Fenster starten. Hält außerdem fest,
/// ob das von Hyperbolic gestartete mpv noch läuft: Dann wartet ein weiterer Klick auf
/// dessen Socket (der erste Start kann einige Sekunden dauern), statt ein zweites zu starten.
static STARTED: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// Wie lange auf den Socket eines gerade gestarteten mpv gewartet wird
const START_TIMEOUT: Duration = Duration::from_secs(20);

/// Ab diesem Anteil gilt ein Video als gesehen (Abspann muss nicht laufen)
pub const WATCHED_AT: f64 = 0.9;

/// Wie oft der Beobachter mpv nach der Stelle fragt
const WATCH_INTERVAL: Duration = Duration::from_millis(500);

/// Hält der gerade aktive Beobachter: höchstens einer spricht mit mpv
static WATCHER: Mutex<()> = Mutex::new(());

/// Was beim Abspielen passiert (an die Oberfläche)
#[derive(Debug, Clone, PartialEq)]
pub enum Playback {
    /// Datei wurde an einen Player übergeben. `tracked`: mpv meldet die Stelle;
    /// beim Standard-Player erfahren wir nichts weiter.
    Started { file: PathBuf, key: String, tracked: bool },
    /// Aktuelle Stelle in Sekunden (nur bis das Video als gesehen gilt)
    Position { file: PathBuf, pos: f64, dur: f64 },
    /// Bis WATCHED_AT oder bis zum Ende gelaufen
    Finished { file: PathBuf },
    /// Nächstes Video oder mpv geschlossen
    Left { file: PathBuf, finished: bool },
    /// mpv ist beendet
    Closed,
}

/// Alles, was ein Abspielen-Knopf braucht
#[derive(Clone)]
pub struct Request {
    pub file: PathBuf,
    /// Unter welchem Schlüssel (Video-Link) Stelle und "gesehen" gespeichert werden
    pub key: String,
    /// Ab dieser Sekunde weiterspielen
    pub start: Option<f64>,
    pub use_mpv: bool,
    pub tx: Sender<Playback>,
}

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
    /// mpv hat den Befehl ausdrücklich abgelehnt
    Rejected,
}

/// Einen Befehl an mpv schicken; wartet kurz auf die Bestätigung, ohne davon abzuhängen.
fn send(sock: &Path, command: serde_json::Value) -> Sent {
    let Ok(mut stream) = UnixStream::connect(sock) else { return Sent::NotRunning };
    let msg = serde_json::json!({ "command": command, "request_id": 1 });
    if stream.write_all(format!("{msg}\n").as_bytes()).is_err() {
        return Sent::NotRunning;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    match wait_for_reply(stream) {
        Ok(false) => Sent::Rejected,
        _ => Sent::Delivered,
    }
}

/// `Ok(true)` = ausgeführt, `Ok(false)` = abgelehnt, `Err` = keine Antwort
fn wait_for_reply(stream: UnixStream) -> std::io::Result<bool> {
    // mpv schickt auch Ereignisse; auf die Antwort mit unserer request_id warten
    for line in BufReader::new(stream).lines() {
        let v: serde_json::Value = serde_json::from_str(&line?).unwrap_or_default();
        if v.get("request_id").and_then(|r| r.as_i64()) == Some(1) {
            return Ok(v.get("error").and_then(|e| e.as_str()) == Some("success"));
        }
    }
    Err(std::io::Error::other("mpv hat nicht geantwortet"))
}

fn enqueue(sock: &Path, file: &Path, start: Option<f64>) -> Sent {
    let path = file.to_string_lossy();
    // "append" statt "append-play": unser mpv beendet sich am Ende der Playlist (kein --idle),
    // läuft es also, spielt es etwas. append-play würde während des Ladens des ersten Videos
    // sofort zum neuen springen.
    let plain = serde_json::json!(["loadfile", path, "append"]);
    let sent = match start {
        // Benannte Argumente: die Reihenfolge hat sich mit mpv 0.38 geändert
        Some(s) => {
            let cmd = serde_json::json!({
                "name": "loadfile", "url": path, "flags": "append", "options": { "start": format!("{s:.1}") }
            });
            match send(sock, cmd) {
                Sent::Rejected => send(sock, plain), // dann eben von vorn
                sent => sent,
            }
        }
        None => send(sock, plain),
    };
    if sent == Sent::NotRunning {
        return Sent::NotRunning;
    }
    let name = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Kurzer Hinweis im mpv-Fenster; schlägt das fehl, ist es egal
    send(sock, serde_json::json!(["show-text", format!("Eingereiht: {name}"), 3000]));
    Sent::Delivered
}

/// Startet mpv; das Flag ist `true`, solange der Prozess läuft.
fn start_mpv(sock: &Path, file: &Path, start: Option<f64>) -> std::io::Result<Arc<AtomicBool>> {
    let _ = std::fs::remove_file(sock); // Reste eines beendeten mpv
    let mut cmd = Command::new("mpv");
    cmd.arg(format!("--input-ipc-server={}", sock.display())).args(["--force-window=immediate", "--keep-open=no"]);
    match start {
        // --{ … --}: gilt nur für diese Datei, nicht für später eingereihte
        Some(s) => cmd.arg("--{").arg(format!("--start={s:.1}")).arg(file).arg("--}"),
        None => cmd.arg("--").arg(file),
    };
    let mut child = cmd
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

impl Request {
    /// Blockierend; aus der Oberfläche über `play_in_background` aufrufen.
    pub fn play(&self) {
        let tracked = self.use_mpv && mpv_available() && self.play_mpv();
        if !tracked {
            system_open(&self.file);
        }
        let _ = self.tx.send(Playback::Started { file: self.file.clone(), key: self.key.clone(), tracked });
    }

    pub fn play_in_background(&self) {
        let req = self.clone();
        std::thread::spawn(move || req.play());
    }

    fn play_mpv(&self) -> bool {
        let (file, start) = (self.file.as_path(), self.start);
        let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
        let sock = socket_path();
        let mut queued = enqueue(&sock, file, start) != Sent::NotRunning;
        // Unser mpv läuft noch, ist aber noch nicht bereit (erster Start) -> abwarten, dann einreihen
        if !queued && let Some(running) = started.as_ref().filter(|r| r.load(Ordering::SeqCst)) {
            queued = wait_for_socket(&sock, running) && enqueue(&sock, file, start) != Sent::NotRunning;
        }
        if queued {
            watch(self.tx.clone(), false);
            return true;
        }
        match start_mpv(&sock, file, start) {
            Ok(running) => {
                // Socket abwarten, solange wir die Sperre halten: ein direkt folgender Klick reiht ein
                wait_for_socket(&sock, &running);
                *started = Some(running);
                watch(self.tx.clone(), true);
                true
            }
            Err(_) => false,
        }
    }
}

// ------------------------------------------------------------ Beobachter ----

/// Beobachtet mpv im Hintergrund. Läuft schon ein Beobachter, passiert nichts –
/// außer bei `fresh` (gerade neu gestartetes mpv): dann wird auf das Ende des alten gewartet.
/// Beim Programmstart aufgerufen, hängt sich das an ein noch laufendes mpv an.
pub fn watch(tx: Sender<Playback>, fresh: bool) {
    std::thread::spawn(move || {
        let _guard = if fresh {
            WATCHER.lock().unwrap_or_else(|e| e.into_inner())
        } else {
            match WATCHER.try_lock() {
                Ok(g) => g,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return,
            }
        };
        let mut tracker = Tracker::default();
        let mut failed = 0;
        // Ein gerade startendes mpv nimmt Verbindungen kurz an und trennt sie wieder ->
        // neu verbinden; erst wenn dauerhaft niemand antwortet, ist mpv wirklich zu.
        while failed < 5 {
            match UnixStream::connect(socket_path()) {
                Ok(stream) => {
                    let answered = observe(stream, &mut tracker, &tx);
                    for ev in tracker.left(false) {
                        let _ = tx.send(ev);
                    }
                    failed = if answered { 0 } else { failed + 1 };
                }
                Err(_) => failed += 1,
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let _ = tx.send(Playback::Closed);
    });
}

/// Fragt regelmäßig Datei, Stelle und Länge ab, bis mpv die Verbindung schließt.
/// `true`, wenn mpv mindestens einmal geantwortet hat.
fn observe(stream: UnixStream, tracker: &mut Tracker, tx: &Sender<Playback>) -> bool {
    let mut answered = false;
    let _ = observe_loop(stream, tracker, tx, &mut answered);
    answered
}

fn observe_loop(mut stream: UnixStream, tracker: &mut Tracker, tx: &Sender<Playback>, answered: &mut bool) -> std::io::Result<()> {
    let mut lines = BufReader::new(stream.try_clone()?).lines();
    // Den Pfad zweimal: hat er sich zwischendrin geändert, gehört die Stelle evtl. zum anderen Video
    const PROPS: [&str; 4] = ["path", "time-pos", "duration", "path"];
    loop {
        let mut query = String::new();
        for (id, prop) in PROPS.iter().enumerate() {
            query += &format!("{}\n", serde_json::json!({ "command": ["get_property", prop], "request_id": id + 1 }));
        }
        stream.write_all(query.as_bytes())?;
        let mut data: [serde_json::Value; 4] = Default::default();
        loop {
            let Some(line) = lines.next() else { return Ok(()) };
            let v: serde_json::Value = serde_json::from_str(&line?).unwrap_or_default();
            if v["event"] == "end-file" {
                for ev in tracker.left(v["reason"] == "eof") {
                    let _ = tx.send(ev);
                }
            }
            let Some(id) = v["request_id"].as_u64().filter(|id| (1..=4).contains(id) && v["event"].is_null()) else { continue };
            data[id as usize - 1] = v["data"].clone();
            if id == 4 {
                *answered = true;
                break;
            }
        }
        if let (Some(path), Some(pos), Some(dur)) = (data[0].as_str(), data[1].as_f64(), data[2].as_f64())
            && data[0] == data[3]
        {
            for ev in tracker.position(Path::new(path), pos, dur) {
                let _ = tx.send(ev);
            }
        }
        std::thread::sleep(WATCH_INTERVAL);
    }
}

/// Merkt sich das laufende Video und ob es schon als gesehen gemeldet wurde.
#[derive(Default)]
struct Tracker {
    current: Option<(PathBuf, bool)>,
}

impl Tracker {
    fn position(&mut self, path: &Path, pos: f64, dur: f64) -> Vec<Playback> {
        let mut out = vec![];
        if self.current.as_ref().is_some_and(|(p, _)| p != path) {
            out = self.left(false);
        }
        let (file, finished) = self.current.get_or_insert_with(|| (path.to_path_buf(), false));
        // Einmal gesehen bleibt gesehen, auch nach Zurückspulen
        if !*finished && dur > 0.0 {
            if pos / dur >= WATCHED_AT {
                *finished = true;
                out.push(Playback::Finished { file: file.clone() });
            } else {
                out.push(Playback::Position { file: file.clone(), pos, dur });
            }
        }
        out
    }

    fn left(&mut self, eof: bool) -> Vec<Playback> {
        let Some((file, finished)) = self.current.take() else { return vec![] };
        let mut out = vec![];
        if eof && !finished {
            out.push(Playback::Finished { file: file.clone() });
        }
        out.push(Playback::Left { file, finished: finished || eof });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_reports_position_finish_and_leave() {
        let (a, b) = (PathBuf::from("/v/a.mkv"), PathBuf::from("/v/b.mkv"));
        let mut t = Tracker::default();
        assert_eq!(t.position(&a, 30.0, 100.0), [Playback::Position { file: a.clone(), pos: 30.0, dur: 100.0 }]);
        assert_eq!(t.position(&a, 90.0, 100.0), [Playback::Finished { file: a.clone() }]);
        assert_eq!(t.position(&a, 95.0, 100.0), [], "nur einmal melden");
        assert_eq!(t.position(&a, 10.0, 100.0), [], "Zurückspulen ändert nichts");
        // Nächstes Video, das vorzeitig verlassen wird
        assert_eq!(t.position(&b, 1.0, 100.0), [
            Playback::Left { file: a.clone(), finished: true },
            Playback::Position { file: b.clone(), pos: 1.0, dur: 100.0 },
        ]);
        assert_eq!(t.left(false), [Playback::Left { file: b.clone(), finished: false }]);
        // Sehr kurzes Video: Ende erreicht, bevor 90 % gesehen wurden
        t.position(&b, 1.0, 3.0);
        assert_eq!(t.left(true), [Playback::Finished { file: b.clone() }, Playback::Left { file: b, finished: true }]);
        assert_eq!(t.left(true), []);
    }

    fn play(file: &Path, start: Option<f64>, tx: &Sender<Playback>) {
        Request { file: file.into(), key: "k".into(), start, use_mpv: true, tx: tx.clone() }.play();
    }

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
        let (tx, rx) = std::sync::mpsc::channel();
        // Zwei "Klicks" direkt hintereinander aus zwei Threads: darf nur EIN mpv starten
        let t1 = { let (a, tx) = (a.clone(), tx.clone()); std::thread::spawn(move || play(&a, None, &tx)) };
        std::thread::sleep(Duration::from_millis(50));
        let t2 = { let (b, tx) = (b.clone(), tx.clone()); std::thread::spawn(move || play(&b, Some(7.0), &tx)) };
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

        // Zweites Video startet an der gemerkten Stelle, das erste wird als verlassen gemeldet
        std::thread::sleep(Duration::from_millis(1500)); // Beobachter muss das erste gesehen haben
        send(&sock, serde_json::json!(["playlist-next"]));
        std::thread::sleep(Duration::from_secs(2));
        let events: Vec<Playback> = rx.try_iter().collect();
        println!("Ereignisse: {events:?}");
        assert!(events.contains(&Playback::Left { file: a.clone(), finished: false }));
        let first_b = events.iter().find_map(|e| match e { Playback::Position { file, pos, .. } if *file == b => Some(*pos), _ => None });
        assert!(first_b.is_some_and(|p| (6.5..10.0).contains(&p)), "{first_b:?}");

        // mpv vom Nutzer geschlossen -> nächstes Video startet ein neues mpv
        send(&sock, serde_json::json!(["quit"]));
        let t0 = Instant::now();
        while STARTED.lock().unwrap().as_ref().is_some_and(|r| r.load(Ordering::SeqCst)) {
            assert!(t0.elapsed() < Duration::from_secs(10), "mpv endet nicht");
            std::thread::sleep(Duration::from_millis(100));
        }
        play(&b, Some(5.0), &tx);
        std::thread::sleep(Duration::from_secs(1));
        assert!(get(&sock, "time-pos").as_f64().unwrap() >= 4.9);
        // --start darf nicht für später eingereihte Videos gelten
        play(&a, None, &tx);
        send(&sock, serde_json::json!(["playlist-next"]));
        std::thread::sleep(Duration::from_secs(1));
        assert!(get(&sock, "time-pos").as_f64().unwrap() < 4.0);
        let list = get(&sock, "playlist");
        println!("Nach Neustart: {list}");
        assert_eq!(list.as_array().unwrap().len(), 2);
        send(&sock, serde_json::json!(["quit"]));
    }
}
