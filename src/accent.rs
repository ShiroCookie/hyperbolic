//! Design (Hell/Grau/Dunkel) und Akzentfarbe: färbt Knöpfe, Fortschritt, Markierungen und Zähler der ganzen App.

use crate::config::Design;
use gpui_kit::component::theme::{Theme, ThemeMode, ThemeTokens};
use gpui_kit::{App, Hsla, Rgba, WindowAppearance};

pub const DEFAULT: &str = "#7c5cff";

/// (Name, Hex) – wählbar in den Einstellungen
pub const PRESETS: [(&str, &str); 9] = [
    ("Lila", "#7c5cff"),
    ("Blau", "#3b82f6"),
    ("Cyan", "#06b6d4"),
    ("Grün", "#10b981"),
    ("Limette", "#84cc16"),
    ("Bernstein", "#f59e0b"),
    ("Orange", "#f97316"),
    ("Rot", "#ef4444"),
    ("Pink", "#ec4899"),
];

/// "#7c5cff" / "7c5cff" -> Farbe (nur volle 6-stellige Hex-Werte)
pub fn parse(hex: &str) -> Option<Hsla> {
    let hex = hex.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Rgba::try_from(format!("#{hex}").as_str()).ok().map(Hsla::from)
}

/// Wahrgenommene Helligkeit 0–1 (WCAG); Lila wirkt dunkler als Limette bei gleichem L-Wert
fn luminance(c: Hsla) -> f32 {
    let c = Rgba::from(c);
    let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
}

fn shift(c: Hsla, dl: f32) -> Hsla {
    Hsla { l: (c.l + dl).clamp(0.0, 1.0), ..c }
}

/// Grunddesign setzen, danach die Akzentfarbe
pub fn apply_design(design: Design, hex: &str, cx: &mut App) {
    let light = match design {
        Design::Light => true,
        Design::System => matches!(cx.window_appearance(), WindowAppearance::Light | WindowAppearance::VibrantLight),
        Design::Grey | Design::Dark => false,
    };
    Theme::change(if light { ThemeMode::Light } else { ThemeMode::Dark }, None, cx);
    if design == Design::Grey {
        grey(Theme::global_mut(cx));
    }
    apply(hex, cx);
}

/// Farben für die Vorschau in den Einstellungen: Hintergrund, Seitenleiste, Linien, Text
pub fn preview(design: Design) -> [u32; 4] {
    match design {
        Design::Light => [0xffffff, 0xf5f5f7, 0xd3d4da, 0x17181c],
        Design::Grey => [0x25262b, 0x1e1f23, 0x4b4d56, 0xf4f5f7],
        Design::Dark | Design::System => [0x0a0a0a, 0x111114, 0x3a3b42, 0xf5f5f6],
    }
}

/// Dunkles Theme mit Grau- statt Schwarztönen
fn grey(t: &mut Theme) {
    let c = |hex: &str| parse(hex).expect("feste Farbe ist gültig");
    let (base, side, card, hover, border) = (c("#25262b"), c("#1e1f23"), c("#303238"), c("#3a3c43"), c("#41434b"));
    t.background = base;
    t.group_box = base;
    t.accordion = base;
    t.colors.list = base;
    t.table = base;
    t.tab_active = base;
    t.title_bar = side;
    t.sidebar = side;
    t.sidebar_accent = card;
    t.sidebar_border = border;
    t.popover = c("#2b2d32");
    t.secondary = card;
    t.secondary_hover = hover;
    t.secondary_active = c("#34363c");
    t.button_secondary = card;
    t.button_secondary_hover = hover;
    t.button_secondary_active = c("#34363c");
    t.accent = hover;
    t.muted = c("#35373d");
    t.skeleton = card;
    t.border = border;
    t.input = c("#4b4d56");
    t.switch = c("#55575f");
    t.muted_foreground = c("#aeb1ba");
}

/// Setzt die Akzentfarbe ins Theme. Nach jedem Theme-Wechsel (hell/dunkel) erneut aufrufen.
pub fn apply(hex: &str, cx: &mut App) {
    let c = parse(hex).or_else(|| parse(DEFAULT)).expect("Standardfarbe ist gültig");
    // Sehr helle Akzente brauchen dunkle Schrift auf Knöpfen
    let on = if luminance(c) > 0.3 { Hsla::black() } else { Hsla::white() };
    let t = Theme::global_mut(cx);
    t.primary = c;
    t.primary_hover = shift(c, 0.06);
    t.primary_active = shift(c, -0.06);
    t.primary_foreground = on;
    t.ring = c;
    t.progress_bar = c;
    t.sidebar_primary = c;
    t.sidebar_primary_foreground = on;
    t.button_primary = c;
    t.button_primary_hover = shift(c, 0.06);
    t.button_primary_active = shift(c, -0.06);
    t.button_primary_foreground = on;
    t.slider_bar = c;
    t.chart_1 = c;
    // Knöpfe & Co. lesen aus den abgeleiteten Tokens -> neu berechnen
    t.tokens = ThemeTokens::from(&t.colors);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_text_contrast() {
        let l = |hex| luminance(parse(hex).unwrap());
        assert!(l(DEFAULT) < 0.3 && l("#3b82f6") < 0.3, "weiße Schrift");
        assert!(l("#84cc16") > 0.3 && l("#f59e0b") > 0.3, "schwarze Schrift");
    }

    #[test]
    fn parses_hex() {
        assert!(parse("#7c5cff").is_some());
        assert!(parse("7C5CFF").is_some());
        assert!(parse("#7c5").is_none());
        assert!(parse("#zzzzzz").is_none());
        for (_, hex) in PRESETS {
            assert!(parse(hex).is_some(), "{hex}");
        }
    }
}
