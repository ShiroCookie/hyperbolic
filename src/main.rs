mod accent;
mod activation;
mod backup;
mod config;
mod home;
mod launch;
mod log;
mod notify;
mod player;
mod queue;
mod server;
mod stats;
mod store;
mod subs;
mod sync;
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
        let mut from_server = subs.is_none() && sync.restore(sync::SUBS_KINDS);
        from_server |= stats.is_none() && sync.restore(sync::STATS_KINDS);
        if from_server {
            sync.save();
        }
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
            sync_error: None,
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
        let damaged = store::take_damaged();
        if !damaged.is_empty() {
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

    fn selected_quality(&self, cx: &App) -> Quality {
        match self.ui.quality_override.read(cx).selected_index(cx).map(|i| i.row) {
            Some(i) if i > 0 => Quality::ALL[i - 1],
            _ => self.cfg.quality,
        }
    }

    fn add_urls(&mut self, text: &str, quality: Quality, cx: &mut Context<Self>) -> usize {
        let mut n = 0;
        for url in text.split_whitespace().filter(|u| u.starts_with("http://") || u.starts_with("https://")) {
            // Schon in der Liste? Läuft er noch oder liegt die Datei noch da, nicht doppelt laden.
            // (Ist die Datei weg, z. B. RAM-Disk nach Neustart, wird ganz normal neu geladen.)
            if let Some(existing) = self.jobs.iter().find(|j| j.url == url) {
                let name = existing.title.clone().unwrap_or_else(|| url.to_string());
                let file = existing.files.iter().find(|f| f.exists()).cloned();
                match existing.state {
                    JobState::Queued | JobState::Running => {
                        self.show_notice(Notice { text: format!("Wird schon geladen: {name}"), url: url.to_string(), ..Default::default() }, cx);
                        continue;
                    }
                    JobState::Done if file.is_some() => {
                        self.show_notice(Notice { text: format!("Schon heruntergeladen: {name}"), file, url: url.to_string(), ..Default::default() }, cx);
                        continue;
                    }
                    _ => {}
                }
                let id = existing.id;
                self.jobs.retain(|j| j.id != id);
            }
            self.jobs.push(Job {
                id: self.next_id,
                url: url.to_string(),
                title: None,
                quality,
                state: JobState::Queued,
                fraction: None,
                speed: None,
                eta: None,
                phase: "Wartet…".into(),
                files: vec![],
                pid: None,
                sb_actions: self.cfg.sponsor_actions.clone(),
                finished_at: None,
                size: None,
                space_warning: None,
                paused: None,
                ignore_space: false,
            });
            self.next_id += 1;
            n += 1;
            self.fetch_job_thumb(url, cx);
        }
        self.start_queued();
        cx.notify();
        n
    }

    fn add_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ui.url_input.read(cx).value().to_string();
        let added = self.add_urls(&text, self.selected_quality(cx), cx);
        // Auch leeren, wenn der Link schon in der Liste war (Hinweis wird oben angezeigt)
        if added > 0 || self.notice.is_some() {
            self.ui.url_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn paste_and_add(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.add_urls(&text, self.selected_quality(cx), cx);
        }
    }

    fn start_queued(&mut self) {
        // Wartet einer auf Platz, würden weitere die RAM-Disk nur noch voller machen
        if self.jobs.iter().any(|j| j.paused.is_some()) {
            return;
        }
        let running = self.jobs.iter().filter(|j| j.state == JobState::Running).count();
        let free = self.cfg.max_parallel.max(1).saturating_sub(running);
        let ids: Vec<usize> = self.jobs.iter().filter(|j| j.state == JobState::Queued).take(free).map(|j| j.id).collect();
        for id in ids {
            self.start_job(id);
        }
    }

    /// Angehaltenen Download weiterlaufen lassen, sobald genug Platz ist
    fn check_space(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.jobs.iter().find(|j| j.paused.is_some()) else { return };
        let (id, size) = (job.id, job.size.unwrap_or(0));
        let others: u64 = self.jobs.iter().map(Job::space_left_to_use).sum();
        if self.free_space.is_none_or(|(free, ..)| space_need(size, others) <= free) {
            self.unpause(id, cx);
        } else if job.paused.is_some_and(|t| t.elapsed() > MAX_PAUSE) {
            // Die Links sind bald abgelaufen: frisch anfragen (neue ID, damit das Ende des alten Prozesses nicht zählt)
            let new_id = self.next_id;
            self.next_id += 1;
            if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                if let Some(pid) = job.pid.take() {
                    ytdlp::kill(pid);
                }
                job.id = new_id;
                job.paused = None;
                job.state = JobState::Queued;
            }
            self.start_job(new_id);
        }
    }

    fn unpause(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id)
            && job.paused.take().is_some()
        {
            job.space_warning = None;
            if let Some(pid) = job.pid {
                ytdlp::pause(pid, false);
            }
        }
        self.start_queued();
        cx.notify();
    }

    fn start_job(&mut self, id: usize) {
        let cfg = self.cfg.clone();
        let tx = self.tx.clone();
        let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else { return };
        let Some((bin, _)) = ytdlp::resolve(&cfg) else {
            job.state = JobState::Failed("yt-dlp nicht gefunden – siehe Einstellungen".into());
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&cfg.output_dir) {
            job.state = JobState::Failed(format!("Zielordner nicht anlegbar: {e}"));
            return;
        }
        let print_file = std::env::temp_dir().join(format!("hyperbolic-{}-{id}.txt", std::process::id()));
        let args = ytdlp::build_args(&cfg, job.quality, &job.url, &print_file);
        match ytdlp::spawn(&bin, args, print_file, id, tx) {
            Ok(pid) => {
                log::push(log::Level::Info, "Hyperbolic", &format!("Download gestartet: {}", job.url));
                job.pid = Some(pid);
                job.sb_actions = cfg.sponsor_actions.clone();
                job.state = JobState::Running;
                job.phase = "Starte…".into();
            }
            Err(e) => job.state = JobState::Failed(format!("Konnte yt-dlp nicht starten: {e}")),
        }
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

    // ---------------------------------------------------------- Abspielen ----

    fn play_request(&self, url: &str, file: &Path) -> player::Request {
        let key = self.jobs.iter().find(|j| j.files.iter().any(|f| f == file)).map_or_else(|| url.to_string(), |j| media_key(&j.url, &j.files, file));
        player::Request {
            file: file.to_path_buf(),
            start: self.subs.resume_at(&key).map(|p| self.stats.cut_entry(&key).map_or(p, |e| e.to_cut(p))),
            key,
            use_mpv: self.cfg.use_mpv,
            stream: None,
            title: None,
            ytdlp: ytdlp::resolve(&self.cfg).map(|(p, _)| p),
            tx: self.played_tx.clone(),
        }
    }

    /// Links direkt in mpv abspielen, ohne sie herunterzuladen. Weitere werden eingereiht.
    fn stream(&mut self, text: &str, quality: Quality, cx: &mut Context<Self>) -> bool {
        let links: Vec<String> = text.split_whitespace().filter(|u| player::is_link(Path::new(u))).map(str::to_string).collect();
        let Some((bin, _)) = ytdlp::resolve(&self.cfg) else {
            self.show_error("yt-dlp nicht gefunden – siehe Einstellungen".into(), cx);
            return false;
        };
        let requests: Vec<player::Request> = links
            .iter()
            .map(|url| match self.local_file(url) {
                // Schon geladen: die Datei nehmen (nur bei mehreren, ein einzelner Link wird bewusst gestreamt)
                Some(f) if links.len() > 1 => self.play_request(url, &f),
                _ => player::Request {
                    file: PathBuf::from(url),
                    key: url.clone(),
                    start: self.subs.resume_at(url),
                    use_mpv: true,
                    stream: Some(ytdlp::stream_options(&self.cfg, quality)),
                    title: self.known_title(url),
                    ytdlp: Some(bin.clone()),
                    tx: self.played_tx.clone(),
                },
            })
            .collect();
        if requests.is_empty() {
            return false;
        }
        for url in &links {
            self.fetch_job_thumb(url, cx);
        }
        // Nacheinander, damit die Reihenfolge in der Playlist stimmt
        std::thread::spawn(move || requests.iter().for_each(player::Request::play));
        self.show_notice(Notice { text: "Stream wird in mpv geöffnet…".into(), ..Default::default() }, cx);
        true
    }

    fn stream_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ui.url_input.read(cx).value().to_string();
        if self.stream(&text, self.selected_quality(cx), cx) {
            self.ui.url_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    /// Zu welchem Video gehört die Datei in mpv? Fremde Dateien (z. B. selbst ins Fenster
    /// gezogen) kennt Hyperbolic nicht und lässt sie in Ruhe.
    fn playing_key(&mut self, file: &Path) -> Option<String> {
        if let Some(key) = self.playing.get(file) {
            return Some(key.clone());
        }
        let key = if player::is_link(file) {
            file.to_string_lossy().into_owned()
        } else {
            self.jobs.iter().find(|j| j.files.iter().any(|f| f == file)).map(|j| media_key(&j.url, &j.files, file))?
        };
        self.playing.insert(file.to_path_buf(), key.clone());
        Some(key)
    }

    fn on_playback(&mut self, ev: player::Playback, cx: &mut Context<Self>) {
        use player::Playback;
        match ev {
            Playback::Started { file, key, tracked: true } => {
                self.playing.insert(file, key);
            }
            // Standard-Player: mehr als "geöffnet" erfahren wir nicht
            Playback::Started { key, .. } => {
                self.subs.set_watched(&key, true);
                self.save_progress();
            }
            Playback::Position { file, pos, dur } => {
                let Some(key) = self.playing_key(&file) else { return };
                // Geschnittene Dateien: gespeichert wird immer die Stelle im Original
                let (pos, dur) = match self.stats.cut_entry(&key).filter(|_| !player::is_link(&file)) {
                    Some(e) => (e.to_original(pos), e.duration),
                    None => (pos, dur),
                };
                self.progress_dirty = true;
                if !self.subs.set_progress(&key, pos, dur) {
                    return;
                }
            }
            Playback::Now(now) => return self.on_now(now, cx),
            Playback::Segment { file, segment } => {
                let url = self.playing_key(&file).unwrap_or_else(|| file.to_string_lossy().into_owned());
                let sb = self.stream_sponsorblock(&url);
                self.stats.stream(&url, sb).add_segment(segment);
                self.progress_dirty = true;
            }
            Playback::Finished { file } => {
                let Some(key) = self.playing_key(&file) else { return };
                self.subs.set_watched(&key, true);
                self.progress_dirty = true;
            }
            Playback::Left { file, finished } => {
                self.playing.remove(&file);
                self.progress_dirty = true;
                self.save_soon = true;
                if finished && self.cfg.delete_watched {
                    self.delete_files(&[file], cx);
                }
            }
            Playback::Failed { file, error } => {
                if self.now.as_ref().is_some_and(|n| n.file == file) {
                    self.now = None;
                }
                let Some(key) = self.playing.remove(&file) else { return };
                let name = self.known_title(&key).unwrap_or_else(|| file.to_string_lossy().into_owned());
                log::push(log::Level::Error, "Hyperbolic", &format!("Abspielen fehlgeschlagen: {name} ({key})"));
                let login_retry = (self.can_use_login() && log::needs_login(&error) && player::is_link(&file)).then(|| key.clone());
                let error = if error.is_empty() { "mpv konnte das Video nicht öffnen".to_string() } else { log::readable(&error) };
                self.show_notice(Notice { text: format!("{name}: {error}"), error: true, login_retry, ..Default::default() }, cx);
            }
            Playback::Closed => {
                self.playing.clear();
                self.now = None;
                self.now_at = None;
                if self.progress_dirty {
                    self.save_progress();
                }
            }
        }
        cx.notify();
    }

    fn save_progress(&mut self) {
        self.subs.save();
        if !self.stats.streams.is_empty() {
            self.stats.save();
        }
        self.progress_dirty = false;
        self.save_soon = false;
        self.progress_saved = Instant::now();
    }

    /// Dateien gesehener Videos samt Größe – ohne das, was gerade in mpv läuft oder wartet
    fn watched_files(&self) -> (Vec<PathBuf>, u64) {
        let mut bytes = 0;
        let mut files = vec![];
        for job in self.jobs.iter().filter(|j| j.state == JobState::Done) {
            for f in &job.files {
                if self.playing.contains_key(f) || !self.subs.is_watched(&media_key(&job.url, &job.files, f)) {
                    continue;
                }
                if let Ok(m) = std::fs::metadata(f) {
                    bytes += m.len();
                    files.push(f.clone());
                }
            }
        }
        (files, bytes)
    }

    /// Löscht nur Dateien aus fertigen Downloads; Einträge ohne Datei verschwinden aus der Liste.
    fn delete_files(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        let mut failed = None;
        for f in files {
            if !self.jobs.iter().any(|j| j.state == JobState::Done && j.files.contains(f)) {
                continue;
            }
            match std::fs::remove_file(f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => failed = Some(format!("{}: {e}", f.display())),
                _ => {}
            }
        }
        self.jobs.retain(|j| !(j.state == JobState::Done && j.files.iter().any(|f| files.contains(f)) && j.files.iter().all(|f| !f.exists())));
        self.free_space = free_space(&self.cfg.output_dir);
        if let Some(e) = failed {
            let text = format!("Löschen fehlgeschlagen – {e}");
            log::push(log::Level::Error, "Hyperbolic", &text);
            self.show_error(text, cx);
        }
        cx.notify();
    }

    fn save_queue(&mut self) {
        let saved: Vec<queue::SavedJob> = self
            .jobs
            .iter()
            .map(|j| queue::SavedJob {
                url: j.url.clone(),
                title: j.title.clone(),
                quality: j.quality,
                state: j.state.to_saved(),
                files: j.files.clone(),
                sb_actions: j.sb_actions.clone(),
                finished_at: j.finished_at,
            })
            .collect();
        queue::save_if_changed(&saved, &mut self.queue_saved);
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

    // ------------------------------------------------------------------ Sync ----

    fn check_sync(&mut self, cx: &mut Context<Self>) {
        if !self.sync.active() {
            return;
        }
        let saves = subs::SAVES.load(Ordering::Relaxed);
        if saves != self.sync_saves {
            self.sync_saves = saves;
            // Gleich festhalten: die Zeit der Änderung zählt, nicht die des Abgleichs
            if self.sync.note(&self.subs, &self.stats) {
                self.sync.save();
                self.sync_due = Instant::now();
            }
        }
        if !self.sync_busy && Instant::now() >= self.sync_due {
            self.run_sync(cx);
        }
    }

    fn run_sync(&mut self, cx: &mut Context<Self>) {
        if self.sync_busy || !self.sync.active() {
            return;
        }
        self.sync_busy = true;
        self.sync_due = Instant::now() + SYNC_EVERY;
        self.sync.note(&self.subs, &self.stats);
        let request = self.sync.request(&self.subs, &self.stats);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let sent = request.clone();
            let res = cx.background_executor().spawn(async move { sync::send(&sent, Duration::from_secs(60)) }).await;
            let _ = this.update(cx, |app, cx| {
                app.sync_busy = false;
                match res {
                    Ok(reply) => {
                        app.sync_error = None;
                        let out = app.sync.finish(&request, reply, &mut app.subs, &mut app.stats);
                        app.sync.save();
                        app.synced(&out, cx);
                        if out.again {
                            app.run_sync(cx);
                        }
                    }
                    Err(e) => {
                        if app.sync_error.as_ref() != Some(&e) {
                            log::push(log::Level::Warn, "Sync", &e);
                        }
                        app.sync_error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Von außen übernommene Einträge speichern und anzeigen
    fn synced(&mut self, out: &sync::Outcome, cx: &mut Context<Self>) {
        if !out.changed {
            return;
        }
        self.subs.save();
        self.stats.save();
        if self.sub_filter.as_ref().is_some_and(|f| !self.subs.subs.iter().any(|s| &s.url == f)) {
            self.sub_filter = None;
        }
        if out.subs_added {
            self.refresh_subs(cx);
        }
        self.load_thumbs(cx);
        cx.notify();
    }

    fn connect_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let v = |i: &Entity<InputState>, cx: &App| i.read(cx).value().trim().to_string();
        let (mut url, mut key, name) = (v(&self.ui.sync_url, cx), v(&self.ui.sync_key, cx), v(&self.ui.sync_name, cx));
        // Ein Kopplungs-Link im Adressfeld bringt den Schlüssel schon mit
        if let Some(pair) = sync::parse_pair(&url) {
            (url, key) = pair;
            self.ui.sync_url.update(cx, |s, cx| s.set_value(url.clone(), window, cx));
            self.ui.sync_key.update(cx, |s, cx| s.set_value(key.clone(), window, cx));
        }
        if url.is_empty() || key.is_empty() {
            self.show_error("Adresse und Zugangsschlüssel eintragen".into(), cx);
            return;
        }
        if !name.is_empty() {
            self.sync.name = name;
        }
        self.sync.last_ok = 0;
        self.sync_error = None;
        self.sync.connect(&url, &key);
        self.sync.save();
        self.run_sync(cx);
    }

    fn disconnect_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.key.clear();
        self.sync_qr = false;
        self.sync.rejoin();
        self.sync.save();
        self.sync_error = None;
        self.ui.sync_key.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn import_sync(&mut self, text: String, _: &mut Window, cx: &mut Context<Self>) {
        match self.sync.import(&text, &mut self.subs, &mut self.stats) {
            Ok((n, out)) => {
                self.synced(&out, cx);
                let text = match n {
                    0 => "Alles schon vorhanden".to_string(),
                    1 => "1 Eintrag übernommen".to_string(),
                    n => format!("{n} Einträge übernommen"),
                };
                self.show_notice(Notice { text, ..Default::default() }, cx);
            }
            Err(e) => self.show_error(e, cx),
        }
    }

    fn render_sync(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let on = self.sync.active();
        let status = if self.sync_busy {
            "Wird abgeglichen…".to_string()
        } else if let Some(e) = &self.sync_error {
            format!("{e}. Änderungen werden gemerkt und später abgeglichen")
        } else if on && self.sync.last_ok > 0 {
            format!("Zuletzt abgeglichen {}", subs::fmt_ago(self.sync.last_ok as i64))
        } else {
            "Nicht verbunden".to_string()
        };
        let color = if self.sync_error.is_some() { cx.theme().danger } else { muted };
        let field = |i: &Entity<InputState>| div().w(px(400.)).child(Input::new(i).disabled(on));
        let web = self.sync.web_link();
        Self::section("Sync")
            .child(div().text_sm().text_color(muted).child("Gleicht Abos, gesehene Videos, Stellen, Merkliste und Statistik mit deinen anderen Geräten ab, über einen kleinen eigenen Server (Docker). Videos, Einstellungen und Cookies bleiben hier."))
            .child(Self::row("Server", Some("Adresse im Heimnetz oder VPN, oder ein Kopplungs-Link"), field(&self.ui.sync_url), muted))
            .child(Self::row("Zugangsschlüssel", Some("Steht auf der Webseite des Servers unter „App koppeln“"), div().w(px(400.)).child(Input::new(&self.ui.sync_key).disabled(on)), muted))
            .child(Self::row("Name dieses Geräts", None, field(&self.ui.sync_name), muted))
            .child(Self::row(
                "Abgleichen",
                Some("Abgeschaltetes bleibt nur auf diesem Gerät"),
                h_flex().flex_wrap().justify_end().gap_x_5().gap_y_2().w(px(400.)).children(sync::PARTS.iter().enumerate().map(|(i, (label, _))| {
                    Checkbox::new(("sync-part", i)).label(*label).checked(self.sync.part_on(i)).on_click(cx.listener(move |this, on: &bool, _, cx| {
                        this.sync.set_part(i, *on);
                        this.sync.save();
                        this.sync_due = Instant::now();
                        cx.notify();
                    }))
                })),
                muted,
            ))
            .child(
                h_flex()
                    .py_2()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(div().flex_1().min_w(px(200.)).text_sm().text_color(color).child(status))
                    .when(!on, |d| d.child(Button::new("sync-on").primary().icon(IconName::RefreshCw).label("Verbinden").on_click(cx.listener(|this, _, window, cx| this.connect_sync(window, cx)))))
                    .when(on, |d| {
                        d.when_some(web, |d, web| d.child(Button::new("sync-web").icon(IconName::ExternalLink).label("Statistik im Browser").on_click(move |_, _, cx| cx.open_url(&web))))
                            .child(Button::new("sync-now").icon(IconName::RefreshCw).label("Jetzt abgleichen").loading(self.sync_busy).on_click(cx.listener(|this, _, _, cx| this.run_sync(cx))))
                            .child(Button::new("sync-pair").icon(IconName::Smartphone).label("Gerät koppeln").on_click(cx.listener(|this, _, _, cx| {
                                this.sync_qr = !this.sync_qr;
                                cx.notify();
                            })))
                            .child(Button::new("sync-off").ghost().label("Trennen").on_click(cx.listener(|this, _, window, cx| this.disconnect_sync(window, cx))))
                    }),
            )
            .when(on && self.sync_qr, |d| d.child(self.render_pair(cx)))
            .child(div().pt_4().text_lg().font_weight(FontWeight::BOLD).child("Ohne Server"))
            .child(Self::row(
                "Als Datei austauschen",
                Some("Derselbe Inhalt als Datei. Beim Zusammenführen kommt nur dazu, was hier fehlt"),
                h_flex()
                    .gap_2()
                    .child(Button::new("sync-import").icon(IconName::Upload).label("Zusammenführen").on_click(cx.listener(|this, _, window, cx| this.open_file("Sync-Datei wählen", window, cx, Self::import_sync))))
                    .child(Button::new("sync-export").icon(IconName::Download).label("Exportieren").on_click(cx.listener(|this, _, _, cx| {
                        let text = this.sync.export(&this.subs, &this.stats);
                        this.sync.save();
                        this.save_as("hyperbolic-sync.json", text, "Exportiert", cx);
                    }))),
                muted,
            ))
    }

    fn render_pair(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let link = sync::pair_link(&self.sync.url, &self.sync.key);
        let local = ["//localhost", "//127."].iter().any(|h| self.sync.url.contains(h));
        // Immer schwarz auf weiß. 4 px je Feld gehen auch bei 125 und 150 % Skalierung glatt auf.
        let code = qrcode::QrCode::new(&link).ok().map(|qr| {
            let (w, dark) = (qr.width(), qr.to_colors());
            v_flex().flex_none().p_4().rounded_md().bg(gpui::white()).children(dark.chunks(w).map(|row| {
                h_flex().children(row.chunk_by(|a, b| a == b).map(|run| {
                    div().h(px(4.)).w(px(4. * run.len() as f32)).when(run[0] == qrcode::Color::Dark, |d| d.bg(gpui::black()))
                }))
            }))
        });
        h_flex().flex_wrap().items_start().gap_5().children(code).child(
            v_flex()
                .flex_1()
                .min_w(px(240.))
                .gap_3()
                .text_sm()
                .child("In FerroDL scannen: Einstellungen → Sync mit Hyperbolic → „QR-Code scannen“.")
                .child(div().text_color(muted).child("Der Code enthält den Zugangsschlüssel. Zeig ihn nur deinen eigenen Geräten."))
                .when(local, |d| d.child(div().text_color(cx.theme().danger).child("Die Adresse gilt nur auf diesem PC. Trag für andere Geräte die Adresse im Heimnetz ein.")))
                .child(h_flex().child(Button::new("pair-copy").icon(IconName::Copy).label("Link kopieren").on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                    this.show_notice(Notice { text: "Link kopiert".into(), ..Default::default() }, cx);
                })))),
        )
    }

    /// Laufende + wartende Downloads
    fn active_count(&self) -> usize {
        self.jobs.iter().filter(|j| matches!(j.state, JobState::Running | JobState::Queued)).count()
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

    fn cancel(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if let Some(pid) = job.pid {
                ytdlp::kill(pid);
            }
            job.paused = None;
            if matches!(job.state, JobState::Queued | JobState::Running) {
                job.state = JobState::Cancelled;
            }
        }
        cx.notify();
    }

    fn retry(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.state = JobState::Queued;
            job.fraction = None;
            job.phase = "Wartet…".into();
        }
        self.start_queued();
        cx.notify();
    }

    fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Zielordner wählen".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(p) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.cfg.output_dir = p.clone();
                    app.cfg.save();
                    app.ui.dir_input.update(cx, |s, cx| s.set_value(p.to_string_lossy().to_string(), window, cx));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // ---------------------------------------------------------------- UI ----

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

    // ------------------------------------------------------- Kleine Helfer ----

    /// Was in den Abos ausgeblendet wird
    fn hide(&self) -> subs::Hide {
        subs::Hide::new(self.cfg.subs_hide_members, &self.cfg.subs_hide_words, &self.subs.subs)
    }

    /// Eingabefeld mit den Stichwörtern des gewählten Kanals füllen
    fn sync_sub_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.subs.subs.iter().find(|s| Some(&s.url) == self.sub_filter.as_ref()).map(|s| s.hide_words.clone()).unwrap_or_default();
        self.ui.sub_words.update(cx, |s, cx| s.set_value(words, window, cx));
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

    /// Auf die Merkliste "Später ansehen" setzen bzw. wieder herunternehmen
    fn toggle_later(&mut self, url: &str, cx: &mut Context<Self>) {
        if self.subs.is_later(url) {
            self.subs.remove_later(url);
            self.subs.save();
            cx.notify();
            return;
        }
        let item = self.subs.item(url);
        let entry = subs::Later {
            url: url.to_string(),
            title: self.known_title(url),
            channel: item.map(|i| i.channel.clone()).unwrap_or_default(),
            duration: item.and_then(|i| i.duration),
        };
        let unknown = entry.title.is_none();
        self.subs.add_later(entry);
        self.subs.save();
        self.fetch_job_thumb(url, cx);
        if unknown && let Some((bin, _)) = ytdlp::resolve(&self.cfg) {
            let (link, cookies) = (url.to_string(), self.cfg.cookies_browser.clone());
            cx.spawn(async move |this, cx| {
                let fetch_url = link.clone();
                let info = cx.background_executor().spawn(async move { subs::fetch_info(&bin, &fetch_url, &cookies) }).await;
                let _ = this.update(cx, |app, cx| {
                    if let Some((title, channel, duration)) = info
                        && let Some(l) = app.subs.later.iter_mut().find(|l| l.url == link)
                    {
                        (l.title, l.channel, l.duration) = (Some(title), channel, duration);
                        app.subs.save();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn later_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ui.url_input.read(cx).value().to_string();
        let links: Vec<String> = text.split_whitespace().filter(|u| player::is_link(Path::new(u))).map(str::to_string).collect();
        if links.is_empty() {
            return;
        }
        for url in &links {
            if !self.subs.is_later(url) {
                self.toggle_later(url, cx);
            }
        }
        self.ui.url_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.show_notice(Notice { text: "Für später gemerkt – steht auf der Startseite".into(), ..Default::default() }, cx);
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

    fn import_subs(&mut self, text: String, _: &mut Window, cx: &mut Context<Self>) {
        let list = subs::parse_csv(&text);
        if list.is_empty() {
            self.show_error("In der Datei stehen keine Kanäle. Erwartet wird die Abo-Liste (CSV) aus Hyperbolic oder Google Takeout.".into(), cx);
            return;
        }
        let total = list.len();
        let new = self.subs.import(list);
        self.subs.save();
        let mut text = if new == 1 { "1 Abo übernommen".to_string() } else { format!("{new} Abos übernommen") };
        if total > new {
            text += &format!(", {} gab es schon", total - new);
        }
        self.show_notice(Notice { text, ..Default::default() }, cx);
        if new > 0 {
            self.refresh_subs(cx);
        }
    }

    fn save_backup(&mut self, cx: &mut Context<Self>) {
        match backup::to_json(&self.cfg, &self.subs, &self.stats) {
            Ok(json) => self.save_as(&format!("hyperbolic-backup-{}.json", stats::fmt_date(stats::now())), json, "Backup gespeichert", cx),
            Err(e) => self.show_error(format!("Backup nicht möglich: {e}"), cx),
        }
    }

    fn confirm_restore(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let b = match backup::parse(&text) {
            Ok(b) => b,
            Err(e) => return self.show_error(e, cx),
        };
        let app = cx.entity().downgrade();
        let count = |s: &subs::Subs, st: &stats::Stats| format!("{} Abos, {} gesehene Videos, {} Downloads in der Statistik", s.subs.len(), s.watched.len(), st.downloads.len());
        let text = format!("Backup vom {}: {}.", stats::fmt_date(b.created), count(&b.subs, &b.stats));
        let current = format!("Es ersetzt deine Einstellungen und den jetzigen Stand: {}.", count(&self.subs, &self.stats));
        let current = if self.sync.active() { format!("{current} Danach wird es mit dem Sync-Server zusammengeführt; bei Unterschieden gilt der Stand des Servers.") } else { current };
        window.open_dialog(cx, move |dialog, _, _| {
            let (app, b) = (app.clone(), b.clone());
            dialog
                .title("Backup wiederherstellen?")
                .w(px(560.))
                .child(v_flex().gap_2().text_sm().child(text.clone()).child(current.clone()).child(format!("Der jetzige Stand wird vorher gesichert: {}", backup::safety_path().display())))
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(Button::new("restore-no").ghost().label("Abbrechen").on_click(|_, window, cx| window.close_dialog(cx)))
                        .child(Button::new("restore-yes").primary().label("Wiederherstellen").on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = app.update(cx, |app, cx| app.restore_backup(b.clone(), window, cx));
                        })),
                )
        });
    }

    fn restore_backup(&mut self, b: backup::Backup, window: &mut Window, cx: &mut Context<Self>) {
        // Ohne Sicherung des jetzigen Stands nichts überschreiben
        if let Err(e) = backup::to_json(&self.cfg, &self.subs, &self.stats).and_then(|s| backup::write(&backup::safety_path(), &s)) {
            self.show_error(format!("Abgebrochen, der jetzige Stand ließ sich nicht sichern: {e}"), cx);
            return;
        }
        (self.cfg, self.subs, self.stats) = (b.config, b.subs, b.stats);
        self.cfg.save();
        self.stats.save();
        self.save_progress();
        if self.sync.active() {
            self.sync.rejoin();
            self.sync.save();
            self.sync_due = Instant::now();
        }
        self.sub_filter = None;
        accent::apply_design(self.cfg.design, &self.cfg.accent, cx);
        self.ui = Ui::new(&self.cfg, &self.sync, window, cx);
        self.attach_window(window, cx);
        self.ensure_tray();
        self.refresh_tools(cx);
        self.load_thumbs(cx);
        self.refresh_subs(cx);
        window.refresh();
        self.show_notice(Notice { text: "Backup wiederhergestellt".into(), ..Default::default() }, cx);
    }

    fn set_accent(&mut self, hex: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.cfg.accent = hex.trim().to_string();
        self.cfg.save();
        accent::apply(&self.cfg.accent, cx);
        window.refresh();
        cx.notify();
    }

    /// Vorschaubild für einen Download (YouTube) im Hintergrund holen
    fn fetch_job_thumb(&mut self, url: &str, cx: &mut Context<Self>) {
        let Some((path, thumb_url)) = subs::thumb_for_url(url) else { return };
        if path.exists() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { subs::fetch_thumb(&thumb_url, &path) }).await;
            if got {
                let _ = this.update(cx, |app, cx| {
                    app.thumbs_epoch += 1;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Vorschaubild eines Downloads: aus den Abos oder aus dem Cache (YouTube)
    fn job_thumb(&self, url: &str) -> Option<PathBuf> {
        self.subs
            .items
            .iter()
            .find(|i| subs::video_key(&i.url) == subs::video_key(url))
            .map(subs::thumb_path)
            .filter(|p| p.exists())
            .or_else(|| subs::thumb_for_url(url).map(|(p, _)| p).filter(|p| p.exists()))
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

    // ----------------------------------------------------------- Downloads ----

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

    fn render_downloads(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let active: Vec<&Job> = self.jobs.iter().rev().filter(|j| matches!(j.state, JobState::Running | JobState::Queued)).collect();
        let done: Vec<&Job> = self.jobs.iter().rev().filter(|j| !matches!(j.state, JobState::Running | JobState::Queued)).collect();
        let heading = |text: String| div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(muted).child(text.to_uppercase());

        let content: AnyElement = if self.jobs.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(Icon::new(IconName::Film).size_8())
                .child("Noch keine Downloads")
                .child(div().text_xs().child("Link einfügen und Enter drücken – oder einfach Strg+V"))
                .into_any_element()
        } else {
            let collapsed = self.done_collapsed;
            let (watched_files, watched_bytes) = self.watched_files();
            div()
                .id(("jobs", self.thumbs_epoch as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .gap_5()
                        .pr_2()
                        .pb_6()
                        .when(!active.is_empty(), |this| {
                            this.child(
                                v_flex()
                                    .gap_2p5()
                                    .child(heading(format!("Aktiv · {}", active.len())))
                                    .children(active.iter().map(|j| self.render_active(j, cx))),
                            )
                        })
                        .when(!done.is_empty(), |this| {
                            this.child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .id("done-toggle")
                                                    .gap_1()
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.done_collapsed = !this.done_collapsed;
                                                        cx.notify();
                                                    }))
                                                    .child(Icon::new(if collapsed { IconName::ChevronRight } else { IconName::ChevronDown }).text_color(muted).size_3p5())
                                                    .child(heading(format!("Fertig · {}", done.len()))),
                                            )
                                            .child(div().flex_1())
                                            .when(!watched_files.is_empty(), |d| {
                                                d.child(
                                                    Button::new("delete-watched")
                                                        .ghost()
                                                        .xsmall()
                                                        .icon(IconName::Trash)
                                                        .label(format!("Gesehene löschen · {}", stats::fmt_bytes(watched_bytes)))
                                                        .tooltip(format!(
                                                            "{} endgültig von der Platte löschen",
                                                            if watched_files.len() == 1 { "1 Datei".to_string() } else { format!("{} Dateien", watched_files.len()) }
                                                        ))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            let (files, _) = this.watched_files();
                                                            this.delete_files(&files, cx);
                                                        })),
                                                )
                                            })
                                            .child(
                                                Button::new("clear")
                                                    .ghost()
                                                    .xsmall()
                                                    .label("Liste leeren")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.jobs.retain(|j| matches!(j.state, JobState::Running | JobState::Queued));
                                                        cx.notify();
                                                    })),
                                            ),
                                    )
                                    .when(!collapsed, |this| this.children(done.iter().map(|j| self.render_done(j, cx)))),
                            )
                        }),
                )
                .into_any_element()
        };

        self.with_top_bar(true, content, cx)
    }

    /// Badges eines Downloads: Qualität, Container, SponsorBlock-Ersparnis
    fn job_badges(&self, job: &Job, cx: &App) -> Div {
        let theme = cx.theme();
        let (fg, bg) = (theme.foreground.opacity(0.85), theme.foreground.opacity(0.09));
        let mut row = h_flex().gap_1p5().flex_wrap().child(Self::badge(job.quality.short(), fg, bg));
        let ext = job
            .files
            .first()
            .and_then(|f| f.extension())
            .map(|e| e.to_string_lossy().to_uppercase())
            .or_else(|| (!job.quality.is_audio()).then(|| self.cfg.container.ext().map(str::to_uppercase)).flatten());
        if let Some(ext) = ext {
            row = row.child(Self::badge(ext, fg, bg));
        }
        let saved = self
            .stats
            .entries
            .iter()
            .rev()
            .find(|e| e.url == job.url)
            .map(|e| e.seconds(SbAction::Remove))
            .unwrap_or(0.0);
        if saved >= 1.0 {
            row = row.child(Self::badge(format!("SponsorBlock −{}", fmt_eta(saved as u64)), theme.success, theme.success.opacity(0.15)));
        }
        row
    }

    /// Knöpfe für einen Download, der auf Platz wartet
    fn space_buttons(&self, id: usize, cx: &mut Context<Self>) -> Vec<Button> {
        let (files, bytes) = self.watched_files();
        let mut out = vec![];
        if !files.is_empty() {
            out.push(
                Button::new(("space-free", id))
                    .small()
                    .icon(IconName::Trash)
                    .label(format!("Gesehene löschen · {}", stats::fmt_bytes(bytes)))
                    .tooltip("Gesehene Dateien endgültig löschen")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let (files, _) = this.watched_files();
                        this.delete_files(&files, cx);
                        this.check_space(cx);
                    })),
            );
        }
        out.push(Button::new(("space-ignore", id)).ghost().small().label("Trotzdem laden").on_click(cx.listener(move |this, _, _, cx| {
            if let Some(j) = this.jobs.iter_mut().find(|j| j.id == id) {
                j.ignore_space = true;
            }
            this.unpause(id, cx);
        })));
        out
    }

    fn render_active(&self, job: &Job, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border, card) = (theme.muted_foreground, theme.border, theme.secondary);
        let id = job.id;
        let title = job.title.clone().unwrap_or_else(|| job.url.clone());
        let status = match job.state {
            JobState::Queued => "Wartet…".to_string(),
            _ if job.paused.is_some() => "Wartet auf freien Platz, läuft dann von selbst weiter".to_string(),
            _ => {
                let mut parts = vec![];
                if let Some(f) = job.fraction {
                    parts.push(format!("{:.0} %", f * 100.0));
                }
                if let Some(s) = job.speed {
                    parts.push(fmt_speed(s));
                }
                if let Some(e) = job.eta {
                    parts.push(format!("noch {}", fmt_eta(e)));
                }
                if parts.is_empty() || job.phase != "Lade herunter…" {
                    parts.insert(0, job.phase.clone());
                }
                parts.join("  ·  ")
            }
        };
        h_flex()
            .gap_4()
            .p_3()
            .rounded_xl()
            .border_1()
            .border_color(border)
            .bg(card)
            .child(self.thumb(self.job_thumb(&job.url), 128., 72., job.quality.is_audio(), cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(title))
                    .child(self.job_badges(job, cx))
                    .child(Progress::new(("p", id)).value(job.fraction.unwrap_or(0.0) * 100.0).loading(job.fraction.is_none() && job.state == JobState::Running && job.paused.is_none()))
                    .child(div().text_xs().text_color(muted).truncate().child(status))
                    .when_some(job.space_warning.clone(), |d, w| d.child(div().text_xs().text_color(theme.warning).truncate().child(w))),
            )
            .when(job.paused.is_some(), |d| d.children(self.space_buttons(id, cx)))
            .child(
                Button::new(("cancel", id))
                    .ghost()
                    .icon(IconName::X)
                    .tooltip("Abbrechen")
                    .on_click(cx.listener(move |this, _, _, cx| this.cancel(id, cx))),
            )
            .into_any_element()
    }

    fn render_done(&self, job: &Job, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, hover_bg) = (theme.muted_foreground, theme.secondary);
        let id = job.id;
        let group = SharedString::from(format!("done-{id}"));
        let title = job.title.clone().unwrap_or_else(|| job.url.clone());
        let file = job.files.iter().find(|f| f.exists()).cloned();
        let use_mpv = self.cfg.use_mpv;
        let play = file.as_ref().map(|f| self.play_request(&job.url, f));

        let mut meta: Vec<String> = vec![];
        let mut error = None;
        let mut login = false;
        let (status, status_color) = match &job.state {
            JobState::Done => {
                let bytes: u64 = job.files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
                if bytes > 0 {
                    meta.push(stats::fmt_bytes(bytes));
                } else {
                    meta.push("Datei nicht mehr vorhanden".into());
                }
                if let Some(t) = job.finished_at {
                    meta.push(fmt_ago(t));
                }
                if let Some(p) = &play {
                    if let Some(at) = self.subs.progress(&p.key) {
                        meta.push(format!("bis {} gesehen", fmt_eta(at.pos as u64)));
                    } else if self.subs.is_watched(&p.key) {
                        meta.push("gesehen".into());
                    }
                }
                ("✓ Fertig".to_string(), theme.success)
            }
            JobState::Failed(e) => {
                error = Some(log::readable(e));
                login = self.can_use_login() && log::needs_login(e);
                ("Fehler".to_string(), theme.danger)
            }
            _ => ("Abgebrochen".to_string(), muted),
        };

        let mut actions = h_flex().gap_1().invisible().group_hover(group.clone(), |s| s.visible());
        match job.state {
            JobState::Done => {
                if let Some(play) = play {
                    let resume = play.start.is_some() && use_mpv && player::mpv_available();
                    actions = actions.child(
                        Button::new(("play", id))
                            .primary()
                            .small()
                            .icon(IconName::Play)
                            .label(if resume { "Fortsetzen" } else { "Abspielen" })
                            .tooltip(if use_mpv && player::mpv_available() { "Mit mpv abspielen (wird eingereiht)" } else { "Abspielen" })
                            .on_click(move |_, _, _| play.play_in_background()),
                    );
                }
                let dir = self.cfg.output_dir.clone();
                actions = actions.child(
                    Button::new(("folder", id))
                        .ghost()
                        .small()
                        .icon(IconName::FolderOpen)
                        .tooltip("Im Ordner zeigen")
                        .on_click(move |_, _, cx| match &file {
                            Some(f) => cx.reveal_path(f),
                            None => cx.open_with_system(&dir),
                        }),
                );
            }
            _ => {
                actions = actions.child(
                    Button::new(("retry", id))
                        .small()
                        .icon(IconName::RotateCw)
                        .label("Erneut")
                        .on_click(cx.listener(move |this, _, _, cx| this.retry(id, cx))),
                );
            }
        }
        actions = actions.child(
            Button::new(("remove", id))
                .ghost()
                .small()
                .icon(IconName::Trash)
                .tooltip("Aus Liste entfernen")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.jobs.retain(|j| j.id != id);
                    cx.notify();
                })),
        );

        h_flex()
            .id(("done-row", id))
            .group(group.clone())
            .gap_3()
            .px_2()
            .py_1p5()
            .rounded_lg()
            .hover(|s| s.bg(hover_bg))
            .child(self.thumb(self.job_thumb(&job.url), 80., 45., job.quality.is_audio(), cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title))
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(self.job_badges(job, cx))
                            .child(div().min_w_0().truncate().text_xs().text_color(muted).child(meta.join("  ·  "))),
                    )
                    .children(error.map(|e| div().pt_0p5().text_xs().text_color(status_color).line_clamp(3).child(e)))
                    .when(login, |d| {
                        d.child(h_flex().pt_1().child(Self::login_button(("login", id)).label("Firefox-Anmeldung nutzen & erneut laden").on_click(cx.listener(move |this, _, window, cx| {
                            this.use_firefox_login(window, cx);
                            this.retry(id, cx);
                        }))))
                    }),
            )
            .child(div().text_xs().text_color(status_color).group_hover(group, |s| s.invisible()).child(status))
            .child(actions)
            .into_any_element()
    }

    // ------------------------------------------------------------ Abos ----

    /// Alle Abos im Hintergrund abfragen und neue Videos einarbeiten.
    fn refresh_subs(&mut self, cx: &mut Context<Self>) {
        if self.subs.subs.is_empty() {
            return;
        }
        if self.subs_busy {
            self.subs_again = true;
            return;
        }
        let Some((bin, _)) = ytdlp::resolve(&self.cfg) else {
            self.subs_error = Some("yt-dlp nicht gefunden".into());
            return;
        };
        self.subs_busy = true;
        self.subs_error = None;
        cx.notify();
        let urls: Vec<String> = self.subs.subs.iter().map(|s| s.url.clone()).collect();
        let cookies = self.cfg.cookies_browser.clone();
        cx.spawn(async move |this, cx| {
            let total = urls.len();
            let (mut done, mut errors, mut login) = (0, vec![], false);
            // In Häppchen, damit bei vielen Abos schon etwas zu sehen ist
            for chunk in urls.chunks(8) {
                let (bin, cookies, chunk) = (bin.clone(), cookies.clone(), chunk.to_vec());
                done += chunk.len();
                let results = cx.background_executor().spawn(async move { subs::fetch_many(&bin, chunk, &cookies) }).await;
                let ok = this.update(cx, |app, cx| {
                for (url, res) in results {
                    // Inzwischen entfernt?
                    let Some(sub) = app.subs.subs.iter_mut().find(|s| s.url == url) else { continue };
                    match res {
                        Ok(feed) => {
                            sub.channel_id = feed.channel_id.or(sub.channel_id.take());
                            // Erste Abfrage (z. B. nach einem Import): nichts davon ist "neu"
                            let known = app.subs.items.iter().any(|i| i.sub_url == url);
                            app.subs.merge(&url, feed.items, known);
                        }
                        Err(e) => {
                            login |= log::needs_login(&e);
                            let name = app.subs.subs.iter().find(|s| s.url == url).map_or(url.clone(), |s| s.name.clone());
                            log::push(log::Level::Error, "Abos", &format!("{name}: {e}"));
                            errors.push(format!("{name}: {}", log::readable(&e)));
                        }
                    }
                }
                app.subs.save();
                app.subs_progress = Some((done, total));
                cx.notify();
                });
                if ok.is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |app, cx| {
                app.subs.last_refresh = stats::now() as i64;
                app.subs.save();
                app.subs_busy = false;
                app.subs_progress = None;
                app.subs_login = login;
                app.subs_error = (!errors.is_empty()).then(|| errors.join(" · "));
                app.load_thumbs(cx);
                cx.notify();
                if std::mem::take(&mut app.subs_again) {
                    app.refresh_subs(cx);
                }
            });
        })
        .detach();
    }

    fn load_thumbs(&mut self, cx: &mut Context<Self>) {
        let items = self.subs.items.clone();
        let keep: Vec<PathBuf> = self.jobs.iter().map(|j| &j.url).chain(self.subs.progress.keys()).chain(self.subs.later.iter().map(|l| &l.url)).filter_map(|u| subs::thumb_for_url(u)).map(|(p, _)| p).collect();
        cx.spawn(async move |this, cx| {
            let new = cx
                .background_executor()
                .spawn(async move {
                    let new = subs::fetch_thumbs(&items);
                    subs::prune_thumbs(&items, &keep);
                    new
                })
                .await;
            if new {
                let _ = this.update(cx, |app, cx| {
                    app.thumbs_epoch += 1;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn add_sub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.ui.sub_input.read(cx).value().trim().to_string();
        if self.subscribe(&raw, cx) {
            self.ui.sub_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    /// Kanal, Playlist oder Feed abonnieren. `false`, wenn der Link nicht passt.
    fn subscribe(&mut self, raw: &str, cx: &mut Context<Self>) -> bool {
        if !player::is_link(Path::new(raw)) {
            return false;
        }
        let url = subs::normalize_url(raw);
        if self.subscribing.contains(&url) {
            return true;
        }
        if self.subs.has_sub(&url, None) {
            self.sub_result(Ok("Dieses Abo gibt es schon".into()), cx);
            return true;
        }
        let Some((bin, _)) = ytdlp::resolve(&self.cfg) else {
            self.sub_result(Err("yt-dlp nicht gefunden – siehe Einstellungen".into()), cx);
            return false;
        };
        self.subscribing.push(url.clone());
        cx.notify();
        let cookies = self.cfg.cookies_browser.clone();
        cx.spawn(async move |this, cx| {
            let fetch_url = url.clone();
            let res = cx.background_executor().spawn(async move { subs::fetch(&bin, &fetch_url, &cookies) }).await;
            let _ = this.update(cx, |app, cx| {
                app.subscribing.retain(|u| *u != url);
                let result = match res {
                    // Erst jetzt ist die Kanal-ID bekannt
                    Ok(feed) if app.subs.has_sub(&url, feed.channel_id.as_deref()) => Ok(format!("{} ist schon abonniert", feed.name)),
                    Ok(feed) => {
                        let text = format!("Abonniert: {}", feed.name);
                        app.subs.subs.push(subs::Subscription { url: url.clone(), name: feed.name, channel_id: feed.channel_id, hide_words: String::new() });
                        app.subs.merge(&url, feed.items, false);
                        app.subs.save();
                        app.load_thumbs(cx);
                        Ok(text)
                    }
                    Err(e) => {
                        log::push(log::Level::Error, "Abos", &format!("{url}: {e}"));
                        Err(format!("Abo nicht möglich: {}", log::readable(&e)))
                    }
                };
                app.sub_result(result, cx);
            });
        })
        .detach();
        true
    }

    /// Ergebnis zeigen; ist das Fenster im Tray, als Benachrichtigung
    fn sub_result(&mut self, res: Result<String, String>, cx: &mut Context<Self>) {
        let (text, error) = match res {
            Ok(t) => (t, false),
            Err(t) => (t, true),
        };
        if self.window.is_none() {
            notify::message(&text);
        }
        self.show_notice(Notice { text, error, ..Default::default() }, cx);
    }

    fn render_subs(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, border, card_bg, success, accent, fg, on_accent) =
            (theme.muted_foreground, theme.border, theme.secondary, theme.success, theme.primary, theme.foreground, theme.primary_foreground);
        let grid = self.cfg.subs_tiles;

        let status = if self.subs_busy {
            match self.subs_progress {
                Some((done, total)) if total > 8 => format!("Wird abgefragt… {done} von {total}"),
                _ => "Wird abgefragt…".to_string(),
            }
        } else if self.subs.last_refresh > 0 {
            let mins = (stats::now() as i64 - self.subs.last_refresh).max(0) / 60;
            let ago = match mins {
                0 => "gerade eben".to_string(),
                1 => "vor 1 Min.".to_string(),
                m => format!("vor {m} Min."),
            };
            format!("Aktualisiert {ago} · geladen wird nur per Klick")
        } else {
            "Automatisch alle 30 Min. · geladen wird nur per Klick".to_string()
        };

        let view_btn = |id: &'static str, label: &'static str, icon: IconName, on: bool, cx: &mut Context<Self>| {
            let b = Button::new(id).small().icon(icon).tooltip(label);
            let b = if on { b } else { b.ghost() };
            b.on_click(cx.listener(move |this, _, _, cx| {
                this.cfg.subs_tiles = id == "view-grid";
                this.cfg.save();
                cx.notify();
            }))
        };
        let filter = self.sub_filter.clone();
        let hide = self.hide();
        let search = self.ui.sub_search.read(cx).value().to_string();
        let searching = !search.trim().is_empty();
        let in_view = |i: &&subs::FeedItem| filter.as_deref().is_none_or(|f| i.sub_url == f) && subs::matches_search(i, &search);
        let unwatched: Vec<String> = self.subs.shown(&hide).filter(in_view).filter(|i| !i.watched).map(|i| i.url.clone()).collect();
        let mark_all = Button::new("mark-all")
            .icon(IconName::Eye)
            .label("Alle als gesehen")
            .tooltip(match (searching, filter.is_some()) {
                (true, _) => "Alle gefundenen Videos als gesehen markieren",
                (_, true) => "Alle Videos dieses Kanals als gesehen markieren",
                _ => "Alle Videos aller Abos als gesehen markieren",
            })
            .disabled(unwatched.is_empty())
            .on_click(cx.listener(move |this, _, _, cx| {
                let undo = this.subs.mark_all_watched(unwatched.clone());
                this.subs.save();
                let text = match undo.len() {
                    1 => "1 Video als gesehen markiert".to_string(),
                    n => format!("{n} Videos als gesehen markiert"),
                };
                this.show_notice(Notice { text, undo, ..Default::default() }, cx);
                cx.notify();
            }));
        let header = h_flex()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_xl().font_weight(FontWeight::BOLD).child("Abos"))
                    .child(div().text_xs().text_color(muted).truncate().child(status))
                    .when_some(self.subs_error.clone(), |this, e| this.child(div().text_xs().text_color(theme.danger).truncate().child(e))),
            )
            .when(self.subs_error.is_some() && self.subs_login && self.can_use_login(), |d| {
                d.child(Self::login_button("subs-login").on_click(cx.listener(|this, _, window, cx| {
                    this.use_firefox_login(window, cx);
                    this.refresh_subs(cx);
                })))
            })
            .child(
                h_flex()
                    .gap_0p5()
                    .p_0p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .child(view_btn("view-list", "Liste", IconName::List, !grid, cx))
                    .child(view_btn("view-grid", "Kacheln", IconName::LayoutGrid, grid, cx)),
            )
            .child(
                Button::new("sub-refresh")
                    .icon(IconName::RefreshCw)
                    .tooltip("Jetzt aktualisieren")
                    .loading(self.subs_busy)
                    .disabled(self.subs.subs.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_subs(cx))),
            )
            .when(!self.subs.subs.is_empty(), |d| d.child(mark_all))
            .child(Button::new("sub-open").primary().icon(IconName::Rss).label("Kanal abonnieren").on_click(cx.listener(|this, _, window, cx| {
                this.sub_add_open = !this.sub_add_open;
                if this.sub_add_open {
                    this.ui.sub_input.update(cx, |s, cx| s.focus(window, cx));
                }
                cx.notify();
            })));

        let add_row = h_flex()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.ui.sub_input)))
            .child(
                Button::new("sub-add")
                    .primary()
                    .icon(IconName::Plus)
                    .label("Abonnieren")
                    .loading(!self.subscribing.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.add_sub(window, cx))),
            )
            .child(
                Button::new("sub-import")
                    .icon(IconName::Upload)
                    .label("Importieren")
                    .tooltip("Abo-Liste als CSV: Export aus Hyperbolic oder Google Takeout. Vorhandene Abos bleiben")
                    .on_click(cx.listener(|this, _, window, cx| this.open_file("Abo-Liste wählen", window, cx, Self::import_subs))),
            )
            .when(!self.subs.subs.is_empty(), |d| {
                d.child(
                    Button::new("sub-export")
                        .icon(IconName::Download)
                        .label("Exportieren")
                        .tooltip("Alle Abos als CSV-Datei speichern")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let csv = subs::to_csv(&this.subs.subs);
                            this.save_as("hyperbolic-abos.csv", csv, "Abos gespeichert", cx);
                        })),
                )
            });

        // Kanal-Chips: Klick filtert, × (am gewählten Kanal) entfernt das Abo
        let chip = |id: (&'static str, usize), label: String, selected: bool, target: Option<String>, removable: Option<String>, cx: &mut Context<Self>| {
            h_flex()
                .id(id)
                .gap_1()
                .h(px(34.))
                .pl_3()
                .pr(px(if removable.is_some() { 4. } else { 12. }))
                .rounded_full()
                .border_1()
                .border_color(if selected { accent } else { border })
                .when(selected, |d| d.bg(accent).font_weight(FontWeight::SEMIBOLD))
                .text_sm()
                .text_color(if selected { on_accent } else { fg })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.sub_filter = target.clone();
                    this.subs_limit = SUBS_PAGE;
                    this.sync_sub_words(window, cx);
                    cx.notify();
                }))
                .child(label)
                .when_some(removable, |d, url| {
                    d.child(
                        Button::new(("sub-rm", id.1))
                            .primary()
                            .xsmall()
                            .icon(IconName::X)
                            .tooltip("Abo entfernen")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.subs.remove(&url);
                                if this.sub_filter.as_deref() == Some(url.as_str()) {
                                    this.sub_filter = None;
                                }
                                this.subs.save();
                                cx.stop_propagation();
                                cx.notify();
                            })),
                    )
                })
        };
        let mut chips = h_flex().gap_2().flex_wrap().items_center().child(chip(
            ("chip-all", 0),
            format!("Alle · {}", self.subs.shown(&hide).count()),
            filter.is_none(),
            None,
            None,
            cx,
        ));
        for (i, sub) in self.subs.subs.iter().enumerate() {
            let sel = filter.as_deref() == Some(sub.url.as_str());
            chips = chips.child(chip(("chip", i + 1), sub.name.clone(), sel, Some(sub.url.clone()), sel.then(|| sub.url.clone()), cx));
        }
        // Bei vielen Abos (Import) scrollen die Chips, statt die Seite zu füllen
        let chips = div().id("chips").flex_none().max_h(px(118.)).overflow_y_scroll().child(chips);
        let tools = h_flex()
            .gap_4()
            .child(div().w(px(320.)).child(Input::new(&self.ui.sub_search).cleanable(true).prefix(Icon::new(IconName::Search).text_color(muted))))
            .child(div().flex_1())
            .child(
            Switch::new("hide-dl")
                .checked(self.cfg.subs_hide_watched)
                .label("Gesehene ausblenden")
                .on_click(cx.listener(|this, v: &bool, _, cx| {
                    this.cfg.subs_hide_watched = *v;
                    this.cfg.save();
                    cx.notify();
                })),
        );

        // Stichwörter nur für den gewählten Kanal
        let words_row = filter.as_deref().map(|f| {
            let n = self.subs.items.iter().filter(|i| i.sub_url == f && hide.word_hit(i)).count();
            h_flex()
                .gap_3()
                .text_sm()
                .child(div().flex_none().text_color(muted).child("Bei diesem Kanal ausblenden:"))
                .child(div().flex_1().child(Input::new(&self.ui.sub_words).cleanable(true)))
                .when(n > 0, |d| d.child(div().flex_none().text_xs().text_color(muted).child(if n == 1 { "1 Video ausgeblendet".to_string() } else { format!("{n} Videos ausgeblendet") })))
        });

        let mut items: Vec<(usize, &subs::FeedItem)> =
            self.subs.shown(&hide).filter(in_view).filter(|i| !(self.cfg.subs_hide_watched && i.watched)).enumerate().collect();
        let more = items.len().saturating_sub(self.subs_limit);
        items.truncate(self.subs_limit);
        let more_btn = (more > 0).then(|| {
            h_flex().justify_center().pb_6().child(Button::new("subs-more").label(format!("Weitere anzeigen · noch {more}")).on_click(cx.listener(|this, _, _, cx| {
                this.subs_limit += SUBS_PAGE;
                cx.notify();
            })))
        });

        // Ohne Download direkt in mpv ansehen
        let can_stream = player::mpv_available();
        let stream_btn = |i: usize, item: &subs::FeedItem, cx: &mut Context<Self>| {
            let url = item.url.clone();
            can_stream.then(|| {
                Button::new(("sub-stream", i))
                    .ghost()
                    .small()
                    .icon(IconName::Play)
                    .tooltip(match self.subs.progress(&item.url) {
                        Some(p) => format!("Streamen ab {} (ohne Download)", fmt_eta(p.pos as u64)),
                        None => "Streamen (ohne Download)".to_string(),
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let q = this.cfg.quality;
                        this.stream(&url, q, cx);
                    }))
            })
        };
        // Aktion je Video: Laden / Lädt… / Geladen (+ Abspielen bzw. Erneut laden)
        let action = |i: usize, item: &subs::FeedItem, cx: &mut Context<Self>| -> AnyElement {
            let job = self.jobs.iter().rev().find(|j| j.url == item.url);
            let file = job.and_then(|j| j.files.iter().find(|f| f.exists()).cloned());
            let url = item.url.clone();
            match job.map(|j| &j.state) {
                Some(JobState::Running) | Some(JobState::Queued) => {
                    let pct = job.and_then(|j| j.fraction).map(|f| format!(" {:.0} %", f * 100.0)).unwrap_or_default();
                    div().text_xs().text_color(muted).child(format!("Lädt…{pct}")).into_any_element()
                }
                _ if item.downloaded => {
                    let play = file.map(|f| self.play_request(&item.url, &f));
                    h_flex()
                        .gap_1()
                        .child(h_flex().gap_1().text_xs().text_color(success).child(Icon::new(IconName::CircleCheck).text_color(success)).child("Geladen"))
                        .map(|this| match play {
                            Some(play) => this.child(
                                Button::new(("sub-play", i))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Play)
                                    .tooltip(match self.subs.progress(&play.key) {
                                        Some(p) if play.use_mpv && player::mpv_available() => format!("Fortsetzen bei {}", fmt_eta(p.pos as u64)),
                                        _ => "Abspielen".to_string(),
                                    })
                                    .on_click(move |_, _, _| play.play_in_background()),
                            ),
                            None => this.children(stream_btn(i, item, cx)).child(
                                Button::new(("sub-redl", i))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::RotateCw)
                                    .tooltip("Datei nicht mehr vorhanden – erneut laden")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let q = this.cfg.quality;
                                        this.add_urls(&url, q, cx);
                                    })),
                            ),
                        })
                        .into_any_element()
                }
                _ => h_flex()
                    .gap_1()
                    .children(stream_btn(i, item, cx))
                    .child(
                        Button::new(("sub-dl", i))
                            .small()
                            .icon(IconName::Download)
                            .label("Laden")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let q = this.cfg.quality;
                                this.add_urls(&url, q, cx);
                            })),
                    )
                    .into_any_element(),
            }
        };
        // Auge: gesehen/ungesehen von Hand umschalten
        let eye = |i: usize, item: &subs::FeedItem, cx: &mut Context<Self>| {
            let (url, watched) = (item.url.clone(), item.watched);
            Button::new(("sub-eye", i))
                .ghost()
                .xsmall()
                .icon(if watched { IconName::EyeOff } else { IconName::Eye })
                .tooltip(if watched { "Als ungesehen markieren" } else { "Als gesehen markieren" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.subs.set_watched(&url, !watched) {
                        this.subs.save();
                    }
                    cx.notify();
                }))
        };
        let new_badge = || {
            div()
                .px_1p5()
                .rounded_sm()
                .text_xs()
                .font_weight(FontWeight::BOLD)
                .bg(accent)
                .text_color(on_accent)
                .child("NEU")
        };
        let thumb_with_overlays = |item: &subs::FeedItem, w: f32, h: f32, cx: &App| {
            let p = Some(subs::thumb_path(item)).filter(|p| p.exists());
            let base = self.thumb(p, w, h, false, cx);
            base.when(item.watched, |d| d.opacity(0.45))
                .when_some(self.subs.progress(&item.url), |d, p| {
                    d.child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .h(px(4.))
                            .bg(gpui_kit::black().opacity(0.6))
                            .child(div().h_full().bg(accent).w(relative(p.fraction()))),
                    )
                })
                .when_some(item.duration, |d, dur| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(6.))
                            .bottom(px(6.))
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .bg(gpui_kit::black().opacity(0.75))
                            .text_color(gpui_kit::white())
                            .child(fmt_eta(dur as u64)),
                    )
                })
        };

        let list: AnyElement = if self.subs.subs.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(Icon::new(IconName::Rss).size_8())
                .child("Noch keine Abos")
                .child(div().text_xs().child("Kanal-Link oben einfügen, z. B. https://www.youtube.com/@kanalname"))
                .into_any_element()
        } else if items.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child(if searching { "Nichts gefunden" } else { "Keine Videos für diese Auswahl" })
                .into_any_element()
        } else if grid {
            let cards: Vec<AnyElement> = items
                .into_iter()
                .map(|(i, item)| {
                    let tile = self.sub_tile(item, filter.is_none(), cx);
                    self.render_tile(("sub-tile", i), tile, cx)
                })
                .collect();
            div()
                .id(("subs-grid", self.thumbs_epoch as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(div().grid().grid_cols(self.tile_columns(window)).gap_x(px(home::TILE_GAP)).gap_y_6().pr_2().pb_6().children(cards))
                .children(more_btn)
                .into_any_element()
        } else {
            let rows = items.into_iter().map(|(i, item)| {
                let mut meta = vec![item.channel.clone(), subs::fmt_relative(item.time())];
                if let Some(d) = item.duration {
                    meta.push(fmt_eta(d as u64));
                }
                if let Some(p) = self.subs.progress(&item.url) {
                    meta.push(format!("bis {} gesehen", fmt_eta(p.pos as u64)));
                } else if item.watched {
                    meta.push("gesehen".into());
                }
                h_flex()
                    .gap_4()
                    .p_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(thumb_with_overlays(item, 128., 72., cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .min_w_0()
                                    .when(item.is_new, |d| d.child(new_badge()))
                                    .child(div().min_w_0().font_weight(FontWeight::SEMIBOLD).truncate().child(item.title.clone())),
                            )
                            .child(div().text_xs().text_color(muted).truncate().child(meta.join("  ·  "))),
                    )
                    .child(h_flex().flex_none().gap_2().child(eye(i, item, cx)).child(Self::act_button(("sub-later", i), self.later_act(&item.url, cx)).xsmall()).child(action(i, item, cx)))
            });
            div()
                .id(("subs-list", self.thumbs_epoch as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(v_flex().gap_2().pr_2().pb_6().children(rows))
                .children(more_btn)
                .into_any_element()
        };

        v_flex()
            .size_full()
            .px_8()
            .pt_6()
            .gap_4()
            .child(header)
            .when(self.sub_add_open || self.subs.subs.is_empty(), |d| d.child(add_row))
            .when(!self.subs.subs.is_empty(), |this| this.child(tools).child(chips).children(words_row))
            .child(list)
    }

    fn render_stats(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use stats::{fmt_bytes, fmt_date, fmt_duration};
        let theme = cx.theme();
        // Akzentfarbe wie im App-Icon
        let primary = theme.primary;
        let (muted, border, card_bg) = (theme.muted_foreground, theme.border, theme.secondary);
        let s = self.stats.summary();
        let d = self.stats.download_summary();

        if s.videos == 0 && d.count == 0 && self.stats.streams.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(Icon::new(IconName::ChartColumn).size_8())
                .child("Noch keine Statistik")
                .child(
                    div()
                        .text_xs()
                        .max_w(px(420.))
                        .text_center()
                        .child("Sobald du etwas herunterlädst oder streamst, siehst du hier Gesamtlänge und Datenmenge – und bei YouTube mit SponsorBlock, wie viel Werbung, Intros & Co. dir erspart geblieben sind."),
                )
                .into_any_element();
        }

        let card = |label: &str, value: String, hint: Option<String>| {
            v_flex()
                .flex_1()
                .min_w(px(150.))
                .p_3()
                .gap_1()
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(card_bg)
                .child(div().text_xs().text_color(muted).child(label.to_string()))
                .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(value))
                .when_some(hint, |this, h| this.child(div().text_xs().text_color(muted).child(h)))
        };

        // ---- Downloads insgesamt ----
        let avg = |total: u64, n: usize| if n > 0 { total / n as u64 } else { 0 };
        let dl_cards = h_flex()
            .items_stretch()
            .gap_3()
            .flex_wrap()
            .child(card(
                "Downloads",
                d.count.to_string(),
                d.first.map(|f| format!("seit {}", fmt_date(f))),
            ))
            .child(card("Gesamtlänge", fmt_duration(d.duration), None))
            .child(card(
                "Datenmenge",
                fmt_bytes(d.bytes),
                Some(format!("Ø {} pro Datei", fmt_bytes(avg(d.bytes, d.count)))),
            ))
            .child(card(
                "Letzte 30 Tage",
                fmt_bytes(d.last_30_bytes),
                Some(format!("{} Downloads · {}", d.last_30_count, fmt_duration(d.last_30_duration))),
            ));
        let site_max = d.by_site.first().map_or(1, |x| x.2).max(1);
        let sites = (d.by_site.len() > 1).then(|| {
            v_flex().gap_2().children(d.by_site.iter().map(|(site, n, bytes)| {
                h_flex()
                    .gap_3()
                    .text_sm()
                    .child(div().w(px(190.)).flex_none().truncate().child(format!("{site} ({n})")))
                    .child(
                        div()
                            .flex_1()
                            .h(px(10.))
                            .rounded_full()
                            .bg(border)
                            .child(div().h_full().rounded_full().bg(primary).w(relative(*bytes as f32 / site_max as f32))),
                    )
                    .child(div().w(px(110.)).flex_none().text_right().text_color(muted).child(fmt_bytes(*bytes)))
            }))
        });
        let downloads = Self::section("Downloads insgesamt").child(dl_cards).children(sites);
        let streams = (!self.stats.streams.is_empty()).then(|| {
            let all = &self.stats.streams;
            let watched: f64 = all.iter().map(|x| x.watched).sum();
            let bytes = all.iter().map(|x| x.bytes).sum::<f64>() as u64;
            Self::section("Gestreamt").child(
                h_flex()
                    .items_stretch()
                    .gap_3()
                    .flex_wrap()
                    .child(card("Videos", all.len().to_string(), None))
                    .child(card("Geschaut", fmt_duration(watched), None))
                    .child(card("Datenmenge", format!("~{}", fmt_bytes(bytes)), Some("aus der Geschwindigkeit berechnet".into()))),
            )
        });

        let first = self.stats.sponsor_entries().map(|(e, _)| e.timestamp).min().unwrap_or(0);
        let hero = v_flex()
            .p_5()
            .gap_1()
            .rounded_lg()
            .border_1()
            .border_color(primary)
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .text_color(muted)
                    .child(Icon::new(IconName::Clock).text_color(primary))
                    .child(format!("Gesparte Zeit seit {}", fmt_date(first))),
            )
            .child(div().text_3xl().font_weight(FontWeight::BOLD).child(fmt_duration(s.sponsor_total())))
            .child(div().text_xs().text_color(muted).child(format!(
                "{} herausgeschnitten  ·  {} beim Streamen übersprungen  ·  {} als Kapitel markiert",
                fmt_duration(s.removed),
                fmt_duration(s.skipped),
                fmt_duration(s.marked)
            )));

        let pct = |a: usize, b: usize| if b > 0 { a * 100 / b } else { 0 };
        let cards = h_flex()
            .items_stretch()
            .gap_3()
            .flex_wrap()
            .child(card("Videos analysiert", s.videos.to_string(), None))
            .child(card(
                "Mit Segmenten",
                s.videos_with_segments.to_string(),
                Some(format!("{} % der Videos", pct(s.videos_with_segments, s.videos))),
            ))
            .child(card("Segmente", s.segments.to_string(), None))
            .child(card(
                "Anteil an Laufzeit",
                format!("{:.1} %", s.share() * 100.0),
                Some(format!("von {}", fmt_duration(s.total_duration))),
            ))
            .child(card("Letzte 30 Tage", fmt_duration(s.last_30_days), None));

        let max = s.by_category.first().map_or(1.0, |c| c.1).max(1.0);
        let label_of = |key: &str| {
            SB_CATEGORIES.iter().find(|(k, _)| *k == key).map_or(key.to_string(), |(_, l)| l.to_string())
        };
        let bars = Self::section("Nach Kategorie").children(s.by_category.iter().map(|(cat, secs)| {
            h_flex()
                .gap_3()
                .text_sm()
                .child(div().w(px(190.)).flex_none().truncate().child(label_of(cat)))
                .child(
                    div()
                        .flex_1()
                        .h(px(10.))
                        .rounded_full()
                        .bg(border)
                        .child(div().h_full().rounded_full().bg(primary).w(relative((*secs / max) as f32))),
                )
                .child(div().w(px(110.)).flex_none().text_right().text_color(muted).child(fmt_duration(*secs)))
        }));

        let recent = Self::section("Zuletzt").children(self.stats.recent(15).into_iter().map(|(e, streamed)| {
            let cut = if streamed { "übersprungen" } else { "geschnitten" };
            let saved = e.sponsor_seconds();
            let mode = match (e.has(SbAction::Remove), e.has(SbAction::Mark)) {
                (true, true) => format!("{cut} + markiert"),
                (true, false) => cut.to_string(),
                _ => "markiert".to_string(),
            };
            h_flex()
                .gap_3()
                .py_1()
                .text_sm()
                .border_b_1()
                .border_color(border)
                .child(div().w(px(86.)).flex_none().text_xs().text_color(muted).child(fmt_date(e.timestamp)))
                .child(div().flex_1().min_w_0().truncate().child(if e.title.is_empty() { e.id.clone() } else { e.title.clone() }))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{} Segm. · {mode}", e.segments.len())),
                )
                .child(div().w(px(110.)).flex_none().text_right().font_weight(FontWeight::MEDIUM).child(fmt_duration(saved)))
        }));

        let reset = h_flex()
            .gap_2()
            .items_center()
            .child(div().flex_1().min_w_0().truncate().text_xs().text_color(muted).child(format!("Gespeichert in {}", stats::Stats::path().display())))
            .when(self.confirm_reset, |this| {
                this.child(
                    Button::new("reset-no")
                        .ghost()
                        .small()
                        .label("Abbrechen")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_reset = false;
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("reset")
                    .flex_none()
                    .small()
                    .icon(IconName::Trash)
                    .label(if self.confirm_reset && self.sync.active() { "Auf allen Geräten löschen" } else if self.confirm_reset { "Wirklich alles löschen" } else { "Statistik zurücksetzen" })
                    .when(self.confirm_reset, |b| b.danger())
                    .when(!self.confirm_reset, |b| b.ghost())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.confirm_reset {
                            this.stats = stats::Stats::default();
                            this.stats.save();
                        }
                        this.confirm_reset = !this.confirm_reset;
                        cx.notify();
                    })),
            );

        div()
            .id("stats")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_6()
                    .gap_6()
                    .max_w(px(900.))
                    .child(downloads)
                    .children(streams)
                    .child(div().h(px(1.)).bg(border))
                    .when(s.videos == 0, |this| {
                        this.child(
                            Self::section("SponsorBlock").child(
                                div()
                                    .text_sm()
                                    .text_color(muted)
                                    .child("Noch keine YouTube-Videos mit aktivem SponsorBlock geladen oder gestreamt."),
                            ),
                        )
                    })
                    .when(s.videos > 0, |this| {
                        this.child(Self::section("SponsorBlock").child(hero).child(cards))
                            .child(bars)
                            .child(recent)
                    })
                    .child(reset),
            )
            .into_any_element()
    }

    fn section(title: &str) -> Div {
        v_flex().child(div().pb_2().text_lg().font_weight(FontWeight::BOLD).child(title.to_string()))
    }

    /// Zeile: links Name und Erklärung, rechts das Bedienelement (rutscht bei wenig Platz darunter)
    fn row(label: &str, hint: Option<&str>, control: impl IntoElement, muted: Hsla) -> Div {
        h_flex()
            .flex_wrap()
            .gap_x_6()
            .gap_y_2()
            .py_4()
            .border_b_1()
            .border_color(muted.opacity(0.2))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(230.))
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label.to_string()))
                    .when_some(hint, |this, h| this.child(div().text_xs().text_color(muted).child(h.to_string()))),
            )
            .child(div().flex_none().max_w_full().child(control))
    }

    fn cfg_check(
        &self,
        id: &'static str,
        label: &'static str,
        get: fn(&Config) -> bool,
        set: fn(&mut Config, bool),
        cx: &mut Context<Self>,
    ) -> Checkbox {
        Checkbox::new(id).label(label).checked(get(&self.cfg)).on_click(cx.listener(move |this, v: &bool, _, cx| {
            set(&mut this.cfg, *v);
            this.cfg.save();
            cx.notify();
        }))
    }

    fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;

        let cards: Vec<AnyElement> = [Design::Light, Design::Grey, Design::Dark].into_iter().enumerate().map(|(i, d)| self.design_card(i, d, cx)).collect();
        let look = Self::section("Aussehen")
            .child(
                v_flex()
                    .gap_3()
                    .pb_4()
                    .border_b_1()
                    .border_color(muted.opacity(0.2))
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Design"))
                    .child(h_flex().flex_wrap().gap_3().children(cards))
                    .child(Checkbox::new("design-system").label("Dem System folgen").checked(self.cfg.design == Design::System).on_click(cx.listener(|this, v: &bool, window, cx| {
                        let d = if *v {
                            Design::System
                        } else if cx.theme().mode.is_dark() {
                            Design::Dark
                        } else {
                            Design::Light
                        };
                        this.set_design(d, window, cx);
                    }))),
            )
            .child(Self::row(
                "Akzentfarbe",
                Some("Färbt Knöpfe, Fortschritt, Markierungen und Zähler"),
                {
                    let current = accent::parse(&self.cfg.accent);
                    let fg = cx.theme().foreground;
                    let swatches = h_flex().gap_2().flex_wrap().children(accent::PRESETS.iter().enumerate().map(|(i, (name, hex))| {
                        let c = accent::parse(hex).unwrap();
                        let selected = current == Some(c);
                        let hex = hex.to_string();
                        div()
                            .id(("accent", i))
                            .size(px(28.))
                            .rounded_full()
                            .bg(c)
                            .cursor_pointer()
                            .border_2()
                            .border_color(if selected { fg } else { c })
                            .tooltip({
                                let name = name.to_string();
                                move |window, cx| gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_accent(&hex, window, cx);
                                let h = hex.clone();
                                this.ui.accent_input.update(cx, |s, cx| s.set_value(h, window, cx));
                            }))
                    }));
                    v_flex().gap_2().child(swatches).child(
                        h_flex()
                            .gap_2()
                            .child(div().text_xs().text_color(muted).child("Eigene Farbe (Hex):"))
                            .child(div().w(px(120.)).child(Input::new(&self.ui.accent_input).small())),
                    )
                },
                muted,
            ))
            .child(Self::row(
                "Schmale Seitenleiste",
                Some("Nur Symbole, mehr Platz für Videos"),
                self.cfg_check("slim", "Nur Symbole", |c| c.sidebar_slim, |c, v| c.sidebar_slim = v, cx),
                muted,
            ))
            .child(Self::row(
                "Startseite",
                Some("Damit geht Hyperbolic auf"),
                h_flex().gap_1().children(StartPage::ALL.into_iter().enumerate().map(|(i, p)| {
                    let b = Button::new(("start-page", i)).small().label(p.label());
                    let b = if p == self.cfg.start_page { b.primary() } else { b.ghost() };
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.start_page = p;
                        this.cfg.save();
                        cx.notify();
                    }))
                })),
                muted,
            ));

        let general = Self::section("Allgemein")
            .child(Self::row(
                "Zielordner",
                Some("Alle Downloads landen hier"),
                h_flex()
                    .w(px(400.))
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.ui.dir_input)))
                    .child(
                        Button::new("browse")
                            .icon(IconName::FolderOpen)
                            .label("Wählen…")
                            .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
                    ),
                muted,
            ))
            .child(Self::row(
                "Dateiname",
                Some("yt-dlp-Vorlage"),
                div().w(px(400.)).child(Input::new(&self.ui.template_input)),
                muted,
            ))
            .child(Self::row(
                "Playlists",
                None,
                self.cfg_check("pl", "Bei Playlist-Links alle Videos laden", |c| c.download_playlists, |c, v| c.download_playlists = v, cx),
                muted,
            ))
            .child(Self::row(
                "Nach einem Neustart",
                Some("Download-Liste bleibt erhalten; Fertige, deren Datei fehlt (z. B. RAM-Disk), werden aussortiert"),
                self.cfg_check("resume", "Unterbrochene Downloads fortsetzen", |c| c.resume_downloads, |c, v| c.resume_downloads = v, cx),
                muted,
            ))
            .child(Self::row(
                "Abspielen",
                Some(if player::mpv_available() {
                    "Erstes Video startet mpv, jedes weitere wird an die Playlist angehängt"
                } else {
                    "mpv nicht gefunden (sudo pacman -S mpv) – bis dahin Standard-Player"
                }),
                self.cfg_check("mpv", "Mit mpv abspielen und einreihen", |c| c.use_mpv, |c, v| c.use_mpv = v, cx),
                muted,
            ))
            .child(Self::row(
                "Nach dem Ansehen",
                Some("Löscht die Datei, wenn sie in mpv zu mindestens 90 % lief und du zum nächsten Video gehst oder mpv schließt"),
                self.cfg_check("delete-watched", "Datei automatisch löschen", |c| c.delete_watched, |c, v| c.delete_watched = v, cx),
                muted,
            ))
            .child(Self::row(
                "Videos nur für Mitglieder",
                Some("Erscheinen in den Abos erst, wenn sie für alle frei sind"),
                self.cfg_check("hide-members", "In den Abos ausblenden", |c| c.subs_hide_members, |c, v| c.subs_hide_members = v, cx),
                muted,
            ))
            .child(Self::row(
                "Stichwörter ausblenden",
                Some("Videos mit diesen Wörtern im Titel fehlen in den Abos. Für einen einzelnen Kanal: dort den Kanal anklicken"),
                div().w(px(400.)).child(Input::new(&self.ui.hide_words)),
                muted,
            ))
            .child(Self::row(
                "Fortschritt speichern",
                Some("Stelle und Statistik beim Schauen. Seltener schont die SSD. Bei Pause und beim nächsten Video wird auch gespeichert, beim Schließen immer. Danach geht es gleich zum Sync-Server"),
                h_flex().gap_1().children([(1, "1 Min."), (5, "5 Min."), (15, "15 Min."), (0, "Nur beim Schließen")].into_iter().map(|(m, label)| {
                    let b = Button::new(("save-min", m as usize)).small().label(label);
                    let b = if m == self.cfg.save_minutes { b.primary() } else { b.ghost() };
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        this.cfg.save_minutes = m;
                        this.cfg.save();
                        cx.notify();
                    }))
                })),
                muted,
            ))
            .child(Self::row(
                "Zielordner voll",
                Some("Der Download wartet und läuft weiter, sobald genug Platz frei ist"),
                self.cfg_check("wait-space", "Auf freien Platz warten", |c| c.wait_for_space, |c, v| c.wait_for_space = v, cx),
                muted,
            ))
            .child(Self::row(
                "Benachrichtigungen",
                Some("„Fertig“ mit Abspielen/Ordner-Knopf, außerdem bei Fehlern"),
                self.cfg_check("notify", "Bei fertigen Downloads melden", |c| c.notifications, |c, v| c.notifications = v, cx),
                muted,
            ))
            .child(Self::row(
                "Beim Schließen",
                Some(if self.cfg.close_to_tray && self.tray.is_none() {
                    "Kein Tray gefunden – Schließen beendet Hyperbolic"
                } else {
                    "Downloads und Abos laufen im Hintergrund weiter. Beenden: Rechtsklick auf das Symbol"
                }),
                Checkbox::new("tray").label("In den Tray statt beenden").checked(self.cfg.close_to_tray).on_click(cx.listener(|this, v: &bool, _, cx| {
                    this.cfg.close_to_tray = *v;
                    this.cfg.save();
                    this.ensure_tray();
                    cx.notify();
                })),
                muted,
            ));

        let speed = Self::section("Geschwindigkeit")
            .child(Self::row(
                "Parallele Downloads",
                Some("Mehrere Videos gleichzeitig – bringt bei schneller Leitung am meisten"),
                div().w(px(120.)).child(Select::new(&self.ui.parallel_select)),
                muted,
            ))
            .child(Self::row(
                "Gleichzeitige Fragmente",
                Some("Pro Download (yt-dlp -N). Beschleunigt Livestreams, Twitch, Vimeo u. a.; normale YouTube-Videos laden ohnehin am Stück"),
                div().w(px(120.)).child(Select::new(&self.ui.fragments_select)),
                muted,
            ))
            .child(Self::row(
                "Mehrere Verbindungen pro Datei",
                Some("Lädt einzelne Dateien über aria2c in mehreren Teilen gleichzeitig. Wird bei YouTube automatisch nicht genutzt – dort ist yt-dlp allein schneller."),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(self.cfg_check("aria2", "aria2c verwenden", |c| c.use_aria2, |c, v| c.use_aria2 = v, cx))
                            .child(div().w(px(110.)).child(Select::new(&self.ui.aria2_select).title_prefix("× "))),
                    )
                    .when(self.cfg.use_aria2 && self.tools.as_ref().is_some_and(|t| t.aria2.is_none()), |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child("aria2 ist nicht installiert – Downloads laufen normal weiter. Installieren: sudo pacman -S aria2"),
                        )
                    }),
                muted,
            ));

        // ---- Qualität ----
        let quality = Self::section("Qualität & Format")
            .child(Self::row(
                "Standardqualität",
                Some("Gilt für jeden Download, außer du wählst unter „Downloads“ etwas anderes"),
                div().w(px(240.)).child(Select::new(&self.ui.quality_select)),
                muted,
            ))
            .child(Self::row(
                "Container",
                Some("Wird nur umgepackt, nie neu kodiert"),
                div().w(px(240.)).child(Select::new(&self.ui.container_select)),
                muted,
            ))
            .child(Self::row(
                "Einbetten",
                None,
                v_flex()
                    .gap_2()
                    .child(self.cfg_check("meta", "Metadaten", |c| c.embed_metadata, |c, v| c.embed_metadata = v, cx))
                    .child(self.cfg_check("thumb", "Thumbnail", |c| c.embed_thumbnail, |c, v| c.embed_thumbnail = v, cx))
                    .child(self.cfg_check("chap", "Kapitel", |c| c.embed_chapters, |c, v| c.embed_chapters = v, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(self.cfg_check("subs", "Untertitel:", |c| c.embed_subs, |c, v| c.embed_subs = v, cx))
                            .child(div().w(px(140.)).child(Input::new(&self.ui.subs_input).small())),
                    ),
                muted,
            ));

        // ---- SponsorBlock ----
        let segmented = |id: (&'static str, usize), current: Option<SbAction>, on: Rc<dyn Fn(SbAction, &mut App)>| {
            let mut row = h_flex().gap_1();
            for (i, a) in SbAction::ALL.into_iter().enumerate() {
                let on = on.clone();
                let b = Button::new((id.0, id.1 * 10 + i)).small().label(a.label());
                let b = match (current == Some(a), a) {
                    (true, SbAction::Remove) => b.danger(),
                    (true, SbAction::Mark) => b.primary(),
                    (true, SbAction::Ignore) => b.outline(),
                    (false, _) => b.ghost(),
                };
                row = row.child(b.on_click(move |_, _, cx| on(a, cx)));
            }
            row
        };
        let this = cx.entity();
        let set_all = {
            let this = this.clone();
            Rc::new(move |a: SbAction, cx: &mut App| {
                this.update(cx, |app, cx| {
                    for (k, _) in SB_CATEGORIES {
                        app.cfg.sponsor_actions.insert(k.to_string(), a);
                    }
                    app.cfg.save();
                    cx.notify();
                })
            }) as Rc<dyn Fn(SbAction, &mut App)>
        };
        let mut cats = v_flex();
        for (i, (key, label)) in SB_CATEGORIES.iter().enumerate() {
            let this = this.clone();
            let on = Rc::new(move |a: SbAction, cx: &mut App| {
                this.update(cx, |app, cx| {
                    app.cfg.sponsor_actions.insert(key.to_string(), a);
                    app.cfg.save();
                    cx.notify();
                })
            });
            cats = cats.child(Self::row(label, Some(sb_hint(key)), segmented(("sb", i), Some(self.cfg.sb_action(key)), on), muted));
        }
        let sponsor = Self::section("SponsorBlock")
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("Pro Kategorie: Ignorieren = nichts passiert · Markieren = wird ein Kapitel, nichts geht verloren · Schneiden = ffmpeg entfernt den Teil per Stream-Copy (schnell, kein Neu-Rendern)."),
            )
            .child(Self::row("Alle auf einmal", None, segmented(("sball", 0), None, set_all), muted))
            .child(cats)
            .child(Self::row(
                "Exakte Schnitte",
                Some("Nur beim Herausschneiden. Erzwingt Keyframes = Video wird neu kodiert (langsam). Aus: Schnitt am nächsten Keyframe, meist <1–2 s Abweichung."),
                self.cfg_check("precise", "Neu kodieren für framegenaue Schnitte", |c| c.sponsor_precise_cuts, |c, v| c.sponsor_precise_cuts = v, cx),
                muted,
            ));

        // ---- yt-dlp ----
        let tool_line = |ok: bool, text: String| {
            h_flex()
                .gap_2()
                .text_sm()
                .child(
                    Icon::new(if ok { IconName::CircleCheck } else { IconName::CircleX })
                        .text_color(if ok { cx.theme().success } else { cx.theme().danger }),
                )
                .child(div().min_w_0().truncate().child(text))
        };
        let tools = match &self.tools {
            None => v_flex().child(div().text_sm().text_color(muted).child("Prüfe…")),
            Some(t) => v_flex()
                .gap_1()
                .child(match &t.ytdlp {
                    Some((p, s, v)) => tool_line(true, format!("yt-dlp {v} ({}, {})", s.label(), p.display())),
                    None => tool_line(false, "yt-dlp nicht gefunden".into()),
                })
                .child(match &t.ffmpeg {
                    Some(v) => tool_line(true, format!("ffmpeg {v}")),
                    None => tool_line(false, "ffmpeg fehlt (sudo pacman -S ffmpeg)".into()),
                })
                .child(match &t.js_runtime {
                    Some(r) => tool_line(true, format!("JS-Runtime für YouTube: {r}")),
                    None => tool_line(false, "Keine JS-Runtime – YouTube braucht deno (sudo pacman -S deno)".into()),
                })
                // aria2 ist optional: nur anzeigen, wenn installiert oder eingeschaltet
                .children(match (&t.aria2, self.cfg.use_aria2) {
                    (Some(v), _) => Some(tool_line(true, format!("aria2c {v} (optional, für mehrere Verbindungen)"))),
                    (None, true) => Some(tool_line(false, "aria2c fehlt (sudo pacman -S aria2)".into())),
                    (None, false) => None,
                })
                .child(match &self.server_error {
                    None => tool_line(true, format!("Browser-Add-on: bereit (127.0.0.1:{})", server::PORT)),
                    Some(e) => tool_line(false, format!("Browser-Add-on nicht verfügbar: {e}")),
                })
                .children(match &self.integration {
                    Some(launch::Integration::Active) => {
                        Some(tool_line(true, "Startmenü-Eintrag & hyperbolic://-Links eingerichtet (Add-on kann die App starten)".into()))
                    }
                    Some(launch::Integration::Failed(e)) => Some(tool_line(false, format!("Desktop-Integration fehlgeschlagen: {e}"))),
                    Some(launch::Integration::NotAppImage) | None => None,
                }),
        };
        let ytdlp = Self::section("yt-dlp & Werkzeuge")
            .child(v_flex().gap_4().pb_4().border_b_1().border_color(muted.opacity(0.2)).child(tools).child(self.cfg_check(
                "autoupd",
                "yt-dlp beim Start aktualisieren (eigene Kopie) bzw. veraltetes System-yt-dlp melden",
                |c| c.auto_update_ytdlp,
                |c, v| c.auto_update_ytdlp = v,
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("upd")
                            .icon(IconName::RefreshCw)
                            .label(if ytdlp::managed_path().is_file() { "yt-dlp aktualisieren" } else { "Eigene yt-dlp-Kopie herunterladen" })
                            .loading(self.updating)
                            .on_click(cx.listener(|this, _, _, cx| this.update_ytdlp(cx))),
                    )
                    .child(
                        Button::new("recheck")
                            .ghost()
                            .label("Erneut prüfen")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_tools(cx))),
                    )
                    .when_some(self.update_msg.clone(), |this, m| this.child(div().text_xs().text_color(muted).child(m))),
            ))
            .child(Self::row(
                "Cookies aus Browser",
                Some("Für altersbeschränkte oder Mitglieder-Videos"),
                div().w(px(240.)).child(Select::new(&self.ui.cookies_select)),
                muted,
            ))
            .child(Self::row(
                "Eigener yt-dlp-Pfad",
                Some("Leer: verwaltete Kopie > System > AppImage"),
                div().w(px(400.)).child(Input::new(&self.ui.ytdlp_input)),
                muted,
            ));

        let groups = [("Aussehen", IconName::Palette), ("Allgemein", IconName::Settings), ("Qualität", IconName::Film), ("SponsorBlock", IconName::Scissors), ("Werkzeuge", IconName::Wrench), ("Sync", IconName::RefreshCw), ("Backup", IconName::Archive), ("Protokoll", IconName::ScrollText)];
        let tab = self.settings_tab;
        let selected_bg = cx.theme().secondary;
        let accent = cx.theme().primary;
        let tabs = v_flex().w(px(170.)).flex_none().gap_1().children(groups.into_iter().enumerate().map(|(i, (name, icon))| {
            h_flex()
                .id(("settings-tab", i))
                .gap_2p5()
                .px_3()
                .py_2()
                .rounded_lg()
                .cursor_pointer()
                .text_sm()
                .when(tab == i, |d| d.bg(selected_bg).font_weight(FontWeight::SEMIBOLD))
                .hover(|s| s.bg(selected_bg))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings_tab = i;
                    cx.notify();
                }))
                .child(Icon::new(icon).text_color(if tab == i { accent } else { muted }))
                .child(name)
        }));
        let group = match tab {
            0 => look,
            1 => general,
            2 => quality,
            3 => sponsor,
            5 => self.render_sync(cx),
            6 => Self::section("Backup")
                .child(Self::row(
                    "Backup erstellen",
                    Some("Eine Datei mit Einstellungen, Abos, gesehenen Videos, gemerkten Stellen, Merkliste und Statistik. Videos und Cookies sind nicht dabei"),
                    Button::new("backup-save").primary().icon(IconName::Save).label("Backup speichern").on_click(cx.listener(|this, _, _, cx| this.save_backup(cx))),
                    muted,
                ))
                .child(Self::row(
                    "Backup wiederherstellen",
                    Some("Ersetzt den jetzigen Stand. Vorher kommt eine Rückfrage"),
                    Button::new("backup-load")
                        .icon(IconName::RotateCcw)
                        .label("Datei wählen")
                        .on_click(cx.listener(|this, _, window, cx| this.open_file("Backup wählen", window, cx, Self::confirm_restore))),
                    muted,
                ))
                .child(Self::row("Nur die Abos", Some("Exportieren und Importieren geht auf der Abo-Seite unter „Kanal abonnieren“"), div(), muted)),
            LOG_TAB => self.render_log(cx),
            _ => v_flex()
                .gap_8()
                .child(ytdlp)
                .child(speed)
                .child(div().text_xs().text_color(muted).child(format!("Hyperbolic {}  ·  Einstellungen: {}", version(), Config::path().display()))),
        };
        v_flex()
            .size_full()
            .px_8()
            .pt_6()
            .gap_5()
            .child(div().text_xl().font_weight(FontWeight::BOLD).child("Einstellungen"))
            .child(
                h_flex().flex_1().min_h_0().items_start().gap_8().child(tabs).child(
                    // Eigene ID je Gruppe: jede beginnt oben
                    div()
                        .id(("settings", tab))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scrollbar()
                        .child(group.when(tab != LOG_TAB, |g| g.max_w(px(780.))).pr_3().pb_6()),
                ),
            )
    }

    /// Meldungen von yt-dlp, mpv und Hyperbolic seit dem Start (nur im Arbeitsspeicher)
    fn render_log(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (muted, danger, warning) = (theme.muted_foreground, theme.danger, theme.warning);
        let entries = log::entries();
        let empty = entries.is_empty();
        let lines = entries.into_iter().take(LOG_SHOWN).map(|e| {
            h_flex()
                .items_start()
                .gap_3()
                .text_xs()
                .child(div().w(px(56.)).flex_none().text_color(muted).child(e.time))
                .child(div().w(px(76.)).flex_none().text_color(muted).child(e.source))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .when(e.level == log::Level::Error, |d| d.text_color(danger))
                        .when(e.level == log::Level::Warn, |d| d.text_color(warning))
                        .child(e.text),
                )
        });
        v_flex()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_lg().font_weight(FontWeight::BOLD).child("Protokoll"))
                            .child(div().text_xs().text_color(muted).child("Nur im Arbeitsspeicher, nach dem Beenden weg. Neueste oben.")),
                    )
                    .child(Button::new("log-copy").small().icon(IconName::Copy).label("Kopieren").disabled(empty).on_click(cx.listener(|this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(log::as_text()));
                        this.show_notice(Notice { text: "Protokoll kopiert".into(), ..Default::default() }, cx);
                    })))
                    .child(Button::new("log-clear").small().icon(IconName::Trash).label("Leeren").disabled(empty).on_click(cx.listener(|_, _, _, cx| {
                        log::clear();
                        cx.notify();
                    }))),
            )
            .map(|d| if empty { d.child(div().text_sm().text_color(muted).child("Noch keine Meldungen")) } else { d.child(v_flex().gap_1p5().children(lines)) })
    }

    fn set_design(&mut self, d: Design, window: &mut Window, cx: &mut Context<Self>) {
        self.cfg.design = d;
        self.cfg.save();
        accent::apply_design(d, &self.cfg.accent, cx);
        window.refresh();
        cx.notify();
    }

    /// Kleine Vorschau eines Designs zum Anklicken
    fn design_card(&self, i: usize, d: Design, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let accent = theme.primary;
        let [bg, side, line, text]: [Hsla; 4] = accent::preview(d).map(|c| gpui_kit::rgb(c).into());
        let bar = |w: f32, h: f32, c: Hsla| div().w(relative(w)).h(px(h)).rounded_full().bg(c);
        v_flex()
            .id(("design", i))
            .w(px(122.))
            .p_2()
            .gap_2()
            .items_center()
            .rounded_xl()
            .bg(theme.secondary)
            .border_2()
            .border_color(if self.cfg.design == d { accent } else { theme.secondary })
            .cursor_pointer()
            .text_sm()
            .on_click(cx.listener(move |this, _, window, cx| this.set_design(d, window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .h(px(68.))
                    .items_start()
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(bg)
                    .border_1()
                    .border_color(line)
                    .child(div().w(px(30.)).h_full().bg(side).border_r_1().border_color(line))
                    .child(v_flex().flex_1().p_2p5().gap_2().child(bar(0.7, 6., text)).child(bar(0.9, 6., line)).child(div().w(px(34.)).h(px(14.)).rounded_sm().bg(accent))),
            )
            .child(d.label())
            .into_any_element()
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
