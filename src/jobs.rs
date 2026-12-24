//! Aufträge: hinzufügen, starten, abbrechen, Platz prüfen, und die Seite „Downloads“.

use super::*;

impl HyperApp {
    pub(crate) fn selected_quality(&self, cx: &App) -> Quality {
        match self.ui.quality_override.read(cx).selected_index(cx).map(|i| i.row) {
            Some(i) if i > 0 => Quality::ALL[i - 1],
            _ => self.cfg.quality,
        }
    }

    pub(crate) fn add_urls(&mut self, text: &str, quality: Quality, cx: &mut Context<Self>) -> usize {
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

    pub(crate) fn add_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ui.url_input.read(cx).value().to_string();
        let added = self.add_urls(&text, self.selected_quality(cx), cx);
        // Auch leeren, wenn der Link schon in der Liste war (Hinweis wird oben angezeigt)
        if added > 0 || self.notice.is_some() {
            self.ui.url_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    pub(crate) fn paste_and_add(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            self.add_urls(&text, self.selected_quality(cx), cx);
        }
    }

    pub(crate) fn start_queued(&mut self) {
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
    pub(crate) fn check_space(&mut self, cx: &mut Context<Self>) {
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

    pub(crate) fn unpause(&mut self, id: usize, cx: &mut Context<Self>) {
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

    pub(crate) fn start_job(&mut self, id: usize) {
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

    pub(crate) fn save_queue(&mut self) {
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

    /// Laufende + wartende Downloads
    pub(crate) fn active_count(&self) -> usize {
        self.jobs.iter().filter(|j| matches!(j.state, JobState::Running | JobState::Queued)).count()
    }

    pub(crate) fn cancel(&mut self, id: usize, cx: &mut Context<Self>) {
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

    pub(crate) fn retry(&mut self, id: usize, cx: &mut Context<Self>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.state = JobState::Queued;
            job.fraction = None;
            job.phase = "Wartet…".into();
        }
        self.start_queued();
        cx.notify();
    }

    /// Vorschaubild für einen Download (YouTube) im Hintergrund holen
    pub(crate) fn fetch_job_thumb(&mut self, url: &str, cx: &mut Context<Self>) {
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
    pub(crate) fn job_thumb(&self, url: &str) -> Option<PathBuf> {
        self.subs
            .items
            .iter()
            .find(|i| subs::video_key(&i.url) == subs::video_key(url))
            .map(subs::thumb_path)
            .filter(|p| p.exists())
            .or_else(|| subs::thumb_for_url(url).map(|(p, _)| p).filter(|p| p.exists()))
    }

    pub(crate) fn render_downloads(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(crate) fn job_badges(&self, job: &Job, cx: &App) -> Div {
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
    pub(crate) fn space_buttons(&self, id: usize, cx: &mut Context<Self>) -> Vec<Button> {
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

    pub(crate) fn render_active(&self, job: &Job, cx: &mut Context<Self>) -> AnyElement {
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

    pub(crate) fn render_done(&self, job: &Job, cx: &mut Context<Self>) -> AnyElement {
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
}
