//! Colours and fonts. Numbers use Kibernetyk Mono (SIL OFL 1.1, see assets/fonts/OFL.txt).

use eframe::egui;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, FontTweak};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0d, 0x11, 0x17);
pub const CARD: Color32 = Color32::from_rgb(0x15, 0x1b, 0x23);
pub const BORDER: Color32 = Color32::from_rgb(0x26, 0x30, 0x41);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xed, 0xf3);
pub const MUTED: Color32 = Color32::from_rgb(0x8b, 0x98, 0xa9);
pub const GREEN: Color32 = Color32::from_rgb(0x3f, 0xb9, 0x7f);
pub const RED: Color32 = Color32::from_rgb(0xf0, 0x64, 0x6e);
pub const BLUE: Color32 = Color32::from_rgb(0x6c, 0xb6, 0xff);
pub const AMBER: Color32 = Color32::from_rgb(0xe3, 0xb3, 0x41);
pub const GRID: Color32 = Color32::from_rgb(0x1c, 0x24, 0x30);

/// Muted tints used to tell price levels apart in the depth panel.
pub const LEVEL_TINTS: [Color32; 6] = [
    Color32::from_rgb(0x1d, 0x4b, 0x57),
    Color32::from_rgb(0x3a, 0x35, 0x68),
    Color32::from_rgb(0x5b, 0x4a, 0x1d),
    Color32::from_rgb(0x2a, 0x4d, 0x3c),
    Color32::from_rgb(0x5a, 0x2f, 0x4a),
    Color32::from_rgb(0x2f, 0x47, 0x66),
];

/// How far the mono font's glyphs are shifted down, as a fraction of the font size.
pub const MONO_DY: f32 = 0.15;

pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("kibernetyk".into()))
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "kibernetyk".into(),
        // Kibernetyk has a tall line gap and a high ascent, so its capitals sit about 0.15 em above the
        // middle of their line box. Shift the glyphs down so text centres in buttons, rows and chips.
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/KibernetykMono-Regular.ttf")).tweak(FontTweak { y_offset_factor: MONO_DY, ..Default::default() })),
    );
    // Named family falls back to the default fonts for glyphs Kibernetyk lacks.
    let mut chain = vec!["kibernetyk".to_string()];
    chain.extend(fonts.families[&FontFamily::Monospace].clone());
    fonts.families.insert(FontFamily::Name("kibernetyk".into()), chain);
    ctx.set_fonts(fonts);

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = BG;
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER);
    v.override_text_color = Some(TEXT);
    // egui keeps one style for a light system theme and one for a dark one, and follows the system.
    // Dark visuals in both, and a pinned preference, so library widgets (toolbars, dialogs, menus)
    // are dark on a machine whose system theme is light.
    ctx.all_styles_mut(|style| style.visuals = v.clone());
    ctx.set_theme(egui::ThemePreference::Dark);
}

/// Price text the way TWS shows it: four decimals below $1, two from $1 up.
pub fn fmt_price(p: f64) -> String {
    if p.abs() < 1.0 {
        format!("{p:.4}")
    } else {
        format!("{p:.2}")
    }
}

/// Whole shares with thousands separators.
pub fn fmt_size(s: f64) -> String {
    let n = s.round() as i64;
    let digits = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_and_size_formats() {
        assert_eq!(fmt_price(0.8748), "0.8748");
        assert_eq!(fmt_price(5.7), "5.70");
        assert_eq!(fmt_size(23200.0), "23,200");
        assert_eq!(fmt_size(100.0), "100");
        assert_eq!(fmt_size(-1280.0), "-1,280");
    }
}
