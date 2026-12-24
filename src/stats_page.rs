//! Seite „Statistik“.

use super::*;

impl HyperApp {
    pub(crate) fn render_stats(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
}
