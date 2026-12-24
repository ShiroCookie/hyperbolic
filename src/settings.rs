//! Seite „Einstellungen“ mit Protokoll, Design und Backup.

use super::*;

impl HyperApp {
    pub(crate) fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn save_backup(&mut self, cx: &mut Context<Self>) {
        match backup::to_json(&self.cfg, &self.subs, &self.stats) {
            Ok(json) => self.save_as(&format!("hyperbolic-backup-{}.json", stats::fmt_date(stats::now())), json, "Backup gespeichert", cx),
            Err(e) => self.show_error(format!("Backup nicht möglich: {e}"), cx),
        }
    }

    pub(crate) fn confirm_restore(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn restore_backup(&mut self, b: backup::Backup, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((p, _)) = store::locked().first() {
            self.show_error(format!("Abgebrochen: {} lässt sich nicht öffnen. Bitte erst die Rechte prüfen und Hyperbolic neu starten.", p.display()), cx);
            return;
        }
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

    pub(crate) fn set_accent(&mut self, hex: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.cfg.accent = hex.trim().to_string();
        self.cfg.save();
        accent::apply(&self.cfg.accent, cx);
        window.refresh();
        cx.notify();
    }

    pub(crate) fn section(title: &str) -> Div {
        v_flex().child(div().pb_2().text_lg().font_weight(FontWeight::BOLD).child(title.to_string()))
    }

    /// Zeile: links Name und Erklärung, rechts das Bedienelement (rutscht bei wenig Platz darunter)
    pub(crate) fn row(label: &str, hint: Option<&str>, control: impl IntoElement, muted: Hsla) -> Div {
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

    pub(crate) fn cfg_check(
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

    pub(crate) fn render_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    pub(crate) fn render_log(&self, cx: &mut Context<Self>) -> Div {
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

    pub(crate) fn set_design(&mut self, d: Design, window: &mut Window, cx: &mut Context<Self>) {
        self.cfg.design = d;
        self.cfg.save();
        accent::apply_design(d, &self.cfg.accent, cx);
        window.refresh();
        cx.notify();
    }

    /// Kleine Vorschau eines Designs zum Anklicken
    pub(crate) fn design_card(&self, i: usize, d: Design, cx: &mut Context<Self>) -> AnyElement {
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
