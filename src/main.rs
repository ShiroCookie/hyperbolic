mod accent;
mod activation;
mod backup;
mod config;
mod home;
mod jobs;
mod launch;
mod log;
mod notify;
mod playback;
mod player;
mod queue;
mod server;
mod settings;
mod stats;
mod stats_page;
mod store;
mod subs;
mod subs_page;
mod sync;
mod sync_page;
mod tray;
mod ytdlp;

use config::{COOKIE_BROWSERS, Config, Container, Design, Quality, StartPage, SB_CATEGORIES, SbAction};
use std::collections::BTreeMap;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::*;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::*;
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder;
use std::sync::atomic::{AtomicBool, Ordering};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use ytdlp::{Event, ToolStatus};

type Choice = Entity<SelectState<SearchableVec<SharedString>>>;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Home,
    Downloads,
    Subs,
    Stats,
    Settings,
}

#[derive(Clone, PartialEq)]
enum JobState {
    Queued,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

impl JobState {
    /// Laufende Downloads werden als "wartend" gespeichert und beim nächsten Start fortgesetzt
    fn to_saved(&self) -> queue::SavedState {
        match self {
            JobState::Queued | JobState::Running => queue::SavedState::Queued,
            JobState::Done => queue::SavedState::Done,
            JobState::Failed(e) => queue::SavedState::Failed(e.clone()),
            JobState::Cancelled => queue::SavedState::Cancelled,
        }
    }
}

/// Gruppe "Protokoll" in den Einstellungen
/// Das System möchte, dass wir uns beenden (SIGTERM & Co.)
static TERMINATE: AtomicBool = AtomicBool::new(false);

extern "C" fn on_terminate(_: libc::c_int) {
    TERMINATE.store(true, Ordering::Relaxed);
}

const LOG_TAB: usize = 7;
/// So oft wird ohne eigene Änderungen nachgesehen, ob es Neues von anderen Geräten gibt
const SYNC_EVERY: Duration = Duration::from_secs(5 * 60);
/// Videos je "Seite" in den Abos: alle auf einmal zu zeichnen wird bei vielen Kanälen zäh
const SUBS_PAGE: usize = 60;
/// So viele Zeilen zeigt die Ansicht; "Kopieren" nimmt alle
const LOG_SHOWN: usize = 300;

/// Hinweis oben in der Download-Liste (z. B. "Schon heruntergeladen")
#[derive(Default)]
struct Notice {
    text: String,
    /// Rot, steht länger und führt zum Protokoll
    error: bool,
    file: Option<PathBuf>,
    /// Video-Link, um es beim Abspielen als gesehen zu merken
    url: String,
    /// YouTube will eine Anmeldung: diesen Stream mit Firefox-Cookies neu starten
    login_retry: Option<String>,
    /// Gerade als gesehen markierte Videos (für "Rückgängig")
    undo: Vec<(String, Option<subs::Progress>)>,
}

/// Schlüssel für "gesehen" und die gemerkte Stelle: der Video-Link. Enthält ein Auftrag
/// mehrere Videos (Playlist), zählt jede Datei für sich.
fn media_key(url: &str, files: &[PathBuf], file: &Path) -> String {
    if files.len() > 1 { format!("file://{}", file.display()) } else { url.to_string() }
}

/// Reicht der Platz? Beim Zusammenführen (und beim Schneiden) liegt das Video kurz
/// doppelt auf der Platte, deshalb zählt die Größe zweimal.
fn space_need(size: u64, others: u64) -> u64 {
    size.saturating_mul(2).saturating_add(others)
}

fn space_shortage(size: u64, others: u64, free: u64) -> Option<String> {
    let need = space_need(size, others);
    (need > free).then(|| {
        format!("Platz reicht evtl. nicht: braucht zeitweise ~{}, frei sind {}", stats::fmt_bytes(need), stats::fmt_bytes(free))
    })
}

/// So lange bleiben die Video-Links von YouTube sicher gültig; danach neu anfragen
const MAX_PAUSE: Duration = Duration::from_secs(2 * 60 * 60);

struct Job {
    id: usize,
    url: String,
    title: Option<String>,
    quality: Quality,
    state: JobState,
    fraction: Option<f32>,
    speed: Option<f64>,
    eta: Option<u64>,
    phase: String,
    files: Vec<PathBuf>,
    pid: Option<u32>,
    /// SponsorBlock-Einstellungen beim Start (für die Statistik)
    sb_actions: BTreeMap<String, SbAction>,
    /// Wann der Download fertig wurde (Unix-Zeit)
    finished_at: Option<u64>,
    /// Erwartete Größe laut yt-dlp
    size: Option<u64>,
    space_warning: Option<String>,
    /// Angehalten, bis genug Platz frei ist
    paused: Option<Instant>,
    /// "Trotzdem laden" gewählt
    ignore_space: bool,
}

impl Job {
    /// Was der laufende Download voraussichtlich noch an Platz braucht
    fn space_left_to_use(&self) -> u64 {
        let active = self.state == JobState::Running && self.paused.is_none();
        self.size.filter(|_| active).map_or(0, |s| (s as f64 * (2.0 - self.fraction.unwrap_or(0.0) as f64)) as u64)
    }
}

/// Eingabefelder und Auswahllisten. Sie gehören zu einem Fenster und werden neu
/// angelegt, wenn es aus dem Tray wieder aufgeht.
struct Ui {
    url_input: Entity<InputState>,
    quality_override: Choice,
    dir_input: Entity<InputState>,
    template_input: Entity<InputState>,
    subs_input: Entity<InputState>,
    ytdlp_input: Entity<InputState>,
    sync_url: Entity<InputState>,
    sync_key: Entity<InputState>,
    sync_name: Entity<InputState>,
    quality_select: Choice,
    container_select: Choice,
    parallel_select: Choice,
    fragments_select: Choice,
    aria2_select: Choice,
    cookies_select: Choice,
    sub_input: Entity<InputState>,
    /// Suche in den Abos
    sub_search: Entity<InputState>,
    /// Stichwörter für den gewählten Kanal / für alle
    sub_words: Entity<InputState>,
    hide_words: Entity<InputState>,
    accent_input: Entity<InputState>,
    _subs: Vec<Subscription>,
}

impl Ui {
    fn new(cfg: &Config, sync: &sync::Sync, window: &mut Window, cx: &mut Context<HyperApp>) -> Self {
        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Link einfügen – oder einfach Strg+V im Fenster")
        });
        let sub_input = cx.new(|cx| InputState::new(window, cx).placeholder("Kanal abonnieren – z. B. youtube.com/@kanalname"));
        let sub_search = cx.new(|cx| InputState::new(window, cx).placeholder("Titel oder Kanal suchen"));
        let sub_words = cx.new(|cx| InputState::new(window, cx).placeholder("Stichwörter mit Komma, z. B. Podcast, Livestream"));
        let accent_input = cx.new(|cx| InputState::new(window, cx).placeholder("#7c5cff").default_value(cfg.accent.clone()));
        let text = |v: String, ph: &'static str, window: &mut Window, cx: &mut Context<HyperApp>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
        };
        let dir_input = text(cfg.output_dir.to_string_lossy().into(), "Zielordner", window, cx);
        let template_input = text(cfg.filename_template.clone(), "%(title)s [%(id)s].%(ext)s", window, cx);
        let hide_words = text(cfg.subs_hide_words.clone(), "z. B. Podcast, Livestream", window, cx);
        let subs_input = text(cfg.sub_langs.clone(), "de,en", window, cx);
        let sync_url = text(sync.url.clone(), "http://homelab:8080", window, cx);
        let sync_key = cx.new(|cx| InputState::new(window, cx).placeholder("Zugangsschlüssel").default_value(sync.key.clone()).masked(true));
        let sync_name = text(sync.name.clone(), "PC", window, cx);
        let ytdlp_input = text(cfg.ytdlp_path.clone(), "leer = automatisch", window, cx);

        let q_labels: Vec<&str> = Quality::ALL.iter().map(|q| q.label()).collect();
        let mut o_labels = vec!["Standard"];
        o_labels.extend(&q_labels);
        let quality_override = choice(&o_labels, 0, window, cx);
        let quality_select = choice(&q_labels, index_of(&Quality::ALL, &cfg.quality), window, cx);
        let c_labels: Vec<&str> = Container::ALL.iter().map(|c| c.label()).collect();
        let container_select = choice(&c_labels, index_of(&Container::ALL, &cfg.container), window, cx);
        let parallel_select = choice(&["1", "2", "3", "4", "6"], index_of(&[1, 2, 3, 4, 6], &cfg.max_parallel), window, cx);
        let fragments_select = choice(&["1 (aus)", "2", "4", "8", "16"], index_of(&[1, 2, 4, 8, 16], &cfg.concurrent_fragments), window, cx);
        let aria2_select = choice(&["4", "8", "16"], index_of(&[4, 8, 16], &cfg.aria2_connections), window, cx);
        let b_labels: Vec<&str> = COOKIE_BROWSERS.iter().map(|b| if b.is_empty() { "Keine" } else { b }).collect();
        let cookies_select = choice(&b_labels, index_of(&COOKIE_BROWSERS, &cfg.cookies_browser.as_str()), window, cx);

        let mut subs = vec![
            cx.subscribe_in(&url_input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.add_from_input(window, cx);
                }
            }),
        ];
        subs.push(cx.subscribe_in(&sub_input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                this.add_sub(window, cx);
            }
        }));
        subs.push(cx.subscribe_in(&sub_search, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe_in(&sub_words, window, |this, input, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                let v = input.read(cx).value().to_string();
                if let Some(s) = this.subs.subs.iter_mut().find(|s| Some(&s.url) == this.sub_filter.as_ref())
                    && s.hide_words != v
                {
                    s.hide_words = v;
                    this.subs.save();
                    cx.notify();
                }
            }
        }));
        subs.push(cx.subscribe_in(&accent_input, window, |this, input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::Change) {
                let v = input.read(cx).value().to_string();
                if accent::parse(&v).is_some() {
                    this.set_accent(&v, window, cx);
                }
            }
        }));
        // Texteingaben in den Einstellungen
        let text_fields: [(&Entity<InputState>, fn(&mut Config, String)); 5] = [
            (&hide_words, |c, v| c.subs_hide_words = v),
            (&dir_input, |c, v| c.output_dir = PathBuf::from(v)),
            (&template_input, |c, v| c.filename_template = v),
            (&subs_input, |c, v| c.sub_langs = v),
            (&ytdlp_input, |c, v| c.ytdlp_path = v),
        ];
        for (input, set) in text_fields {
            subs.push(cx.subscribe_in(input, window, move |this, input, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    let v = input.read(cx).value().to_string();
                    set(&mut this.cfg, v);
                    this.cfg.save();
                }
            }));
        }
        // Auswahlfelder
        let selects: [(&Choice, fn(&mut Config, usize)); 6] = [
            (&quality_select, |c, i| c.quality = Quality::ALL[i]),
            (&container_select, |c, i| c.container = Container::ALL[i]),
            (&parallel_select, |c, i| c.max_parallel = [1, 2, 3, 4, 6][i]),
            (&fragments_select, |c, i| c.concurrent_fragments = [1, 2, 4, 8, 16][i]),
            (&aria2_select, |c, i| c.aria2_connections = [4, 8, 16][i]),
            (&cookies_select, |c, i| c.cookies_browser = COOKIE_BROWSERS[i].to_string()),
        ];
        for (sel, set) in selects {
            subs.push(cx.subscribe_in(sel, window, move |this, sel, ev: &SelectEvent<SearchableVec<SharedString>>, _, cx| {
                let SelectEvent::Confirm(Some(_)) = ev else { return };
                if let Some(ix) = sel.read(cx).selected_index(cx) {
                    set(&mut this.cfg, ix.row);
                    this.cfg.save();
                    cx.notify();
                }
            }));
        }

        Self {
            url_input,
            quality_override,
            dir_input,
            template_input,
            subs_input,
            ytdlp_input,
            sync_url,
            sync_key,
            sync_name,
            quality_select,
            container_select,
            parallel_select,
            fragments_select,
            aria2_select,
            cookies_select,
            sub_input,
            sub_search,
            sub_words,
            hide_words,
            accent_input,
            _subs: subs,
        }
    }
}

struct HyperApp {
    ui: Ui,
    /// Was mpv gerade spielt (Leiste unten)
    now: Option<player::Now>,
    /// Gewählte Gruppe in den Einstellungen
    settings_tab: usize,
    /// Zuletzt gezeichneter Stand des Protokolls
    log_seen: u64,
    /// Eingabefeld "Kanal abonnieren" aufgeklappt
    sub_add_open: bool,
    /// Offenes Fenster; `None` = nur im Tray
    window: Option<AnyWindowHandle>,
    /// Größe beim letzten Schließen
    last_size: Option<gpui_kit::Size<Pixels>>,
    tray: Option<tray::Tray>,
    tray_tx: Sender<tray::Click>,
    tray_rx: Receiver<tray::Click>,
    cfg: Config,
    page: Page,
    jobs: Vec<Job>,
    next_id: usize,
    tx: Sender<(usize, Event)>,
    rx: Receiver<(usize, Event)>,
    /// Aufträge vom Browser-Add-on
    browser_rx: Receiver<server::Request>,
    /// Meldungen des Players: Stelle, zu Ende gesehen, geschlossen
    played_tx: Sender<player::Playback>,
    played_rx: Receiver<player::Playback>,
    /// Dateien, die gerade in mpv laufen oder eingereiht sind -> Schlüssel (`media_key`)
    playing: BTreeMap<PathBuf, String>,
    /// Gemerkte Stelle noch nicht auf der Platte / wann zuletzt gespeichert
    progress_dirty: bool,
    /// Pause oder nächstes Video: nicht auf den Speicherabstand warten
    save_soon: bool,
    /// Wann mpv sich zuletzt gemeldet hat
    now_at: Option<Instant>,
    progress_saved: Instant,
    /// Fehlermeldung, falls die lokale Schnittstelle nicht starten konnte
    server_error: Option<String>,
    /// Startmenü-Eintrag / hyperbolic://-Links
    integration: Option<launch::Integration>,
    tools: Option<ToolStatus>,
    updating: bool,
    update_msg: Option<String>,
    stats: stats::Stats,
    confirm_reset: bool,
    /// Nach den laufenden Downloads automatisch beenden
    quit_when_done: bool,
    /// Zuletzt gespeicherter Stand der Download-Liste (queue.json)
    queue_saved: String,
    notice: Option<Notice>,
    /// System-yt-dlp ist veraltet: (installiert, aktuell)
    ytdlp_outdated: Option<(String, String)>,
    /// Abos und ihre Videos
    subs: subs::Subs,
    /// Abfrage läuft (Aktualisieren oder neues Abo)
    subs_busy: bool,
    subs_error: Option<String>,
    /// Die Abfrage scheiterte an der Anmeldung (Bot-Prüfung)
    subs_login: bool,
    /// Abfrage: (fertig, gesamt)
    subs_progress: Option<(usize, usize)>,
    /// Nach der laufenden Abfrage noch einmal (z. B. nach einem Import)
    subs_again: bool,
    /// Kanäle, die gerade abonniert werden
    subscribing: Vec<String>,
    /// AppImage auf der Platte, um Updates zu bemerken
    app_file: Option<launch::AppFile>,
    update_ready: bool,
    sync: sync::Sync,
    sync_busy: bool,
    sync_error: Option<String>,
    /// QR-Code zum Koppeln anzeigen (enthält den Schlüssel, daher nur auf Klick)
    sync_qr: bool,
    /// Wann der nächste Abgleich ansteht
    sync_due: Instant,
    /// Stand von `subs::SAVES` beim letzten Blick
    sync_saves: u32,
    /// Vorschaubilder neu laden lassen (GPUI merkt sich Bilder pro Pfad)
    thumbs_epoch: u32,
    _subs_timer: Task<()>,
    /// Freier Platz im Zielordner: (frei, gesamt, ist RAM-Disk)
    free_space: Option<(u64, u64, bool)>,
    poll_ticks: u32,
    /// Bereich "Fertig" eingeklappt
    done_collapsed: bool,
    /// Abos: nur dieser Kanal (Abo-URL)
    sub_filter: Option<String>,
    /// So viele Videos zeigt die Abo-Seite; mehr auf Knopfdruck
    subs_limit: usize,
    /// Einblendung verschwindet nach ein paar Sekunden; Zähler erkennt neuere
    notice_epoch: u32,
    /// Fokus des Fensters selbst (für Strg+V außerhalb von Eingabefeldern)
    focus: FocusHandle,


    _poll: Task<()>,
}

fn sb_hint(category: &str) -> &'static str {
    match category {
        "sponsor" => "Bezahlte Werbung im Video",
        "selfpromo" => "Eigene Produkte, Merch, Patreon",
        "interaction" => "„Abonniert, liked, Glocke …“",
        "intro" => "Intro-Animation ohne Inhalt",
        "outro" => "Endcards, Abspann",
        "preview" => "„Heute im Video …“, Rückblick",
        "hook" => "Teaser am Anfang",
        "filler" => "Off-Topic, Abschweifungen",
        "music_offtopic" => "Bei Musik: alles, was keine Musik ist",
        _ => "",
    }
}

fn choice(labels: &[&str], selected: usize, window: &mut Window, cx: &mut Context<HyperApp>) -> Choice {
    let items: Vec<SharedString> = labels.iter().map(|s| SharedString::from(s.to_string())).collect();
    cx.new(|cx| SelectState::new(SearchableVec::new(items), Some(IndexPath::new(selected)), window, cx))
}

fn index_of<T: PartialEq>(all: &[T], v: &T) -> usize {
    all.iter().position(|x| x == v).unwrap_or(0)
}

fn fmt_speed(bps: f64) -> String {
    if bps >= 1024.0 * 1024.0 {
        format!("{:.1} MB/s", bps / 1024.0 / 1024.0)
    } else {
        format!("{:.0} KB/s", bps / 1024.0)
    }
}

/// "gerade eben", "vor 5 Min.", "vor 3 Std.", "gestern", sonst Datum
fn fmt_ago(ts: u64) -> String {
    let secs = stats::now().saturating_sub(ts);
    match secs {
        0..=59 => "gerade eben".into(),
        60..=3599 => format!("vor {} Min.", secs / 60),
        3600..=86399 => format!("vor {} Std.", secs / 3600),
        86400..=172799 => "gestern".into(),
        _ => stats::fmt_date(ts),
    }
}

/// Freier Platz am Zielordner (bzw. dem nächsten existierenden Elternordner):
/// (frei, gesamt, ist RAM-Disk/tmpfs)
fn free_space(dir: &std::path::Path) -> Option<(u64, u64, bool)> {
    use std::os::unix::ffi::OsStrExt;
    let existing = dir.ancestors().find(|p| p.exists())?;
    let c = std::ffi::CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    const TMPFS_MAGIC: i64 = 0x0102_1994;
    let bs = st.f_bsize as u64;
    Some((st.f_bavail as u64 * bs, st.f_blocks as u64 * bs, st.f_type as i64 == TMPFS_MAGIC))
}

fn fmt_eta(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl HyperApp {
    fn new(initial_links: Vec<launch::Link>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = Config::load();
        let (tx, rx) = channel();
        let (browser_tx, browser_rx) = channel();
        let (played_tx, played_rx) = channel();
        let server_error = server::start(browser_tx).err().map(|e| match e.kind() {
            std::io::ErrorKind::AddrInUse => format!("Port {} ist belegt – läuft Hyperbolic schon?", server::PORT),
            _ => e.to_string(),
        });

        let cfg_dir = cfg.output_dir.clone();
        let mut sync = sync::Sync::load();
        let (subs, stats) = (subs::Subs::load(), stats::Stats::load());
        // Fehlt eine Datei, ist das keine Löschung, die auf die anderen Geräte gehört
        // Lässt sie sich nur nicht öffnen, ist sie vielleicht heil: dann bis zum nächsten Start gar nicht abgleichen
        sync.paused = store::is_locked(&subs::Subs::path()) || store::is_locked(&stats::Stats::path());
        if sync.paused {
            store::lock(&sync::Sync::path(), "Abgleich angehalten");
        }
        let mut from_server = !sync.paused && subs.is_none() && sync.restore(sync::SUBS_KINDS);
        from_server |= !sync.paused && stats.is_none() && sync.restore(sync::STATS_KINDS);
        if from_server {
            sync.save();
        }
        let sync_error = sync.paused.then(|| "Angehalten, weil sich eine Datei nicht öffnen lässt. Rechte prüfen und Hyperbolic neu starten.".to_string());
        let ui = Ui::new(&cfg, &sync, window, cx);
        let page = match cfg.start_page {
            StartPage::Home => Page::Home,
            StartPage::Downloads => Page::Downloads,
            StartPage::Subs => Page::Subs,
        };

        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                if this.update(cx, |app, cx| app.poll(cx)).is_err() {
                    break;
                }
            }
        });

        // Abos: kurz nach dem Start und dann alle 30 Minuten aktualisieren
        let subs_timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            loop {
                if this.update(cx, |app, cx| app.refresh_subs(cx)).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_secs(30 * 60)).await;
            }
        });

        let (tray_tx, tray_rx) = channel();
        let mut app = Self {
            ui,
            now: None,
            settings_tab: 0,
            log_seen: 0,
            sub_add_open: false,
            window: None,
            last_size: None,
            tray: None,
            tray_tx,
            tray_rx,
            cfg,
            page,
            jobs: Vec::new(),
            next_id: 0,
            tx,
            rx,
            browser_rx,
            played_tx,
            played_rx,
            playing: BTreeMap::new(),
            progress_dirty: false,
            save_soon: false,
            now_at: None,
            progress_saved: Instant::now(),
            server_error,
            integration: None,
            tools: None,
            updating: false,
            update_msg: None,
            stats: stats.unwrap_or_default(),
            confirm_reset: false,
            quit_when_done: false,
            queue_saved: String::new(),
            notice: None,
            ytdlp_outdated: None,
            subs: subs.unwrap_or_default(),
            subs_busy: false,
            subs_error: None,
            subs_login: false,
            subs_progress: None,
            subs_again: false,
            subscribing: vec![],
            app_file: launch::AppFile::current(),
            update_ready: false,
            sync,
            sync_busy: false,
            sync_error,
            sync_qr: false,
            sync_due: Instant::now(),
            sync_saves: 0,
            thumbs_epoch: 0,
            _subs_timer: subs_timer,
            free_space: free_space(&cfg_dir),
            poll_ticks: 0,
            done_collapsed: false,
            sub_filter: None,
            subs_limit: SUBS_PAGE,
            notice_epoch: 0,
            focus: cx.focus_handle(),
            _poll: poll,
        };
        app.refresh_tools(cx);
        app.attach_window(window, cx);
        app.ensure_tray();
        app.startup_update(cx);

        // Download-Liste vom letzten Mal (unterbrochene Downloads laufen weiter)
        let saved = queue::load();
        let locked: Vec<_> = store::locked().into_iter().filter(|(p, _)| *p != sync::Sync::path() || !app.sync.paused).collect();
        let damaged = store::take_damaged();
        if !locked.is_empty() {
            let names: Vec<_> = locked.iter().filter_map(|(p, _)| p.file_name()).map(|n| n.to_string_lossy()).collect();
            app.show_error(format!("{} lässt sich nicht öffnen und bleibt unangetastet. Änderungen daran gehen beim Beenden verloren. Bitte Rechte prüfen und neu starten.", names.join(", ")), cx);
        } else if !damaged.is_empty() {
            let names: Vec<_> = damaged.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy()).collect();
            let help = if from_server { "Der Stand kommt vom Sync-Server zurück." } else { "Unter Einstellungen → Backup lässt sich eine Sicherung einspielen." };
            app.show_error(format!("Eine Datei war beschädigt und ist aufgehoben als {}. {help}", names.join(", ")), cx);
        }
        for saved in queue::restore(saved, app.cfg.resume_downloads) {
            let id = app.next_id;
            app.next_id += 1;
            app.jobs.push(Job {
                id,
                url: saved.url,
                title: saved.title,
                quality: saved.quality,
                state: match saved.state {
                    queue::SavedState::Queued => JobState::Queued,
                    queue::SavedState::Done => JobState::Done,
                    queue::SavedState::Failed(e) => JobState::Failed(e),
                    queue::SavedState::Cancelled => JobState::Cancelled,
                },
                fraction: None,
                speed: None,
                eta: None,
                phase: "Wird fortgesetzt…".into(),
                files: saved.files,
                pid: None,
                sb_actions: saved.sb_actions,
                finished_at: saved.finished_at,
                size: None,
                space_warning: None,
                paused: None,
                ignore_space: false,
            });
        }
        app.start_queued();
        // Läuft vom letzten Mal noch ein mpv, dessen Stelle weiter mitlesen
        if app.cfg.use_mpv {
            player::watch(app.played_tx.clone(), false);
        }

        // Per hyperbolic://-Link oder mit Links als Argument gestartet
        let quality = app.cfg.quality;
        for link in initial_links {
            if link.subscribe {
                app.subscribe(&link.url, cx);
            } else {
                app.add_urls(&link.url, quality, cx);
            }
        }
        cx.spawn(async move |this, cx| {
            let status = cx.background_executor().spawn(async { launch::install_desktop_integration() }).await;
            let _ = this.update(cx, |app, cx| {
                app.integration = Some(status);
                cx.notify();
            });
        })
        .detach();
        app
    }

    /// Alles, was am Fenster selbst hängt – beim Start und nach dem Wiederöffnen
    fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window = Some(window.window_handle());
        window.focus(&self.focus, cx);
        self.sync_sub_words(window, cx);
        self.ui._subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            if this.cfg.design == Design::System {
                accent::apply_design(this.cfg.design, &this.cfg.accent, cx);
                window.refresh();
            }
        }));
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(this) = weak.upgrade() else { return true };
            if this.update(cx, |app, _| app.cfg.close_to_tray && app.ensure_tray()) {
                this.update(cx, |app, _| {
                    app.window = None;
                    app.last_size = Some(window.bounds().size);
                    if app.progress_dirty {
                        app.save_progress();
                    }
                    if !app.cfg.tray_hint_shown {
                        app.cfg.tray_hint_shown = true;
                        app.cfg.save();
                        notify::in_tray();
                    }
                });
                cx.set_quit_mode(QuitMode::Explicit);
                return true;
            }
            // Ohne Tray: während Downloads laufen nachfragen statt abbrechen
            if this.read(cx).active_count() == 0 {
                this.update(cx, |app, _| app.stop_for_quit());
                cx.set_quit_mode(QuitMode::LastWindowClosed);
                return true;
            }
            if !window.has_active_dialog(cx) {
                Self::confirm_quit(this.downgrade(), window, cx);
            }
            false
        });
    }

    /// Tray-Symbol passend zur Einstellung anlegen/entfernen. `true`, wenn es zu sehen ist.
    fn ensure_tray(&mut self) -> bool {
        if !self.cfg.close_to_tray {
            self.tray = None;
        } else if self.tray.is_none() {
            self.tray = tray::Tray::start(self.tray_tx.clone());
        }
        self.tray.as_ref().is_some_and(tray::Tray::visible)
    }

    /// Fenster nach vorn holen bzw. aus dem Tray neu öffnen
    fn show_window(app: Entity<Self>, token: Option<&str>, cx: &mut App) {
        app.update(cx, |a, _| a.sync_due = Instant::now());
        let (open, last_size) = { let a = app.read(cx); (a.window, a.last_size) };
        if let Some(w) = open
            && w.update(cx, |_, window, _| {
                if !token.is_some_and(|t| activation::activate(window, t)) {
                    window.activate_window();
                }
            })
            .is_ok()
        {
            return;
        }
        let opened = gpui_kit::open_window(window_options(last_size, cx), cx, |window, cx| {
            app.update(cx, |this, cx| {
                this.ui = Ui::new(&this.cfg, &this.sync, window, cx);
                this.attach_window(window, cx);
                cx.notify();
            });
            if let Some(t) = token {
                activation::activate(window, t);
            }
            app.clone()
        });
        match opened {
            Ok(_) => cx.activate(true),
            Err(e) => eprintln!("Fenster konnte nicht geöffnet werden: {e}"),
        }
    }

    fn on_tray(&mut self, action: tray::Action, token: Option<String>, cx: &mut Context<Self>) {
        let app = cx.entity();
        match action {
            tray::Action::Show => {}
            tray::Action::ShowSubs => self.navigate(Page::Subs, cx),
            tray::Action::Quit if self.active_count() == 0 => {
                self.stop_for_quit();
                cx.quit();
                return;
            }
            tray::Action::Quit => {}
        }
        // Erst nach dem laufenden Update: das neue Fenster zeichnet diese Entity sofort
        cx.defer(move |cx| {
            Self::show_window(app.clone(), token.as_deref(), cx);
            if action == tray::Action::Quit
                && let Some(w) = app.read(cx).window
            {
                let _ = w.update(cx, |_, window, cx| {
                    if !window.has_active_dialog(cx) {
                        Self::confirm_quit(app.downgrade(), window, cx);
                    }
                });
            }
        });
    }

    fn tray_tooltip(&self) -> String {
        let running: Vec<&Job> = self.jobs.iter().filter(|j| j.state == JobState::Running).collect();
        let text = match (running.as_slice(), self.active_count()) {
            (_, 0) => "Keine laufenden Downloads".to_string(),
            ([one], 1) => {
                let pct = one.fraction.map(|f| format!(" · {:.0} %", f * 100.0)).unwrap_or_default();
                format!("{}{pct}", one.title.as_deref().unwrap_or("1 Download läuft"))
            }
            (_, n) => format!("{n} Downloads aktiv"),
        };
        match self.subs.new_count(&self.hide()) {
            0 => text,
            1 => text + " · 1 neues Video",
            n => text + &format!(" · {n} neue Videos"),
        }
    }

    fn refresh_tools(&mut self, cx: &mut Context<Self>) {
        let cfg = self.cfg.clone();
        cx.spawn(async move |this, cx| {
            let status = cx.background_executor().spawn(async move { ytdlp::check_tools(&cfg) }).await;
            let _ = this.update(cx, |app, cx| {
                app.tools = Some(status);
                cx.notify();
            });
        })
        .detach();
    }

    /// Beim Start: eigene yt-dlp-Kopie aktualisieren bzw. veraltetes System-yt-dlp erkennen.
    fn startup_update(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.auto_update_ytdlp {
            return;
        }
        let cfg = self.cfg.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match ytdlp::resolve(&cfg) {
                        // Eigene Kopie: einfach aktualisieren (yt-dlp -U ersetzt die Datei atomar)
                        Some((_, ytdlp::Source::Managed)) => (ytdlp::install_or_update().ok(), None),
                        // System/AppImage/eigener Pfad: nur prüfen und ggf. Hinweis zeigen
                        Some(_) => {
                            let installed = ytdlp::check_tools(&cfg).ytdlp.map(|(_, _, v)| v);
                            let outdated = match (installed, ytdlp::latest_version()) {
                                (Some(i), Some(l)) if ytdlp::is_outdated(&i, &l) => Some((i, l)),
                                _ => None,
                            };
                            (None, outdated)
                        }
                        None => (None, None),
                    }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(msg) = result.0 {
                    app.update_msg = Some(msg);
                    app.refresh_tools(cx);
                }
                app.ytdlp_outdated = result.1;
                cx.notify();
            });
        })
        .detach();
    }

    fn update_ytdlp(&mut self, cx: &mut Context<Self>) {
        if self.updating {
            return;
        }
        self.updating = true;
        self.update_msg = Some("yt-dlp wird geladen/aktualisiert…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { ytdlp::install_or_update() }).await;
            let _ = this.update(cx, |app, cx| {
                app.updating = false;
                if res.is_ok() {
                    app.ytdlp_outdated = None;
                }
                app.update_msg = Some(match res {
                    Ok(m) => m,
                    Err(e) => format!("Fehler: {e}"),
                });
                app.refresh_tools(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        // Offenes Protokoll laufend aktualisieren
        if self.page == Page::Settings && self.settings_tab == LOG_TAB && self.log_seen != log::revision() {
            self.log_seen = log::revision();
            cx.notify();
        }
        self.poll_ticks = self.poll_ticks.wrapping_add(1);
        if self.poll_ticks % 20 == 0 {
            let fs = free_space(&self.cfg.output_dir);
            if fs != self.free_space {
                self.free_space = fs;
                cx.notify();
            }
            self.check_space(cx);
            self.check_sync(cx);
            if self.poll_ticks % 200 == 0 && !self.update_ready && self.app_file.as_mut().is_some_and(launch::AppFile::replaced) {
                self.update_ready = true;
                cx.notify();
            }
            let tip = self.tray_tooltip();
            if let Some(t) = &mut self.tray {
                t.set_tooltip(tip);
            }
        }
        while let Ok(ev) = self.played_rx.try_recv() {
            self.on_playback(ev, cx);
        }
        // Selten schreiben schont die SSD; beim Schließen von mpv oder Hyperbolic wird immer gespeichert
        if self.progress_dirty && save_due(self.cfg.save_minutes, self.save_soon, self.progress_saved.elapsed()) {
            self.save_progress();
        }
        // Herunterfahren oder Abmelden: erst speichern, dann gehen
        if TERMINATE.load(Ordering::Relaxed) {
            self.stop_for_quit();
            cx.quit();
            return;
        }
        while let Ok((action, token)) = self.tray_rx.try_recv() {
            self.on_tray(action, token, cx);
        }
        while let Ok(req) = self.browser_rx.try_recv() {
            if req.url.is_empty() {
                self.on_tray(tray::Action::Show, req.token, cx);
                continue;
            }
            if req.subscribe {
                self.subscribe(&req.url, cx);
                continue;
            }
            let quality = req.quality.unwrap_or(self.cfg.quality);
            self.add_urls(&req.url, quality, cx);
            self.show_downloads(cx);
        }
        let mut changed = false;
        while let Ok((id, ev)) = self.rx.try_recv() {
            changed = true;
            // Was die anderen laufenden Downloads noch brauchen
            let others: u64 = self
                .jobs
                .iter()
                .filter(|j| j.id != id)
                .map(Job::space_left_to_use)
                .sum();
            let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else { continue };
            match ev {
                Event::Title(t) => job.title = Some(t),
                Event::Progress { fraction, speed, eta } => {
                    job.fraction = fraction;
                    job.speed = speed;
                    job.eta = eta;
                    job.phase = "Lade herunter…".into();
                }
                Event::TitleHint(t) => {
                    if job.title.is_none() {
                        job.title = Some(t);
                    }
                }
                Event::Size(size) => {
                    job.size = Some(size);
                    let space = free_space(&self.cfg.output_dir);
                    job.space_warning = space.and_then(|(free, ..)| space_shortage(size, others, free));
                    // Anhalten hilft nur, wenn das Video überhaupt hineinpassen kann
                    let fits = space.is_some_and(|(_, total, _)| space_need(size, 0) <= total);
                    if let (Some(w), Some(pid), true) = (&job.space_warning, job.pid, self.cfg.wait_for_space && fits && !job.ignore_space) {
                        ytdlp::pause(pid, true);
                        job.paused = Some(Instant::now());
                        job.speed = None;
                        job.eta = None;
                        log::push(log::Level::Warn, "Hyperbolic", &format!("Wartet auf Platz: {} – {w}", job.url));
                        if self.cfg.notifications {
                            notify::waiting_for_space(job.title.as_deref().unwrap_or(&job.url), w);
                        }
                    } else if let Some(w) = &job.space_warning
                        && self.cfg.notifications
                    {
                        notify::low_space(job.title.as_deref().unwrap_or(&job.url), w);
                    }
                }
                Event::Phase(p) => {
                    job.phase = p;
                    job.speed = None;
                    job.eta = None;
                }
                Event::Finished(res) => {
                    job.pid = None;
                    job.space_warning = None;
                    job.paused = None;
                    if job.state != JobState::Cancelled {
                        match res {
                            Ok(infos) => {
                                job.state = JobState::Done;
                                job.fraction = Some(1.0);
                                job.finished_at = Some(stats::now());
                                for info in &infos {
                                    self.stats.downloads.push(stats::Download::from_info(info));
                                    if let Some(entry) = stats::Entry::from_info(info, |c| job.sb_actions.get(c).copied().unwrap_or_default()) {
                                        self.stats.record(entry);
                                    }
                                }
                                if !infos.is_empty() {
                                    self.stats.save();
                                }
                                job.files = infos.into_iter().map(|i| i.filepath).collect();
                                // Abo-Liste: als geladen merken (bleibt nach Neustart)
                                if self.subs.mark_downloaded(&job.url) {
                                    self.subs.save();
                                }
                                if self.cfg.notifications {
                                    let title = job.title.clone().unwrap_or_else(|| job.url.clone());
                                    let play = job.files.first().map(|f| {
                                        let key = media_key(&job.url, &job.files, f);
                                        player::Request {
                                            file: f.clone(),
                                            start: self.subs.resume_at(&key),
                                            key,
                                            use_mpv: self.cfg.use_mpv,
                                            stream: None,
            title: None,
            ytdlp: ytdlp::resolve(&self.cfg).map(|(p, _)| p),
            tx: self.played_tx.clone(),
                                        }
                                    });
                                    notify::finished(&title, &job.files, &self.cfg.output_dir, play);
                                }
                            }
                            Err(e) => {
                                if self.cfg.notifications {
                                    notify::failed(job.title.as_deref().unwrap_or(&job.url), &log::readable(&e));
                                }
                                job.state = JobState::Failed(e);
                            }
                        }
                    }
                }
            }
        }
        if changed {
            self.start_queued();
            cx.notify();
        }
        self.save_queue();
        if self.quit_when_done && self.active_count() == 0 {
            self.stop_for_quit();
            cx.quit();
        }
    }

    /// Beim Beenden: yt-dlp anhalten (inkl. ffmpeg). Mit "fortsetzen" bleiben die Downloads
    /// als wartend gespeichert und laufen beim nächsten Start weiter (.part wird fortgesetzt).
    fn stop_for_quit(&mut self) {
        let resume = self.cfg.resume_downloads;
        for job in &mut self.jobs {
            if let Some(pid) = job.pid.take() {
                ytdlp::kill(pid);
            }
            if !resume && matches!(job.state, JobState::Queued | JobState::Running) {
                job.state = JobState::Cancelled;
            }
        }
        // Explizit speichern: nach cx.quit() läuft kein poll() mehr
        self.save_queue();
        if self.progress_dirty {
            self.save_progress();
        }
        if self.sync.active() && self.sync.note(&self.subs, &self.stats) {
            self.sync.save();
            // Noch schnell abliefern, aber nur, wenn der Server zuletzt da war. Sonst beim nächsten Start.
            if self.sync_error.is_none() && self.sync.last_ok > 0 {
                let _ = sync::send(&self.sync.request(&self.subs, &self.stats), Duration::from_secs(2));
            }
        }
    }

    fn confirm_quit(app: WeakEntity<Self>, window: &mut Window, cx: &mut App) {
        window.open_dialog(cx, move |dialog, _, cx| {
            let (running, queued) = app.upgrade().map_or((0, 0), |a| {
                let jobs = &a.read(cx).jobs;
                (
                    jobs.iter().filter(|j| j.state == JobState::Running).count(),
                    jobs.iter().filter(|j| j.state == JobState::Queued).count(),
                )
            });
            let mut text = match running {
                1 => "Ein Download läuft noch".to_string(),
                n => format!("{n} Downloads laufen noch"),
            };
            match queued {
                0 => {}
                1 => text += ", einer wartet in der Schlange",
                n => text += &format!(", {n} warten in der Schlange"),
            }
            let resume = app.upgrade().is_some_and(|a| a.read(cx).cfg.resume_downloads);
            text += match (running + queued == 1, resume) {
                (true, true) => ". Beim Beenden wird er angehalten und beim nächsten Start fortgesetzt.",
                (false, true) => ". Beim Beenden werden sie angehalten und beim nächsten Start fortgesetzt.",
                (true, false) => ". Beim Beenden wird er abgebrochen.",
                (false, false) => ". Beim Beenden werden sie abgebrochen.",
            };
            let (later, now) = (app.clone(), app.clone());
            dialog
                .title("Hyperbolic beenden?")
                .w(px(620.))
                .child(div().text_sm().child(text))
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("quit-keep")
                                .ghost()
                                .label("Weiter herunterladen")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("quit-later")
                                .label("Beenden, wenn fertig")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = later.update(cx, |app, cx| {
                                        app.quit_when_done = true;
                                        app.page = Page::Downloads;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            Button::new("quit-now")
                                .danger()
                                .label(if resume { "Jetzt beenden" } else { "Abbrechen & beenden" })
                                .on_click(move |_, _, cx| {
                                    let _ = now.update(cx, |app, _| app.stop_for_quit());
                                    cx.quit();
                                }),
                        ),
                )
        });
    }

    // ----------------------------------------------------- Hilfen fürs UI ----

    /// Steht der Cursor gerade in einem Eingabefeld? Dann gehört Strg+V dem Feld.
    fn input_focused(&self, window: &Window, cx: &App) -> bool {
        [&self.ui.url_input, &self.ui.sub_input, &self.ui.sub_search, &self.ui.sub_words, &self.ui.hide_words, &self.ui.accent_input, &self.ui.dir_input, &self.ui.template_input, &self.ui.subs_input, &self.ui.ytdlp_input, &self.ui.sync_url, &self.ui.sync_key, &self.ui.sync_name]
            .iter()
            .any(|i| i.read(cx).focus_handle(cx).contains_focused(window, cx))
    }

    fn navigate(&mut self, page: Page, cx: &mut Context<Self>) {
        // Abos verlassen: "Neu"-Markierungen gelten als gesehen
        if self.page == Page::Subs && page != Page::Subs && self.subs.clear_new() {
            self.subs.save();
        }
        self.page = page;
        cx.notify();
    }

    /// Nach neuen Downloads dorthin, wo man sie sieht (die Startseite zeigt sie auch)
    fn show_downloads(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Home {
            self.navigate(Page::Downloads, cx);
        }
    }

    /// Kurze Einblendung unten rechts, verschwindet nach 8 Sekunden
    fn show_error(&mut self, text: String, cx: &mut Context<Self>) {
        self.show_notice(Notice { text, error: true, ..Default::default() }, cx);
    }

    fn show_notice(&mut self, notice: Notice, cx: &mut Context<Self>) {
        self.notice_epoch = self.notice_epoch.wrapping_add(1);
        let epoch = self.notice_epoch;
        let secs = if notice.error { 20 } else { 8 };
        self.notice = Some(notice);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(secs)).await;
            let _ = this.update(cx, |app, cx| {
                if app.notice_epoch == epoch {
                    app.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Noch keine Browser-Cookies eingestellt?
    fn can_use_login(&self) -> bool {
        self.cfg.cookies_browser.is_empty()
    }

    /// Firefox-Cookies für YouTube einschalten
    fn use_firefox_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cfg.cookies_browser = "firefox".into();
        self.cfg.save();
        let row = index_of(&COOKIE_BROWSERS, &"firefox");
        self.ui.cookies_select.update(cx, |s, cx| s.set_selected_index(Some(IndexPath::new(row)), window, cx));
        cx.notify();
    }

    fn login_button(id: impl Into<ElementId>) -> Button {
        Button::new(id)
            .small()
            .icon(IconName::KeyRound)
            .label("Firefox-Anmeldung nutzen")
            .tooltip("Vorher in Firefox bei YouTube anmelden. Alles läuft dann über dieses Konto; bei sehr vielen Downloads kann YouTube es sperren")
    }

    /// Vorhandene Datei zu einem Link
    fn local_file(&self, url: &str) -> Option<PathBuf> {
        let key = subs::video_key(url);
        self.jobs.iter().rev().filter(|j| subs::video_key(&j.url) == key).find_map(|j| j.files.iter().find(|f| f.exists()).cloned())
    }

    /// Neue Version starten; laufende Downloads macht sie weiter
    fn restart(&mut self, cx: &mut Context<Self>) {
        let Some(Err(e)) = self.app_file.as_ref().map(launch::AppFile::start_after_exit) else {
            self.stop_for_quit();
            cx.quit();
            return;
        };
        self.show_error(format!("Neustart nicht möglich: {e}"), cx);
    }

    // ------------------------------------------------- Dateien: Abos, Backup ----

    /// Speicherort erfragen und Text dorthin schreiben
    fn save_as(&mut self, name: &str, text: String, done: &'static str, cx: &mut Context<Self>) {
        let dir = dirs::document_dir().filter(|d| d.is_dir()).or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("/"));
        let rx = cx.prompt_for_new_path(&dir, Some(name));
        cx.spawn(async move |this, cx| {
            let res = match rx.await {
                Ok(Ok(Some(path))) => backup::write(&path, &text).map(|_| path),
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(e)) => Err(e.to_string()),
            };
            let _ = this.update(cx, |app, cx| match res {
                Ok(p) => app.show_notice(Notice { text: format!("{done}: {}", p.display()), ..Default::default() }, cx),
                Err(e) => app.show_error(format!("Speichern fehlgeschlagen: {e}"), cx),
            });
        })
        .detach();
    }

    /// Datei auswählen lassen und ihren Text weiterreichen
    fn open_file(&mut self, prompt: &'static str, window: &mut Window, cx: &mut Context<Self>, then: fn(&mut Self, String, &mut Window, &mut Context<Self>)) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(prompt.into()) });
        cx.spawn_in(window, async move |this, cx| {
            let text = match rx.await {
                Ok(Ok(Some(paths))) => match paths.first().map(std::fs::read) {
                    Some(Ok(bytes)) if bytes.starts_with(b"PK") => Err("Das ist ein ZIP-Archiv. Bitte erst entpacken und die CSV-Datei darin wählen.".to_string()),
                    Some(Ok(bytes)) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
                    Some(Err(e)) => Err(format!("Datei nicht lesbar: {e}")),
                    None => return,
                },
                Ok(Ok(None)) | Err(_) => return,
                Ok(Err(e)) => Err(format!("Dateiauswahl nicht möglich: {e}")),
            };
            let _ = this.update_in(cx, |app, window, cx| match text {
                Ok(t) => then(app, t, window, cx),
                Err(e) => app.show_error(e, cx),
            });
        })
        .detach();
    }

    fn thumb(&self, path: Option<PathBuf>, w: f32, h: f32, audio: bool, cx: &App) -> Div {
        let theme = cx.theme();
        let base = div().w(px(w)).h(px(h)).flex_none().rounded_md().overflow_hidden().bg(theme.border).relative();
        match path {
            Some(p) => base.child(img(p).size_full().object_fit(ObjectFit::Cover)),
            None => base
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(if audio { IconName::Music } else { IconName::Film }).text_color(theme.muted_foreground)),
        }
    }

    fn badge(text: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
        div().px_1p5().py_0p5().rounded_sm().text_xs().text_color(fg).bg(bg).child(text.into())
    }

    // --------------------------------------------------------- Seitenleiste ----

    fn sidebar_width(&self) -> f32 {
        if self.cfg.sidebar_slim { 68. } else { 220. }
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (accent, muted, fg, border) = (theme.primary, theme.muted_foreground, theme.foreground, theme.border);
        let selected_bg = theme.secondary;
        let on_accent = theme.primary_foreground;
        let active = self.active_count();
        let new_subs = self.subs.new_count(&self.hide());
        let page = self.page;
        let slim = self.cfg.sidebar_slim;

        let item = |id: &'static str, label: &'static str, icon: IconName, p: Page, badge: Option<String>, cx: &mut Context<Self>| {
            let selected = page == p;
            h_flex()
                .id(id)
                .relative()
                .when(slim, |d| {
                    d.h(px(42.)).justify_center().tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(label).build(window, cx))
                })
                .gap_2p5()
                .px_2p5()
                .py_2()
                .rounded_lg()
                .cursor_pointer()
                .text_color(if selected { fg } else { muted })
                .when(selected, |d| d.bg(selected_bg).font_weight(FontWeight::MEDIUM))
                .hover(|s| s.bg(selected_bg))
                .on_click(cx.listener(move |this, _, _, cx| this.navigate(p, cx)))
                .child(Icon::new(icon).when(slim, |i| i.size_5()).text_color(if selected { accent } else { muted }))
                .when(!slim, |d| d.child(div().flex_1().child(label)))
                .when(slim && badge.is_some(), |d| d.child(div().absolute().top(px(7.)).right(px(9.)).size(px(8.)).rounded_full().bg(accent)))
                .when_some(badge.filter(|_| !slim), |d, b| {
                    d.child(
                        div()
                            .px_1p5()
                            .rounded_full()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .bg(if selected { accent } else { border })
                            .text_color(if selected { on_accent } else { fg })
                            .child(b),
                    )
                })
        };

        let dot = |ok: bool, text: String| {
            h_flex()
                .gap_1p5()
                .child(div().size(px(7.)).rounded_full().flex_none().bg(if ok { theme.success } else { theme.danger }))
                .child(div().min_w_0().truncate().child(text))
        };
        let mut status = v_flex().gap_2().p_3().rounded_lg().border_1().border_color(border).text_xs().text_color(muted);
        if let Some((free, total, tmpfs)) = self.free_space {
            let used = if total > 0 { 1.0 - free as f32 / total as f32 } else { 0.0 };
            status = status
                .child(
                    h_flex()
                        .justify_between()
                        .gap_2()
                        .child(div().min_w_0().truncate().child(if tmpfs { "RAM-Disk" } else { "Zielordner" }))
                        .child(div().flex_none().text_color(fg).child(format!("{} frei", stats::fmt_bytes(free)))),
                )
                .child(div().h(px(4.)).rounded_full().bg(border).child(div().h_full().rounded_full().bg(accent).w(relative(used))));
        }
        if let Some(t) = &self.tools {
            status = status.child(match &t.ytdlp {
                Some((_, _, v)) => dot(self.ytdlp_outdated.is_none(), format!("yt-dlp {v}")),
                None => dot(false, "yt-dlp fehlt".into()),
            });
        }
        status = status.child(match &self.server_error {
            None => dot(true, "Browser-Add-on bereit".into()),
            Some(_) => dot(false, "Add-on nicht verfügbar".into()),
        });

        v_flex()
            .w(px(self.sidebar_width()))
            .flex_none()
            .h_full()
            .p_3()
            .gap_1()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(border)
            .child(
                h_flex()
                    .gap_2p5()
                    .px_2p5()
                    .pt_1()
                    .pb_4()
                    .when(slim, |d| d.justify_center())
                    .child(
                        div()
                            .size(px(28.))
                            .flex_none()
                            .rounded_lg()
                            .bg(accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(IconName::Download).text_color(on_accent)),
                    )
                    .when(!slim, |d| d.child(div().text_base().font_weight(FontWeight::BOLD).child("Hyperbolic"))),
            )
            .child(item("nav-home", "Start", IconName::House, Page::Home, None, cx))
            .child(item("nav-dl", "Downloads", IconName::Download, Page::Downloads, (active > 0).then(|| active.to_string()), cx))
            .child(item("nav-subs", "Abos", IconName::Rss, Page::Subs, (new_subs > 0).then(|| format!("{new_subs} neu")), cx))
            .child(item("nav-stats", "Statistik", IconName::ChartColumn, Page::Stats, None, cx))
            .child(item("nav-set", "Einstellungen", IconName::Settings, Page::Settings, None, cx))
            .child(div().flex_1())
            .when(self.update_ready, |d| {
                // Ohne "fortsetzen" gingen laufende Downloads verloren
                let blocked = active > 0 && !self.cfg.resume_downloads;
                let button = Button::new("restart").primary().small().icon(IconName::RotateCw).disabled(blocked).on_click(cx.listener(|this, _, _, cx| this.restart(cx)));
                let tip = match (blocked, active > 0) {
                    (true, _) => "Neue Version bereit. Neustart geht, sobald die Downloads fertig sind",
                    (_, true) => "Neue Version bereit. Neu starten – Downloads laufen danach weiter",
                    _ => "Neue Version bereit. Neu starten",
                };
                if slim {
                    d.child(div().flex().justify_center().pb_2().child(button.tooltip(tip)))
                } else {
                    d.child(
                        v_flex()
                            .gap_2()
                            .p_3()
                            .mb_2()
                            .rounded_lg()
                            .border_1()
                            .border_color(accent)
                            .text_sm()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Neue Version bereit"))
                            .child(button.label("Neu starten").tooltip(tip)),
                    )
                }
            })
            .when(!slim, |d| d.child(status))
    }

    // ------------------------------------------------------- Kopfleiste ----

    /// Link-Zeile und Hinweise über dem Inhalt (Start und Downloads)
    fn with_top_bar(&self, full: bool, content: AnyElement, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, warning) = (theme.muted_foreground, theme.warning);

        let input_row = h_flex()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.ui.url_input).large().cleanable(true).prefix(Icon::new(IconName::Link).text_color(muted))))
            // Auf der Startseite nur zeigen, wenn etwas anderes als "Standard" gewählt ist
            .when(full || self.ui.quality_override.read(cx).selected_index(cx).is_some_and(|i| i.row > 0), |row| {
                row.child(div().w(px(230.)).child(Select::new(&self.ui.quality_override).large().title_prefix("Qualität: ")))
            })
            .child(
                Button::new("paste")
                    .large()
                    .h(px(44.))
                    .w(px(44.))
                    .icon(IconName::ClipboardPaste)
                    .tooltip("Aus Zwischenablage einfügen & laden (Strg+V)")
                    .on_click(cx.listener(|this, _, _, cx| this.paste_and_add(cx))),
            )
            .child(
                Button::new("later")
                    .large()
                    .h(px(44.))
                    .w(px(44.))
                    .icon(IconName::BookmarkPlus)
                    .tooltip("Link für später merken")
                    .on_click(cx.listener(|this, _, window, cx| this.later_from_input(window, cx))),
            )
            .when(player::mpv_available(), |row| {
                row.child(
                    Button::new("stream")
                        .large()
                    .h(px(44.))
                        .icon(IconName::Play)
                        .label("Streamen")
                        .tooltip("Direkt in mpv ansehen, ohne Download. SponsorBlock-Teile werden übersprungen")
                        .on_click(cx.listener(|this, _, window, cx| this.stream_from_input(window, cx))),
                )
            })
            .child(
                Button::new("go")
                    .primary()
                    .large()
                    .h(px(44.))
                    .icon(IconName::Download)
                    .label("Laden")
                    .on_click(cx.listener(|this, _, window, cx| this.add_from_input(window, cx))),
            );

        let banner = |icon: IconName, color: Hsla, text: String| {
            h_flex()
                .gap_2()
                .p_2()
                .px_3()
                .rounded_lg()
                .border_1()
                .border_color(color)
                .text_sm()
                .child(Icon::new(icon).text_color(color))
                .child(div().flex_1().min_w_0().child(text))
        };
        let warning_text = self.tools.as_ref().and_then(|t| {
            if t.ytdlp.is_none() {
                Some("yt-dlp wurde nicht gefunden. Installiere es mit „sudo pacman -S yt-dlp“ oder unter Einstellungen → yt-dlp herunterladen.")
            } else if t.ffmpeg.is_none() {
                Some("ffmpeg fehlt – ohne ffmpeg gibt es keine beste Qualität und kein SponsorBlock-Schneiden. „sudo pacman -S ffmpeg“")
            } else {
                None
            }
        });

        v_flex()
            .size_full()
            .px_8()
            .pt_6()
            .gap_5()
            .child(input_row)
            .when_some(self.ytdlp_outdated.clone(), |this, (installed, latest)| {
                this.child(
                    banner(
                        IconName::TriangleAlert,
                        warning,
                        format!("yt-dlp ist veraltet ({installed}, aktuell {latest}). Bei YouTube-Fehlern hilft „sudo pacman -Syu yt-dlp“ – oder eine eigene, automatisch aktuelle Kopie."),
                    )
                    .child(
                        Button::new("outdated-fix")
                            .small()
                            .label("Eigene Kopie verwenden")
                            .loading(self.updating)
                            .on_click(cx.listener(|this, _, _, cx| this.update_ytdlp(cx))),
                    ),
                )
            })
            .when(self.quit_when_done, |this| {
                this.child(
                    banner(IconName::Power, muted, "Hyperbolic beendet sich, sobald alle Downloads fertig sind.".into()).child(
                        Button::new("quit-undo")
                            .ghost()
                            .small()
                            .label("Doch nicht")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quit_when_done = false;
                                cx.notify();
                            })),
                    ),
                )
            })
            .when_some(warning_text, |this, w| this.child(banner(IconName::TriangleAlert, warning, w.to_string())))
            .child(content)
    }
}

impl Render for HyperApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.page {
            Page::Home => self.render_home(window, cx),
            Page::Downloads => self.render_downloads(cx).into_any_element(),
            Page::Subs => self.render_subs(window, cx).into_any_element(),
            Page::Stats => self.render_stats(cx).into_any_element(),
            Page::Settings => self.render_settings(cx).into_any_element(),
        };
        let toast = self.notice.as_ref().map(|notice| {
            let theme = cx.theme();
            let file = notice.file.clone();
            let file = file.map(|f| self.play_request(&notice.url, &f));
            let undo = notice.undo.clone();
            h_flex()
                .absolute()
                .right(px(24.))
                .bottom(px(24.))
                .max_w(px(600.))
                .gap_3()
                .py_2p5()
                .px_3p5()
                .rounded_xl()
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .text_sm()
                .child(if notice.error {
                    Icon::new(IconName::CircleAlert).text_color(theme.danger)
                } else {
                    Icon::new(IconName::Info).text_color(theme.primary)
                })
                .child(div().flex_1().min_w_0().line_clamp(5).child(notice.text.clone()))
                .when(notice.error, |row| {
                    row.child(Button::new("toast-log").small().label("Protokoll").on_click(cx.listener(|this, _, _, cx| {
                        this.notice = None;
                        this.settings_tab = LOG_TAB;
                        this.navigate(Page::Settings, cx);
                    })))
                })
                .when_some(notice.login_retry.clone(), |row, url| {
                    row.child(Self::login_button("toast-login").on_click(cx.listener(move |this, _, window, cx| {
                        this.notice = None;
                        this.use_firefox_login(window, cx);
                        this.stream(&url, this.cfg.quality, cx);
                    })))
                })
                .when(!undo.is_empty(), |row| {
                    row.child(Button::new("toast-undo").small().label("Rückgängig").on_click(cx.listener(move |this, _, _, cx| {
                        this.subs.undo_watched(&undo);
                        this.subs.save();
                        this.notice = None;
                        cx.notify();
                    })))
                })
                .when_some(file, |row, play| {
                    row.child(
                        Button::new("toast-play")
                            .primary()
                            .small()
                            .icon(IconName::Play)
                            .label("Abspielen")
                            .on_click(move |_, _, _| play.play_in_background()),
                    )
                })
                .child(
                    Button::new("toast-close")
                        .ghost()
                        .xsmall()
                        .icon(IconName::X)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.notice = None;
                            cx.notify();
                        })),
                )
        });
        h_flex()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                if k.modifiers.control && !k.modifiers.alt && !k.modifiers.shift && k.key == "v" && !this.input_focused(window, cx) {
                    this.paste_and_add(cx);
                    this.show_downloads(cx);
                    cx.stop_propagation();
                }
            }))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_sidebar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(div().relative().flex_1().min_h_0().w_full().child(body).children(toast))
                    .children(self.render_now(cx)),
            )
    }
}

/// `minutes`: Abstand aus den Einstellungen, 0 = nur beim Schließen
fn save_due(minutes: u64, soon: bool, since: Duration) -> bool {
    minutes > 0 && (soon || since > Duration::from_secs(minutes * 60))
}

/// Version und, bei Releases, der Stand des Quelltexts
pub fn version() -> String {
    let build = option_env!("GITHUB_SHA").and_then(|s| s.get(..7)).map(|s| format!(" ({s})")).unwrap_or_default();
    format!("{}{build}", env!("CARGO_PKG_VERSION"))
}

fn main() {
    // Mit Links gestartet (z. B. vom Firefox-Add-on über hyperbolic://)?
    // Läuft Hyperbolic schon, dorthin weiterreichen statt ein zweites Fenster zu öffnen.
    // SAFETY: der Handler setzt nur ein atomares Flag
    unsafe {
        let handler = on_terminate as extern "C" fn(libc::c_int) as libc::sighandler_t;
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, handler);
        }
    }
    let initial_links = launch::urls_from_args(std::env::args().skip(1));
    // Ohne Links: das (evtl. im Tray versteckte) Fenster der laufenden Instanz zeigen.
    let running = if initial_links.is_empty() { launch::show_running() } else { launch::forward_to_running(&initial_links) };
    if running {
        return;
    }

    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let cfg = Config::load();
        accent::apply_design(cfg.design, &cfg.accent, cx);
        let options = window_options(None, cx);
        let (_, app) = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| HyperApp::new(initial_links, window, cx))).expect("Fenster konnte nicht geöffnet werden");
        // Lebt weiter, wenn das Fenster in den Tray geschlossen wird
        cx.set_global(KeepAlive(app));
        cx.activate(true);
    });
}

struct KeepAlive(#[allow(dead_code)] Entity<HyperApp>);
impl Global for KeepAlive {}

fn window_options(last_size: Option<gpui_kit::Size<Pixels>>, cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, last_size.unwrap_or_else(|| size(px(1200.), px(780.))), cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some("Hyperbolic".into()), ..Default::default() }),
        app_id: Some(launch::APP_ID.into()),
        // Fenster-Icon für X11/XWayland; unter Wayland kommt es über die .desktop-Datei (App-ID)
        icon: image::load_from_memory(launch::ICON_PNG).ok().map(|i| std::sync::Arc::new(i.to_rgba8())),
        window_min_size: Some(size(px(900.), px(560.))),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    // Nicht super::*: gpui_kit bringt ein eigenes #[test] mit
    use super::{media_key, save_due, space_shortage};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn saves_on_pause_unless_only_on_close() {
        let s = Duration::from_secs;
        assert!(save_due(5, true, s(1)) && save_due(5, false, s(301)));
        assert!(!save_due(5, false, s(299)) && !save_due(0, true, s(9999)));
    }

    #[test]
    fn space_counts_merge_copy_and_other_downloads() {
        let gb = 1_000_000_000;
        assert_eq!(space_shortage(2 * gb, 0, 4 * gb), None);
        assert!(space_shortage(2 * gb, gb, 4 * gb).is_some());
        assert!(space_shortage(3 * gb, 0, 4 * gb).is_some());
    }

    #[test]
    fn playlist_files_have_their_own_key() {
        let (a, b) = (PathBuf::from("/x/a.mkv"), PathBuf::from("/x/b.mkv"));
        assert_eq!(media_key("https://v", std::slice::from_ref(&a), &a), "https://v");
        assert_eq!(media_key("https://list", &[a.clone(), b], &a), "file:///x/a.mkv");
    }
}
