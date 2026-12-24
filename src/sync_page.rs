//! Abgleich mit dem Sync-Server aus Sicht der App, und seine Einstellungen.

use super::*;

impl HyperApp {
    pub(crate) fn check_sync(&mut self, cx: &mut Context<Self>) {
        if !self.sync.ready() {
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

    pub(crate) fn run_sync(&mut self, cx: &mut Context<Self>) {
        if self.sync_busy || !self.sync.ready() {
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
    pub(crate) fn synced(&mut self, out: &sync::Outcome, cx: &mut Context<Self>) {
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

    pub(crate) fn connect_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn disconnect_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync.key.clear();
        self.sync_qr = false;
        self.sync.rejoin();
        self.sync.save();
        self.sync_error = None;
        self.ui.sync_key.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub(crate) fn import_sync(&mut self, text: String, _: &mut Window, cx: &mut Context<Self>) {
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

    pub(crate) fn render_sync(&self, cx: &mut Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let on = self.sync.active();
        let status = if self.sync_busy {
            "Wird abgeglichen…".to_string()
        } else if self.sync.paused {
            "Angehalten, weil sich eine Datei nicht öffnen lässt. Rechte prüfen und Hyperbolic neu starten".to_string()
        } else if let Some(e) = &self.sync_error {
            format!("{e}. Änderungen werden gemerkt und später abgeglichen")
        } else if on && self.sync.last_ok > 0 {
            format!("Zuletzt abgeglichen {}", subs::fmt_ago(self.sync.last_ok as i64))
        } else {
            "Nicht verbunden".to_string()
        };
        let color = if self.sync.paused || self.sync_error.is_some() { cx.theme().danger } else { muted };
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

    pub(crate) fn render_pair(&self, cx: &mut Context<Self>) -> Div {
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
}
