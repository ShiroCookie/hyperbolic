//! Startseite ("Weiterschauen"), große Videokacheln und die mpv-Leiste unten.

use super::*;

/// Mindestbreite einer Kachel; daraus ergibt sich die Spaltenzahl
const TILE_MIN: f32 = 270.;
pub(crate) const TILE_GAP: f32 = 20.;

type Action = Rc<dyn Fn(&mut Window, &mut App)>;

/// Knopf eines Videos – auf der Kachel oder in einer Zeile
pub(crate) struct Act {
    icon: IconName,
    tip: String,
    primary: bool,
    run: Action,
}

/// Ein Video als große Kachel
#[derive(Default)]
pub(crate) struct Tile {
    pub title: String,
    pub meta: String,
    pub thumb: Option<PathBuf>,
    pub duration: Option<f64>,
    pub progress: Option<f32>,
    pub is_new: bool,
    pub watched: bool,
    /// Kurzer Status vor der Meta-Zeile, z. B. "Geladen"
    pub status: Option<String>,
    pub acts: Vec<Act>,
}

/// Spalten für die verfügbare Breite (mindestens 2)
pub(crate) fn columns(width: f32) -> u16 {
    (((width + TILE_GAP) / (TILE_MIN + TILE_GAP)) as u16).max(2)
}

/// Restzeit für "Weiterschauen"
fn remaining(p: subs::Progress) -> String {
    let left = (p.dur - p.pos).max(0.0);
    if left < 60.0 { "noch unter 1 Min.".into() } else { format!("noch {:.0} Min.", left / 60.0) }
}

/// mpv kennt anfangs oft nur den Link-Rest ("watch?v=…") – das ist kein Titel
fn real_title(title: &str, file: &Path) -> bool {
    !title.is_empty() && !(player::is_link(file) && file.to_string_lossy().ends_with(title))
}

impl HyperApp {
    /// Spaltenzahl für Kacheln im Inhaltsbereich
    pub(crate) fn tile_columns(&self, window: &Window) -> u16 {
        // Seitenleiste, Ränder links/rechts und Platz für die Bildlaufleiste
        columns(f32::from(window.viewport_size().width) - self.sidebar_width() - 64. - 8.)
    }

    pub(crate) fn render_tile(&self, id: (&'static str, usize), tile: Tile, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let (accent, on_accent, muted, success) = (theme.primary, theme.primary_foreground, theme.muted_foreground, theme.success);
        let (dark, light) = (gpui_kit::black(), gpui_kit::white());
        let group = SharedString::from(format!("{}-{}", id.0, id.1));
        let label = |text: String, bg: Hsla, fg: Hsla| {
            div().absolute().px_1p5().py_0p5().rounded_md().text_xs().font_weight(FontWeight::SEMIBOLD).bg(bg).text_color(fg).child(text)
        };
        let buttons = tile.acts.into_iter().enumerate().map(|(i, a)| {
            let (bg, fg) = if a.primary { (accent, on_accent) } else { (gpui_kit::rgb(0x3c3e46).into(), light) };
            let (run, tip) = (a.run, a.tip);
            div()
                .id((SharedString::from(format!("{}-act-{i}", id.0)), id.1))
                .size(px(44.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_lg()
                .bg(bg)
                .hover(|s| s.opacity(0.85))
                .cursor_pointer()
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .on_click(move |_, window, cx| run(window, cx))
                .child(Icon::new(a.icon).size_5().text_color(fg))
        });
        let picture = div()
            .relative()
            .w_full()
            .aspect_ratio(16. / 9.)
            .rounded_xl()
            .overflow_hidden()
            .bg(theme.border)
            .map(|d| match tile.thumb {
                Some(p) => d.child(img(p).size_full().rounded_xl().object_fit(ObjectFit::Cover).when(tile.watched, |i| i.opacity(0.45))),
                None => d.flex().items_center().justify_center().child(Icon::new(IconName::Film).size_6().text_color(muted)),
            })
            .when(tile.is_new, |d| d.child(label("Neu".into(), accent, on_accent).left(px(10.)).top(px(10.))))
            .when_some(tile.duration, |d, dur| d.child(label(fmt_eta(dur as u64), dark.opacity(0.8), light).right(px(10.)).bottom(px(12.))))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_xl()
                    .bg(dark.opacity(0.6))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .invisible()
                    .group_hover(group.clone(), |s| s.visible())
                    .children(buttons),
            )
            .when_some(tile.progress, |d, f| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(5.))
                        .bg(dark.opacity(0.55))
                        .child(div().h_full().bg(accent).w(relative(f))),
                )
            });
        v_flex()
            .id(id)
            .group(group)
            .min_w_0()
            .gap_2()
            .child(picture)
            .child(
                v_flex()
                    .gap_0p5()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).line_clamp(2).child(tile.title))
                    .child(
                        h_flex()
                            .gap_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .when_some(tile.status, |d, s| d.child(div().flex_none().text_color(success).child(s)).child("·"))
                            .child(div().min_w_0().truncate().child(tile.meta)),
                    ),
            )
            .into_any_element()
    }

    /// Läuft oder wartet das Video gerade als Download? Dann der Fortschritt als Text.
    fn loading_text(&self, url: &str) -> Option<String> {
        let job = self.jobs.iter().rev().find(|j| j.url == url)?;
        match job.state {
            JobState::Queued => Some("Wartet".into()),
            JobState::Running => Some(job.fraction.map_or("Lädt".into(), |f| format!("Lädt {:.0} %", f * 100.0))),
            _ => None,
        }
    }

    /// Abspielen: vorhandene Datei, sonst Stream über mpv
    fn play_act(&self, url: &str, cx: &mut Context<Self>) -> Option<Act> {
        let file = match url.strip_prefix("file://") {
            Some(p) => Some(PathBuf::from(p)),
            None => self.local_file(url),
        };
        let at = self.subs.progress(url).map(|p| fmt_eta(p.pos as u64));
        if let Some(f) = file {
            let play = self.play_request(url, &f);
            let tip = at.map_or("Abspielen".into(), |t| format!("Fortsetzen bei {t}"));
            return Some(Act { icon: IconName::Play, tip, primary: true, run: Rc::new(move |_, _| play.play_in_background()) });
        }
        if !player::mpv_available() {
            return None;
        }
        let tip = at.map_or("Streamen (ohne Download)".into(), |t| format!("Streamen ab {t} (ohne Download)"));
        let (this, url) = (cx.entity().downgrade(), url.to_string());
        let run = Rc::new(move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |app, cx| app.stream(&url, app.cfg.quality, cx));
        });
        Some(Act { icon: IconName::Play, tip, primary: true, run })
    }

    /// Laden – nicht, wenn es schon lädt oder die Datei noch da ist
    fn load_act(&self, url: &str, cx: &mut Context<Self>) -> Option<Act> {
        let has_file = self.jobs.iter().any(|j| subs::video_key(&j.url) == subs::video_key(url) && j.files.iter().any(|f| f.exists()));
        if url.starts_with("file://") || has_file || self.loading_text(url).is_some() {
            return None;
        }
        let (this, url) = (cx.entity().downgrade(), url.to_string());
        let run = Rc::new(move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |app, cx| {
                app.add_urls(&url, app.cfg.quality, cx);
                cx.notify();
            });
        });
        Some(Act { icon: IconName::Download, tip: "Laden".into(), primary: false, run })
    }

    /// Merkliste "Später ansehen"
    pub(crate) fn later_act(&self, url: &str, cx: &mut Context<Self>) -> Act {
        let (this, link, on) = (cx.entity().downgrade(), url.to_string(), self.subs.is_later(url));
        Act {
            icon: if on { IconName::BookmarkCheck } else { IconName::Bookmark },
            tip: if on { "Von der Merkliste nehmen" } else { "Später ansehen" }.into(),
            primary: false,
            run: Rc::new(move |_, cx| {
                let _ = this.update(cx, |app, cx| app.toggle_later(&link, cx));
            }),
        }
    }

    fn eye_act(&self, url: &str, watched: bool, cx: &mut Context<Self>) -> Act {
        let (this, url) = (cx.entity().downgrade(), url.to_string());
        Act {
            icon: if watched { IconName::EyeOff } else { IconName::Eye },
            tip: if watched { "Als ungesehen markieren" } else { "Als gesehen markieren" }.into(),
            primary: false,
            run: Rc::new(move |_, cx| {
                let _ = this.update(cx, |app, cx| {
                    if app.subs.set_watched(&url, !watched) {
                        app.subs.save();
                    }
                    cx.notify();
                });
            }),
        }
    }

    /// Abo-Video als Kachel
    pub(crate) fn sub_tile(&self, item: &subs::FeedItem, show_channel: bool, cx: &mut Context<Self>) -> Tile {
        let progress = self.subs.progress(&item.url);
        let mut meta = vec![];
        if show_channel {
            meta.push(item.channel.clone());
        }
        meta.push(subs::fmt_relative(item.time()));
        if item.members_only {
            meta.push("nur für Mitglieder".into());
        }
        if let Some(p) = progress {
            meta.push(remaining(p));
        } else if item.watched {
            meta.push("gesehen".into());
        }
        let mut acts: Vec<Act> = self.play_act(&item.url, cx).into_iter().collect();
        acts.extend(self.load_act(&item.url, cx));
        acts.push(self.later_act(&item.url, cx));
        acts.push(self.eye_act(&item.url, item.watched, cx));
        Tile {
            title: item.title.clone(),
            meta: meta.join(" · "),
            thumb: Some(subs::thumb_path(item)).filter(|p| p.exists()),
            duration: item.duration,
            progress: progress.map(|p| p.fraction()),
            is_new: item.is_new,
            watched: item.watched,
            status: self.loading_text(&item.url).or_else(|| item.downloaded.then(|| "Geladen".into())),
            acts,
        }
    }

    /// Titel zu einer Datei oder einem Link, soweit bekannt
    pub(crate) fn known_title(&self, key: &str) -> Option<String> {
        self.subs.item(key).map(|i| i.title.clone()).or_else(|| {
            let k = subs::video_key(key);
            self.jobs
                .iter()
                .find(|j| subs::video_key(&j.url) == k || (j.files.len() == 1 && j.files[0] == Path::new(key)))
                .filter(|j| j.files.len() <= 1)
                .and_then(|j| j.title.clone())
                .or_else(|| self.subs.titles.get(&k).cloned())
                .or_else(|| self.subs.later.iter().find(|l| subs::video_key(&l.url) == k).and_then(|l| l.title.clone()))
        })
    }

    fn started_tiles(&self, max: usize, cx: &mut Context<Self>) -> Vec<Tile> {
        let mut out = vec![];
        for (key, p) in self.subs.started() {
            if out.len() == max {
                break;
            }
            let path = key.strip_prefix("file://").map(PathBuf::from);
            // Datei weg (z. B. RAM-Disk nach Neustart) und kein Link zum Streamen
            if path.as_ref().is_some_and(|f| !f.exists()) {
                continue;
            }
            let title = self
                .known_title(&key)
                .or_else(|| path.as_ref().and_then(|f| f.file_stem()).map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| key.clone());
            let mut meta: Vec<String> = self.subs.item(&key).map(|i| i.channel.clone()).into_iter().collect();
            meta.push(remaining(p));
            let mut acts: Vec<Act> = self.play_act(&key, cx).into_iter().collect();
            acts.extend(self.load_act(&key, cx));
            acts.push(self.eye_act(&key, false, cx));
            out.push(Tile {
                title,
                meta: meta.join(" · "),
                thumb: self.job_thumb(&key),
                duration: Some(p.dur),
                progress: Some(p.fraction()),
                status: self.loading_text(&key),
                acts,
                ..Default::default()
            });
        }
        out
    }

    /// Merkliste ohne Angefangenes, das steht schon unter "Weiterschauen"
    fn later_open(&self) -> impl Iterator<Item = &subs::Later> {
        self.subs.later().filter(|l| self.subs.progress(&l.url).is_none())
    }

    fn later_tiles(&self, cx: &mut Context<Self>) -> Vec<Tile> {
        let entries: Vec<subs::Later> = self.later_open().cloned().collect();
        entries
            .into_iter()
            .map(|l| {
                let mut acts: Vec<Act> = self.play_act(&l.url, cx).into_iter().collect();
                acts.extend(self.load_act(&l.url, cx));
                acts.push(self.later_act(&l.url, cx));
                Tile {
                    title: l.title.unwrap_or_else(|| l.url.clone()),
                    meta: l.channel,
                    thumb: self.job_thumb(&l.url),
                    duration: l.duration.filter(|d| *d > 0.0), // 0 = andere App kennt die Länge nicht
                    status: self.loading_text(&l.url).or_else(|| self.local_file(&l.url).map(|_| "Geladen".into())),
                    acts,
                    ..Default::default()
                }
            })
            .collect()
    }

    pub(crate) fn act_button(id: (&'static str, usize), a: Act) -> Button {
        let run = a.run;
        Button::new(id).ghost().icon(a.icon).tooltip(a.tip).on_click(move |_, window, cx| run(window, cx))
    }

    pub(crate) fn render_home(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, card, success) = (theme.muted_foreground, theme.secondary, theme.success);
        let cols = self.tile_columns(window);
        let heading = |title: &'static str, right: String| {
            h_flex()
                .justify_between()
                .gap_3()
                .child(div().text_lg().font_weight(FontWeight::BOLD).child(title))
                .child(div().text_sm().text_color(muted).child(right))
        };

        let started = self.started_tiles(cols as usize, cx);
        let watching = (!started.is_empty()).then(|| {
            v_flex().gap_4().child(heading("Weiterschauen", String::new())).child(
                div()
                    .grid()
                    .grid_cols(cols)
                    .gap(px(TILE_GAP))
                    .children(started.into_iter().enumerate().map(|(i, t)| self.render_tile(("home", i), t, cx))),
            )
        });

        let later = self.later_tiles(cx);
        let later = (!later.is_empty()).then(|| {
            let n = later.len();
            v_flex()
                .gap_4()
                .child(
                    h_flex()
                        .justify_between()
                        .child(div().text_lg().font_weight(FontWeight::BOLD).child("Später ansehen"))
                        .when(n > 1 && player::mpv_available(), |d| {
                            d.child(
                                Button::new("later-all")
                                    .small()
                                    .icon(IconName::Play)
                                    .label(format!("Alle {n} abspielen"))
                                    .tooltip("Nacheinander in mpv; schon Geladenes von der Platte, der Rest als Stream")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let urls: Vec<String> = this.later_open().map(|l| l.url.clone()).collect();
                                        this.stream(&urls.join(" "), this.cfg.quality, cx);
                                    })),
                            )
                        }),
                )
                .child(
                    div()
                        .grid()
                        .grid_cols(cols)
                        .gap(px(TILE_GAP))
                        .children(later.into_iter().enumerate().map(|(i, t)| self.render_tile(("later", i), t, cx))),
                )
        });

        // Neue zuerst, dann ungesehene; Angefangenes steht schon oben
        let hide = self.hide();
        let mut fresh: Vec<&subs::FeedItem> = self.subs.shown(&hide).filter(|i| !i.watched && self.subs.progress(&i.url).is_none()).collect();
        fresh.sort_by_key(|i| !i.is_new);
        let new = self.subs.new_count(&hide);
        let rows: Vec<AnyElement> = fresh
            .into_iter()
            .take(5)
            .enumerate()
            .map(|(i, item)| {
                let mut meta = vec![item.channel.clone()];
                meta.extend(item.duration.map(|d| fmt_eta(d as u64)));
                meta.push(subs::fmt_relative(item.time()));
                meta.extend(self.loading_text(&item.url).or_else(|| item.downloaded.then(|| "Geladen".into())));
                h_flex()
                    .gap_3()
                    .child(self.thumb(Some(subs::thumb_path(item)).filter(|p| p.exists()), 112., 63., false, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).line_clamp(2).child(item.title.clone()))
                            .child(div().text_xs().text_color(muted).truncate().child(meta.join(" · "))),
                    )
                    .children(self.play_act(&item.url, cx).map(|a| Self::act_button(("home-play", i), a)))
                    .children(self.load_act(&item.url, cx).map(|a| Self::act_button(("home-load", i), a)))
                    .child(Self::act_button(("home-later", i), self.later_act(&item.url, cx)))
                    .into_any_element()
            })
            .collect();
        let feed = (!rows.is_empty()).then(|| {
            let right = match new {
                0 => String::new(),
                n => format!("{n} neu"),
            };
            v_flex().when(cols > 2, |d| d.flex_1()).min_w_0().gap_4().child(heading("Neu aus deinen Abos", right)).children(rows)
        });

        // Laufende Downloads und was gerade fertig wurde, aber noch nicht gesehen ist
        let active: Vec<&Job> = self.jobs.iter().filter(|j| matches!(j.state, JobState::Running | JobState::Queued)).collect();
        let speed: f64 = active.iter().filter_map(|j| j.speed).sum();
        let mut lines: Vec<AnyElement> = active
            .iter()
            .take(4)
            .map(|job| {
                let id = job.id;
                let mut left: Vec<String> = job.fraction.map(|f| format!("{:.0} %", f * 100.0)).into_iter().collect();
                left.extend(job.speed.map(fmt_speed));
                if job.paused.is_some() {
                    left = vec!["Wartet auf freien Platz".into()];
                } else if job.state == JobState::Queued {
                    left = vec!["Wartet…".into()];
                } else if left.is_empty() || job.phase != "Lade herunter…" {
                    left.insert(0, job.phase.clone());
                }
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).child(job.title.clone().unwrap_or_else(|| job.url.clone())))
                            .child(Button::new(("home-cancel", id)).ghost().xsmall().icon(IconName::X).tooltip("Abbrechen").on_click(cx.listener(move |this, _, _, cx| this.cancel(id, cx)))),
                    )
                    .child(Progress::new(("home-p", id)).value(job.fraction.unwrap_or(0.0) * 100.0).loading(job.fraction.is_none() && job.state == JobState::Running && job.paused.is_none()))
                    .child(
                        h_flex()
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .text_color(muted)
                            .child(div().min_w_0().truncate().child(left.join(" · ")))
                            .children(job.eta.map(|e| div().flex_none().child(format!("noch {}", fmt_eta(e))))),
                    )
                    .when(job.paused.is_some(), |d| d.child(h_flex().flex_wrap().gap_1().children(self.space_buttons(id, cx))))
                    .into_any_element()
            })
            .collect();
        if active.len() > 4 {
            lines.push(div().text_xs().text_color(muted).child(format!("und {} weitere", active.len() - 4)).into_any_element());
        }
        let ready: Vec<(usize, String, player::Request)> = self
            .jobs
            .iter()
            .rev()
            .filter(|j| j.state == JobState::Done)
            .filter_map(|j| {
                let play = self.play_request(&j.url, j.files.iter().find(|f| f.exists())?);
                (play.start.is_none() && !self.subs.is_watched(&play.key)).then(|| (j.id, j.title.clone().unwrap_or_else(|| j.url.clone()), play))
            })
            .take(5)
            .collect();
        for (id, title, play) in ready {
            lines.push(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_xs().text_color(success).child("Fertig")),
                    )
                    .child(Button::new(("home-ready", id)).primary().small().icon(IconName::Play).tooltip("Abspielen").on_click(move |_, _, _| play.play_in_background()))
                    .into_any_element(),
            );
        }
        // Im schmalen Fenster untereinander, Downloads zuerst
        let stacked = cols < 3;
        let alone = feed.is_none() || stacked;
        let downloads = (!lines.is_empty()).then(|| {
            v_flex()
                .map(|d| if alone { d.w_full() } else { d.w(px(300.)).flex_none() })
                .min_w_0()
                .gap_4()
                .child(if active.is_empty() {
                    heading("Bereit zum Ansehen", String::new())
                } else {
                    heading("Lädt gerade", if speed > 0.0 { fmt_speed(speed) } else { String::new() })
                })
                .child(v_flex().gap_4().p_4().rounded_xl().bg(card).children(lines))
        });

        let empty = watching.is_none() && later.is_none() && feed.is_none() && downloads.is_none();
        let content = if empty {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child(Icon::new(IconName::House).size_8())
                .child("Hier erscheinen angefangene Videos, neue Abo-Videos und Downloads")
                .child(div().text_xs().child("Link einfügen und Enter drücken – oder einfach Strg+V"))
                .into_any_element()
        } else {
            div()
                .id(("home-scroll", self.thumbs_epoch as usize))
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(
                    v_flex()
                        .gap_8()
                        .pr_2()
                        .pb_6()
                        .children(watching)
                        .children(later)
                        .map(|d| {
                            if stacked {
                                d.children(downloads).children(feed)
                            } else {
                                d.child(h_flex().items_start().gap_8().children(feed).children(downloads))
                            }
                        }),
                )
                .into_any_element()
        };
        self.with_top_bar(false, content, cx).into_any_element()
    }

    // --------------------------------------------------------- mpv-Leiste ----

    /// SponsorBlock für diesen Stream aktiv?
    pub(crate) fn stream_sponsorblock(&self, url: &str) -> bool {
        ytdlp::is_youtube(url) && [SbAction::Mark, SbAction::Remove].iter().any(|a| !self.cfg.sb_categories(*a).is_empty())
    }

    /// Gestreamtes in die Statistik: geschaute Zeit und Datenmenge seit der letzten Meldung
    fn count_stream(&mut self, now: &player::Now) {
        if !player::is_link(&now.file) {
            return;
        }
        let url = self.playing_key(&now.file).unwrap_or_else(|| now.file.to_string_lossy().into_owned());
        let sb = self.stream_sponsorblock(&url);
        // Sprünge (Spulen, übersprungene Werbung) sind keine geschaute Zeit
        let step = self.now.as_ref().filter(|o| o.file == now.file).map_or(0.0, |o| now.pos - o.pos);
        let secs = self.now_at.replace(Instant::now()).map_or(0.0, |t| t.elapsed().as_secs_f64().min(2.0));
        let title = real_title(&now.title, &now.file).then(|| now.title.clone()).or_else(|| self.known_title(&url));
        let s = self.stats.stream(&url, sb);
        if (0.0..3.0).contains(&step) {
            s.watched += step;
        }
        s.bytes += now.speed * secs;
        s.entry.duration = now.dur;
        s.entry.title = title.unwrap_or_else(|| std::mem::take(&mut s.entry.title));
        self.progress_dirty = true;
    }

    pub(crate) fn on_now(&mut self, now: player::Now, cx: &mut Context<Self>) {
        if real_title(&now.title, &now.file)
            && let Some(key) = self.playing_key(&now.file)
            && player::is_link(&now.file)
        {
            self.subs.set_title(&key, &now.title);
        }
        self.count_stream(&now);
        // Pause: Vielleicht geht es gleich an einem anderen Gerät weiter
        self.save_soon |= now.paused && self.now.as_ref().is_some_and(|o| !o.paused && o.file == now.file);
        // Nur neu zeichnen, wenn sich die Anzeige ändert (ganze Sekunde)
        let link = player::is_link(&now.file);
        let same = self.now.as_ref().is_some_and(|o| {
            (!link || (o.speed, o.buffered as u64) == (now.speed, now.buffered as u64)) &&
            (o.pos as u64, o.dur as u64, o.paused) == (now.pos as u64, now.dur as u64, now.paused) && o.file == now.file && o.title == now.title && o.next == now.next
        });
        self.now = Some(now);
        if !same {
            cx.notify();
        }
    }

    pub(crate) fn render_now(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let now = self.now.as_ref()?;
        let theme = cx.theme();
        let (muted, accent) = (theme.muted_foreground, theme.primary);
        let name = |file: &Path, mpv: Option<&str>| {
            let key = self.playing.get(file).cloned().unwrap_or_else(|| file.to_string_lossy().into_owned());
            self.known_title(&key)
                .or_else(|| mpv.filter(|t| real_title(t, file)).map(str::to_string))
                .or_else(|| file.file_stem().filter(|_| !player::is_link(file)).map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| file.to_string_lossy().into_owned())
        };
        let key = self.playing.get(&now.file).cloned().unwrap_or_else(|| now.file.to_string_lossy().into_owned());
        let mut info = format!("{} von {}", fmt_eta(now.pos as u64), fmt_eta(now.dur as u64));
        if player::is_link(&now.file) {
            // Ist der Puffer voll, lädt mpv nur noch nach – dann zählt der Vorrat
            if now.speed >= 1000.0 {
                info += &format!(" · {}", fmt_speed(now.speed));
            }
            if now.buffered >= 1.0 {
                info += &format!(" · {} gepuffert", fmt_eta(now.buffered as u64));
            }
        }
        if let Some((file, title)) = &now.next {
            info += &format!(" · danach: {}", name(file, title.as_deref()));
        }
        let fraction = if now.dur > 0.0 { (now.pos / now.dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let (paused, has_next) = (now.paused, now.next.is_some());
        Some(
            h_flex()
                .flex_none()
                .gap_4()
                .px_8()
                .py_3()
                .bg(theme.sidebar)
                .border_t_1()
                .border_color(theme.border)
                .child(self.thumb(self.job_thumb(&key), 80., 45., false, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).truncate().child(name(&now.file, Some(&now.title))))
                        .child(div().text_xs().text_color(muted).truncate().child(info)),
                )
                .child(div().w(px(180.)).flex_none().h(px(4.)).rounded_full().bg(theme.border).child(div().h_full().rounded_full().bg(accent).w(relative(fraction))))
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .child(Button::new("now-back").ghost().icon(IconName::RotateCcw).tooltip("10 Sekunden zurück").on_click(|_, _, _| player::control(player::Control::Back10)))
                        .child(
                            Button::new("now-pause")
                                .ghost()
                                .icon(if paused { IconName::Play } else { IconName::Pause })
                                .tooltip(if paused { "Weiter" } else { "Pause" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    player::control(player::Control::TogglePause);
                                    if let Some(n) = &mut this.now {
                                        n.paused = !n.paused;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("now-next")
                                .ghost()
                                .icon(IconName::SkipForward)
                                .tooltip("Nächstes Video")
                                .disabled(!has_next)
                                .on_click(|_, _, _| player::control(player::Control::Next)),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{columns, real_title, remaining};
    use crate::subs::Progress;
    use std::path::Path;

    #[test]
    fn column_count_follows_width() {
        assert_eq!(columns(300.), 2);
        assert_eq!(columns(908.), 3);
        assert_eq!(columns(1600.), 5);
    }

    #[test]
    fn titles_and_remaining_time() {
        let link = Path::new("https://www.youtube.com/watch?v=abc");
        assert!(!real_title("watch?v=abc", link));
        assert!(real_title("Ein Video", link));
        assert_eq!(remaining(Progress { pos: 100.0, dur: 700.0, at: 0 }), "noch 10 Min.");
        assert_eq!(remaining(Progress { pos: 690.0, dur: 700.0, at: 0 }), "noch unter 1 Min.");
    }
}
