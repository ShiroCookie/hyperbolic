mod config;
mod ytdlp;

use config::{COOKIE_BROWSERS, Config, Container, Quality, SB_CATEGORIES, SponsorMode};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::*;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectState};
use gpui_kit::component::theme::{ActiveTheme, Theme, ThemeMode};
use gpui_kit::component::*;
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;
use ytdlp::{Event, ToolStatus};

type Choice = Entity<SelectState<SearchableVec<SharedString>>>;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Downloads,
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
}

struct HyperApp {
    cfg: Config,
    page: Page,
    jobs: Vec<Job>,
    next_id: usize,
    tx: Sender<(usize, Event)>,
    rx: Receiver<(usize, Event)>,
    tools: Option<ToolStatus>,
    updating: bool,
    update_msg: Option<String>,

    url_input: Entity<InputState>,
    quality_override: Choice,
    dir_input: Entity<InputState>,
    template_input: Entity<InputState>,
    subs_input: Entity<InputState>,
    ytdlp_input: Entity<InputState>,
    quality_select: Choice,
    container_select: Choice,
    sponsor_select: Choice,
    parallel_select: Choice,
    cookies_select: Choice,

    _subs: Vec<Subscription>,
    _poll: Task<()>,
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

fn fmt_eta(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl HyperApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = Config::load();
        let (tx, rx) = channel();

        let url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Link einfügen (YouTube, Vimeo, … – mehrere durch Leerzeichen getrennt)")
        });
        let text = |v: String, ph: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(v))
        };
        let dir_input = text(cfg.output_dir.to_string_lossy().into(), "Zielordner", window, cx);
        let template_input = text(cfg.filename_template.clone(), "%(title)s [%(id)s].%(ext)s", window, cx);
        let subs_input = text(cfg.sub_langs.clone(), "de,en", window, cx);
        let ytdlp_input = text(cfg.ytdlp_path.clone(), "leer = automatisch", window, cx);

        let q_labels: Vec<&str> = Quality::ALL.iter().map(|q| q.label()).collect();
        let mut o_labels = vec!["Standard"];
        o_labels.extend(&q_labels);
        let quality_override = choice(&o_labels, 0, window, cx);
        let quality_select = choice(&q_labels, index_of(&Quality::ALL, &cfg.quality), window, cx);
        let c_labels: Vec<&str> = Container::ALL.iter().map(|c| c.label()).collect();
        let container_select = choice(&c_labels, index_of(&Container::ALL, &cfg.container), window, cx);
        let s_labels: Vec<&str> = SponsorMode::ALL.iter().map(|s| s.label()).collect();
        let sponsor_select = choice(&s_labels, index_of(&SponsorMode::ALL, &cfg.sponsor_mode), window, cx);
        let parallel_select = choice(&["1", "2", "3", "4", "6"], index_of(&[1, 2, 3, 4, 6], &cfg.max_parallel), window, cx);
        let b_labels: Vec<&str> = COOKIE_BROWSERS.iter().map(|b| if b.is_empty() { "Keine" } else { b }).collect();
        let cookies_select = choice(&b_labels, index_of(&COOKIE_BROWSERS, &cfg.cookies_browser.as_str()), window, cx);

        let mut subs = vec![
            cx.subscribe_in(&url_input, window, |this, _, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    this.add_from_input(window, cx);
                }
            }),
        ];
        // Texteingaben in den Einstellungen
        let text_fields: [(&Entity<InputState>, fn(&mut Config, String)); 4] = [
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
        let selects: [(&Choice, fn(&mut Config, usize)); 5] = [
            (&quality_select, |c, i| c.quality = Quality::ALL[i]),
            (&container_select, |c, i| c.container = Container::ALL[i]),
            (&sponsor_select, |c, i| c.sponsor_mode = SponsorMode::ALL[i]),
            (&parallel_select, |c, i| c.max_parallel = [1, 2, 3, 4, 6][i]),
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

        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                if this.update(cx, |app, cx| app.poll(cx)).is_err() {
                    break;
                }
            }
        });

        let mut app = Self {
            cfg,
            page: Page::Downloads,
            jobs: Vec::new(),
            next_id: 0,
            tx,
            rx,
            tools: None,
            updating: false,
            update_msg: None,
            url_input,
            quality_override,
            dir_input,
            template_input,
            subs_input,
            ytdlp_input,
            quality_select,
            container_select,
            sponsor_select,
            parallel_select,
            cookies_select,
            _subs: subs,
            _poll: poll,
        };
        app.refresh_tools(cx);
        app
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
        match self.quality_override.read(cx).selected_index(cx).map(|i| i.row) {
            Some(i) if i > 0 => Quality::ALL[i - 1],
            _ => self.cfg.quality,
        }
    }

    fn add_urls(&mut self, text: &str, cx: &mut Context<Self>) -> usize {
        let quality = self.selected_quality(cx);
        let mut n = 0;
        for url in text.split_whitespace().filter(|u| u.starts_with("http://") || u.starts_with("https://")) {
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
            });
            self.next_id += 1;
            n += 1;
        }
        self.start_queued();
        cx.notify();
        n
    }

    fn add_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.url_input.read(cx).value().to_string();
        if self.add_urls(&text, cx) > 0 {
            self.url_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    fn paste_and_add(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.add_urls(&text, cx);
        }
    }

    fn start_queued(&mut self) {
        let running = self.jobs.iter().filter(|j| j.state == JobState::Running).count();
        let free = self.cfg.max_parallel.max(1).saturating_sub(running);
        let ids: Vec<usize> = self.jobs.iter().filter(|j| j.state == JobState::Queued).take(free).map(|j| j.id).collect();
        for id in ids {
            self.start_job(id);
        }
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
                job.pid = Some(pid);
                job.state = JobState::Running;
                job.phase = "Starte…".into();
            }
            Err(e) => job.state = JobState::Failed(format!("Konnte yt-dlp nicht starten: {e}")),
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Ok((id, ev)) = self.rx.try_recv() {
            changed = true;
            let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) else { continue };
            match ev {
                Event::Title(t) => job.title = Some(t),
                Event::Progress { fraction, speed, eta } => {
                    job.fraction = fraction;
                    job.speed = speed;
                    job.eta = eta;
                    job.phase = "Lade herunter…".into();
                }
                Event::Phase(p) => {
                    job.phase = p;
                    job.speed = None;
                    job.eta = None;
                }
                Event::Finished(res) => {
                    job.pid = None;
                    if job.state != JobState::Cancelled {
                        match res {
                            Ok(files) => {
                                job.state = JobState::Done;
                                job.fraction = Some(1.0);
                                job.files = files;
                            }
                            Err(e) => job.state = JobState::Failed(e),
                        }
                    }
                }
            }
        }
        if changed {
            self.start_queued();
            cx.notify();
        }
    }

    fn cancel(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if let Some(pid) = job.pid {
                ytdlp::kill(pid);
            }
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
                    app.dir_input.update(cx, |s, cx| s.set_value(p.to_string_lossy().to_string(), window, cx));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // ---------------------------------------------------------------- UI ----

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.page;
        let tab = |id: &'static str, label: &'static str, icon: IconName, p: Page, cx: &mut Context<Self>| {
            let b = Button::new(id).label(label).icon(icon);
            let b = if page == p { b.primary() } else { b.ghost() };
            b.on_click(cx.listener(move |this, _, _, cx| {
                this.page = p;
                cx.notify();
            }))
        };
        let active = self.jobs.iter().filter(|j| j.state == JobState::Running).count();
        h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(Icon::new(IconName::CloudDownload).size_5().text_color(cx.theme().primary))
            .child(div().text_lg().font_weight(FontWeight::BOLD).child("Hyperbolic"))
            .when(active > 0, |this| {
                this.child(div().text_sm().text_color(cx.theme().muted_foreground).child(format!("· {active} aktiv")))
            })
            .child(div().flex_1())
            .child(tab("tab-dl", "Downloads", IconName::Download, Page::Downloads, cx))
            .child(tab("tab-set", "Einstellungen", IconName::Settings, Page::Settings, cx))
    }

    fn render_downloads(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let sb = match self.cfg.sponsor_mode {
            SponsorMode::Off => "aus".to_string(),
            m => m.label().to_string(),
        };
        let has_finished = self.jobs.iter().any(|j| !matches!(j.state, JobState::Running | JobState::Queued));

        let input_row = h_flex()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.url_input).cleanable(true)))
            .child(div().w(px(190.)).child(Select::new(&self.quality_override).title_prefix("Qualität: ")))
            .child(
                Button::new("paste")
                    .icon(IconName::ClipboardPaste)
                    .tooltip("Aus Zwischenablage einfügen & laden")
                    .on_click(cx.listener(|this, _, _, cx| this.paste_and_add(cx))),
            )
            .child(
                Button::new("go")
                    .primary()
                    .icon(IconName::Download)
                    .label("Herunterladen")
                    .on_click(cx.listener(|this, _, window, cx| this.add_from_input(window, cx))),
            );

        let info = h_flex()
            .gap_1()
            .text_xs()
            .text_color(muted)
            .child(div().min_w_0().truncate().child(format!(
                "Ziel: {}  ·  Standard: {}  ·  SponsorBlock: {}",
                self.cfg.output_dir.display(),
                self.cfg.quality.label(),
                sb
            )))
            .child(div().flex_1())
            .when(has_finished, |this| {
                this.child(
                    Button::new("clear")
                        .ghost()
                        .xsmall()
                        .icon(IconName::BrushCleaning)
                        .label("Abgeschlossene entfernen")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.jobs.retain(|j| matches!(j.state, JobState::Running | JobState::Queued));
                            cx.notify();
                        })),
                )
            });

        let warning = self.tools.as_ref().and_then(|t| {
            if t.ytdlp.is_none() {
                Some("yt-dlp wurde nicht gefunden. Installiere es mit „sudo pacman -S yt-dlp“ oder unter Einstellungen → yt-dlp herunterladen.")
            } else if t.ffmpeg.is_none() {
                Some("ffmpeg fehlt – ohne ffmpeg gibt es keine beste Qualität (Video+Audio zusammenführen) und kein SponsorBlock-Schneiden. „sudo pacman -S ffmpeg“")
            } else {
                None
            }
        });

        let list = if self.jobs.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(Icon::new(IconName::Film).size_8())
                .child("Noch keine Downloads")
                .child(div().text_xs().child("Link einfügen und Enter drücken"))
                .into_any_element()
        } else {
            div()
                .id("jobs")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(v_flex().gap_2().pr_2().children(self.jobs.iter().rev().map(|j| self.render_job(j, cx))))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .p_4()
            .gap_3()
            .child(input_row)
            .child(info)
            .when_some(warning, |this, w| {
                this.child(
                    h_flex()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().warning)
                        .text_sm()
                        .child(Icon::new(IconName::TriangleAlert).text_color(cx.theme().warning))
                        .child(w),
                )
            })
            .child(list)
    }

    fn render_job(&self, job: &Job, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let id = job.id;
        let title = job.title.clone().unwrap_or_else(|| job.url.clone());

        let (status, color) = match &job.state {
            JobState::Queued => ("Warteschlange".to_string(), muted),
            JobState::Running => {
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
                (parts.join("  ·  "), muted)
            }
            JobState::Done => {
                let name = job
                    .files
                    .first()
                    .and_then(|f| f.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Fertig".into());
                let more = if job.files.len() > 1 { format!(" (+{} weitere)", job.files.len() - 1) } else { String::new() };
                (format!("Fertig: {name}{more}"), theme.success)
            }
            JobState::Failed(e) => (format!("Fehler: {e}"), theme.danger),
            JobState::Cancelled => ("Abgebrochen".to_string(), muted),
        };

        let mut buttons = h_flex().gap_1();
        match job.state {
            JobState::Running | JobState::Queued => {
                buttons = buttons.child(
                    Button::new(("cancel", id))
                        .ghost()
                        .small()
                        .icon(IconName::X)
                        .tooltip("Abbrechen")
                        .on_click(cx.listener(move |this, _, _, cx| this.cancel(id, cx))),
                );
            }
            JobState::Done => {
                let file = job.files.first().cloned();
                let dir = self.cfg.output_dir.clone();
                if let Some(f) = file.clone() {
                    buttons = buttons.child(
                        Button::new(("play", id))
                            .ghost()
                            .small()
                            .icon(IconName::Play)
                            .tooltip("Öffnen")
                            .on_click(move |_, _, cx| cx.open_with_system(&f)),
                    );
                }
                buttons = buttons.child(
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
            JobState::Failed(_) | JobState::Cancelled => {
                buttons = buttons.child(
                    Button::new(("retry", id))
                        .ghost()
                        .small()
                        .icon(IconName::RotateCw)
                        .tooltip("Erneut versuchen")
                        .on_click(cx.listener(move |this, _, _, cx| this.retry(id, cx))),
                );
            }
        }
        if !matches!(job.state, JobState::Running) {
            buttons = buttons.child(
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
        }

        let icon = if job.quality.is_audio() { IconName::Music } else { IconName::Film };
        let progress = match job.state {
            JobState::Running => Some(Progress::new(("p", id)).value(job.fraction.unwrap_or(0.0) * 100.0).loading(job.fraction.is_none())),
            _ => None,
        };

        v_flex()
            .p_3()
            .gap_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(
                h_flex()
                    .gap_3()
                    .child(Icon::new(icon).text_color(muted))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(title))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .truncate()
                                    .child(format!("{}  ·  {}", job.quality.label(), status)),
                            ),
                    )
                    .child(buttons),
            )
            .children(progress)
            .into_any_element()
    }

    fn section(title: &str) -> Div {
        v_flex().gap_3().child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title.to_string()))
    }

    fn row(label: &str, hint: Option<&str>, control: impl IntoElement, muted: Hsla) -> Div {
        h_flex()
            .gap_4()
            .child(
                v_flex()
                    .w(px(260.))
                    .flex_none()
                    .child(div().text_sm().child(label.to_string()))
                    .when_some(hint, |this, h| this.child(div().text_xs().text_color(muted).child(h.to_string()))),
            )
            .child(div().flex_1().child(control))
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
        let border = cx.theme().border;
        let sep = || div().h(px(1.)).bg(border);

        // ---- Allgemein ----
        let general = Self::section("Allgemein")
            .child(Self::row(
                "Zielordner",
                Some("Alle Downloads landen hier"),
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.dir_input)))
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
                Input::new(&self.template_input),
                muted,
            ))
            .child(Self::row("Parallele Downloads", None, div().w(px(120.)).child(Select::new(&self.parallel_select)), muted))
            .child(Self::row(
                "Playlists",
                None,
                self.cfg_check("pl", "Bei Playlist-Links alle Videos laden", |c| c.download_playlists, |c, v| c.download_playlists = v, cx),
                muted,
            ))
            .child(Self::row(
                "Dunkles Design",
                None,
                Checkbox::new("dark").label("Aktiv").checked(self.cfg.dark_mode).on_click(cx.listener(|this, v: &bool, window, cx| {
                    this.cfg.dark_mode = *v;
                    this.cfg.save();
                    Theme::change(if *v { ThemeMode::Dark } else { ThemeMode::Light }, Some(window), cx);
                    cx.notify();
                })),
                muted,
            ));

        // ---- Qualität ----
        let quality = Self::section("Qualität & Format")
            .child(Self::row(
                "Standardqualität",
                Some("Gilt für jeden Download, außer du wählst oben etwas anderes"),
                div().w(px(240.)).child(Select::new(&self.quality_select)),
                muted,
            ))
            .child(Self::row(
                "Container",
                Some("Wird nur umgepackt, nie neu kodiert"),
                div().w(px(240.)).child(Select::new(&self.container_select)),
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
                            .child(div().w(px(140.)).child(Input::new(&self.subs_input).small())),
                    ),
                muted,
            ));

        // ---- SponsorBlock ----
        let mut cats = v_flex().gap_2();
        for (i, (key, label)) in SB_CATEGORIES.iter().enumerate() {
            let key = key.to_string();
            let checked = self.cfg.sponsor_categories.contains(&key);
            cats = cats.child(Checkbox::new(("sb", i)).label(*label).checked(checked).on_click(cx.listener(
                move |this, v: &bool, _, cx| {
                    this.cfg.sponsor_categories.retain(|c| c != &key);
                    if *v {
                        this.cfg.sponsor_categories.push(key.clone());
                    }
                    this.cfg.save();
                    cx.notify();
                },
            )));
        }
        let sponsor = Self::section("SponsorBlock")
            .child(Self::row(
                "Modus",
                Some("Markieren: Segmente werden Kapitel, nichts geht verloren. Herausschneiden: ffmpeg schneidet per Stream-Copy (schnell, kein Neu-Rendern)."),
                div().w(px(240.)).child(Select::new(&self.sponsor_select)),
                muted,
            ))
            .child(Self::row("Kategorien", None, cats, muted))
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
                }),
        };
        let ytdlp = Self::section("yt-dlp & Werkzeuge")
            .child(tools)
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
            )
            .child(Self::row(
                "Cookies aus Browser",
                Some("Für altersbeschränkte oder Mitglieder-Videos"),
                div().w(px(240.)).child(Select::new(&self.cookies_select)),
                muted,
            ))
            .child(Self::row(
                "Eigener yt-dlp-Pfad",
                Some("Leer: verwaltete Kopie > System > AppImage"),
                Input::new(&self.ytdlp_input),
                muted,
            ));

        div().id("settings").size_full().overflow_y_scrollbar().child(
            v_flex()
                .p_6()
                .gap_6()
                .max_w(px(860.))
                .child(general)
                .child(sep())
                .child(quality)
                .child(sep())
                .child(sponsor)
                .child(sep())
                .child(ytdlp)
                .child(div().text_xs().text_color(muted).child(format!("Einstellungen: {}", Config::path().display()))),
        )
    }
}

impl Render for HyperApp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.page {
            Page::Downloads => self.render_downloads(cx).into_any_element(),
            Page::Settings => self.render_settings(cx).into_any_element(),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn main() {
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let dark = Config::load().dark_mode;
        Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);

        let bounds = Bounds::centered(None, size(px(960.), px(720.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("Hyperbolic".into()), ..Default::default() }),
            app_id: Some("io.github.hyperbolic".into()),
            window_min_size: Some(size(px(640.), px(480.))),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| HyperApp::new(window, cx))).expect("Fenster konnte nicht geöffnet werden");
        cx.activate(true);
    });
}
