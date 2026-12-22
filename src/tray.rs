//! Symbol im Systemabschnitt der Kontrollleiste (StatusNotifierItem: KDE, viele andere).

use crate::launch::{APP_ID, ICON_PNG};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// Fenster zeigen (Klick auf das Symbol)
    Show,
    /// Fenster zeigen und zu den Abos wechseln
    ShowSubs,
    Quit,
}

/// Aktion plus Wayland-Token des Klicks (nötig, um das Fenster nach vorn zu holen)
pub type Click = (Action, Option<String>);

struct Icon {
    tx: Sender<Click>,
    tooltip: String,
    online: Arc<AtomicBool>,
    icons: Vec<ksni::Icon>,
}

impl Icon {
    fn send(&self, action: Action) {
        // Das Token kann knapp nach dem Klick eintreffen
        let token = (0..10).find_map(|i| {
            if i > 0 {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            ksni::current_xdg_activation_token()
        });
        let _ = self.tx.send((action, token));
    }
}

impl ksni::Tray for Icon {
    fn id(&self) -> String {
        APP_ID.into()
    }
    fn title(&self) -> String {
        "Hyperbolic".into()
    }
    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }
    // Als Bilddaten statt als Name: funktioniert auch ohne installiertes Icon
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icons.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Hyperbolic".into(), description: self.tooltip.clone(), ..Default::default() }
    }
    fn activate(&mut self, _: i32, _: i32) {
        self.send(Action::Show);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let item = |label: &str, action: Action| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |t: &mut Self| t.send(action)),
                ..Default::default()
            }
            .into()
        };
        vec![
            item("Hyperbolic öffnen", Action::Show),
            item("Abos", Action::ShowSubs),
            ksni::MenuItem::Separator,
            item("Beenden", Action::Quit),
        ]
    }
    fn watcher_online(&self) {
        self.online.store(true, Ordering::SeqCst);
    }
    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        self.online.store(false, Ordering::SeqCst);
        true // weiterlaufen: Plasma kann neu starten
    }
}

pub struct Tray {
    handle: Handle<Icon>,
    online: Arc<AtomicBool>,
    tooltip: String,
}

impl Tray {
    /// `None`, wenn es keine Kontrollleiste mit Symbolen gibt. Blockiert kurz (D-Bus).
    pub fn start(tx: Sender<Click>) -> Option<Self> {
        let online = Arc::new(AtomicBool::new(true));
        let icon = Icon { tx, tooltip: String::new(), online: online.clone(), icons: pixmaps() };
        let handle = icon.spawn().ok()?;
        Some(Self { handle, online, tooltip: String::new() })
    }

    /// Ist das Symbol gerade wirklich zu sehen? Sonst darf das Fenster nicht verschwinden.
    pub fn visible(&self) -> bool {
        self.online.load(Ordering::SeqCst) && !self.handle.is_closed()
    }

    pub fn set_tooltip(&mut self, text: String) {
        if text != self.tooltip {
            self.tooltip = text.clone();
            self.handle.update(move |t| t.tooltip = text);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

/// App-Icon in mehreren Größen als ARGB (so verlangt es das Protokoll)
fn pixmaps() -> Vec<ksni::Icon> {
    let Ok(img) = image::load_from_memory(ICON_PNG) else { return vec![] };
    [24u32, 48, 64]
        .into_iter()
        .map(|s| {
            let mut data = img.resize_exact(s, s, image::imageops::FilterType::Lanczos3).to_rgba8().into_raw();
            for px in data.chunks_exact_mut(4) {
                px.rotate_right(1); // RGBA -> ARGB
            }
            ksni::Icon { width: s as i32, height: s as i32, data }
        })
        .collect()
}
