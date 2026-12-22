//! Fenster unter Wayland nach vorn holen.
//!
//! Der Compositor erlaubt das nur mit einem Token, das beim Klick (Tray-Symbol, Startmenü)
//! vergeben wird. GPUI wertet es nur beim Programmstart aus und fordert später selbst eines
//! ohne Klick an – KDE lässt dann nur den Eintrag in der Taskleiste blinken.

use gpui_kit::Window;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::backend::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

/// Token, mit dem dieser Prozess gestartet wurde
pub fn startup_token() -> Option<String> {
    std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty())
}

struct State;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
delegate_noop!(State: ignore XdgActivationV1);

/// `false`: kein Wayland oder nicht unterstützt
pub fn activate(window: &Window, token: &str) -> bool {
    try_activate(window, token).is_some()
}

fn try_activate(window: &Window, token: &str) -> Option<()> {
    let RawDisplayHandle::Wayland(display) = HasDisplayHandle::display_handle(window).ok()?.as_raw() else { return None };
    let RawWindowHandle::Wayland(surface) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
    // SAFETY: Beide Zeiger gehören dem geöffneten GPUI-Fenster und bleiben während dieses
    // Aufrufs gültig. Die Verbindung wird nur mitbenutzt (eigene Ereignis-Warteschlange) und
    // beim Verwerfen nicht geschlossen.
    let (conn, id) = unsafe {
        let conn = Connection::from_backend(Backend::from_foreign_display(display.display.as_ptr().cast()));
        (conn, ObjectId::from_ptr(WlSurface::interface(), surface.surface.as_ptr().cast()).ok()?)
    };
    let surface = WlSurface::from_id(&conn, id).ok()?;
    let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
    let activation: XdgActivationV1 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    activation.activate(token.to_string(), &surface);
    activation.destroy();
    conn.flush().ok()
}
