//! Abspielen in mpv: Streams, gemerkte Stelle, gesehene Dateien.

use super::*;

impl HyperApp {
    pub(crate) fn play_request(&self, url: &str, file: &Path) -> player::Request {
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
    pub(crate) fn stream(&mut self, text: &str, quality: Quality, cx: &mut Context<Self>) -> bool {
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

    pub(crate) fn stream_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ui.url_input.read(cx).value().to_string();
        if self.stream(&text, self.selected_quality(cx), cx) {
            self.ui.url_input.update(cx, |s, cx| s.set_value("", window, cx));
        }
    }

    /// Zu welchem Video gehört die Datei in mpv? Fremde Dateien (z. B. selbst ins Fenster
    /// gezogen) kennt Hyperbolic nicht und lässt sie in Ruhe.
    pub(crate) fn playing_key(&mut self, file: &Path) -> Option<String> {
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

    pub(crate) fn on_playback(&mut self, ev: player::Playback, cx: &mut Context<Self>) {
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

    pub(crate) fn save_progress(&mut self) {
        self.subs.save();
        if !self.stats.streams.is_empty() {
            self.stats.save();
        }
        self.progress_dirty = false;
        self.save_soon = false;
        self.progress_saved = Instant::now();
    }

    /// Dateien gesehener Videos samt Größe – ohne das, was gerade in mpv läuft oder wartet
    pub(crate) fn watched_files(&self) -> (Vec<PathBuf>, u64) {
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
    pub(crate) fn delete_files(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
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
}
