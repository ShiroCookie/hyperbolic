//! Akzentfarbe: färbt Knöpfe, Fortschritt, Markierungen und Zähler der ganzen App.

use gpui_kit::component::theme::{Theme, ThemeTokens};
use gpui_kit::{App, Hsla, Rgba};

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

fn shift(c: Hsla, dl: f32) -> Hsla {
    Hsla { l: (c.l + dl).clamp(0.0, 1.0), ..c }
}

/// Setzt die Akzentfarbe ins Theme. Nach jedem Theme-Wechsel (hell/dunkel) erneut aufrufen.
pub fn apply(hex: &str, cx: &mut App) {
    let c = parse(hex).or_else(|| parse(DEFAULT)).expect("Standardfarbe ist gültig");
    // Sehr helle Akzente brauchen dunkle Schrift auf Knöpfen
    let on = if c.l > 0.68 { Hsla::black() } else { Hsla::white() };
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
