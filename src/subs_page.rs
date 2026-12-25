//! Seite „Abos“: aktualisieren, abonnieren, anzeigen.

use super::*;

impl HyperApp {
    /// Was in den Abos ausgeblendet wird
    pub(crate) fn hide(&self) -> subs::Hide {
        subs::Hide::new(self.cfg.subs_hide_members, &self.cfg.subs_hide_words, &self.subs.subs)
    }

    /// Eingabefeld mit den Stichwörtern des gewählten Kanals füllen
    pub(crate) fn sync_sub_words(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.subs.subs.iter().find(|s| Some(&s.url) == self.sub_filter.as_ref()).map(|s| s.hide_words.clone()).unwrap_or_default();
        self.ui.sub_words.update(cx, |s, cx| s.set_value(words, window, cx));
    }

    /// Auf die Merkliste "Später ansehen" setzen bzw. wieder herunternehmen
    pub(crate) fn toggle_later(&mut self, url: &str, cx: &mut Context<Self>) {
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

    pub(crate) fn later_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn import_subs(&mut self, text: String, _: &mut Window, cx: &mut Context<Self>) {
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

    /// Alle Abos im Hintergrund abfragen und neue Videos einarbeiten.
    pub(crate) fn refresh_subs(&mut self, cx: &mut Context<Self>) {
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

    pub(crate) fn load_thumbs(&mut self, cx: &mut Context<Self>) {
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

    pub(crate) fn add_sub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.ui.sub_input.read(cx).value().trim().to_string();
        let Some(link) = subs::channel_link(&raw) else {
            self.search_channels(raw, cx);
            return;
        };
        if self.subscribe(&link, cx) {
            self.channels.clear();
            self.ui.sub_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    /// Kanäle nach Namen suchen; abonniert wird erst mit einem Klick auf einen Treffer
    fn search_channels(&mut self, query: String, cx: &mut Context<Self>) {
        if query.is_empty() || self.channels_busy {
            return;
        }
        let Some((bin, _)) = ytdlp::resolve(&self.cfg) else {
            self.sub_result(Err("yt-dlp nicht gefunden – siehe Einstellungen".into()), cx);
            return;
        };
        self.channels_busy = true;
        // Bleibt nach dem ersten Abo offen, falls noch mehr dazukommen sollen
        self.sub_add_open = true;
        cx.notify();
        let cookies = self.cfg.cookies_browser.clone();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { subs::search_channels(&bin, &query, &cookies) }).await;
            let _ = this.update(cx, |app, cx| {
                app.channels_busy = false;
                app.channels = match res {
                    Ok(found) => {
                        if found.is_empty() {
                            app.sub_result(Err("Kein Kanal gefunden".into()), cx);
                        }
                        found
                    }
                    Err(e) => {
                        log::push(log::Level::Error, "Abos", &format!("Kanalsuche: {e}"));
                        app.sub_result(Err(format!("Suche nicht möglich: {}", log::readable(&e))), cx);
                        vec![]
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Kanal, Playlist oder Feed abonnieren. `false`, wenn der Link nicht passt.
    pub(crate) fn subscribe(&mut self, raw: &str, cx: &mut Context<Self>) -> bool {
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
    pub(crate) fn sub_result(&mut self, res: Result<String, String>, cx: &mut Context<Self>) {
        let (text, error) = match res {
            Ok(t) => (t, false),
            Err(t) => (t, true),
        };
        if self.window.is_none() {
            notify::message(&text);
        }
        self.show_notice(Notice { text, error, ..Default::default() }, cx);
    }

    pub(crate) fn render_subs(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                this.channels.clear();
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
                    .icon(IconName::Search)
                    .label("Los")
                    .loading(self.channels_busy || !self.subscribing.is_empty())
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

        let found = self.channels.iter().enumerate().map(|(i, c)| {
            let url = c.url();
            let on = self.subs.has_sub(&url, None);
            let busy = self.subscribing.contains(&url);
            h_flex()
                .gap_3()
                .px_3()
                .py_2()
                .rounded_lg()
                .border_1()
                .border_color(border)
                .bg(card_bg)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_1()
                                .min_w_0()
                                .child(div().min_w_0().font_weight(FontWeight::SEMIBOLD).truncate().child(c.name.clone()))
                                .when(c.verified, |d| d.child(Icon::new(IconName::CircleCheck).flex_none().size_3p5().text_color(muted))),
                        )
                        .when(!c.about.is_empty(), |d| d.child(div().text_xs().text_color(muted).truncate().child(c.about.clone()))),
                )
                .child(
                    Button::new(("channel-add", i))
                        .small()
                        .outline()
                        .label(if on { "Abonniert" } else { "Abonnieren" })
                        .icon(if on { IconName::Check } else { IconName::Plus })
                        .disabled(on)
                        .loading(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.subscribe(&url, cx);
                        })),
                )
        });
        let found = (!self.channels.is_empty()).then(|| {
            div().id("channels").flex_none().h(px((self.channels.len() as f32 * 66.).min(330.))).overflow_y_scrollbar().child(v_flex().gap_2().pr_2().children(found))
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
                .child(div().text_xs().child("Oben nach einem Kanal suchen oder einen Link einfügen"))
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
            .when(self.sub_add_open || self.subs.subs.is_empty(), |d| d.child(add_row).children(found))
            .when(!self.subs.subs.is_empty(), |this| this.child(tools).child(chips).children(words_row))
            .child(list)
    }
}
