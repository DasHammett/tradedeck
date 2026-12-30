//! Colours and fonts. Numbers use Kibernetyk Mono (SIL OFL 1.1, see assets/fonts/OFL.txt).

use eframe::egui;
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, FontTweak};
use std::sync::atomic::{AtomicU32, Ordering};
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

/// How far the built-in mono font's glyphs are shifted down, as a fraction of the font size.
pub const MONO_DY: f32 = 0.15;

static DATA_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0
static UI_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// The size of the data font relative to the built-in 14 points.
pub fn data_scale() -> f32 {
    f32::from_bits(DATA_SCALE.load(Ordering::Relaxed))
}

/// A size in points for the data font (numbers in tables, depth, tape): `size` is what the layout was
/// designed with, scaled by the chosen font size.
pub fn mono(size: f32) -> FontId {
    FontId::new(size * data_scale(), FontFamily::Name("kibernetyk".into()))
}

/// A size for interface text, scaled by the chosen interface font size.
pub fn ui_sz(size: f32) -> f32 {
    size * f32::from_bits(UI_SCALE.load(Ordering::Relaxed))
}

/// A height that must hold data-font text: grows with the font size, never shrinks below the design.
pub fn dh(height: f32) -> f32 {
    height * data_scale().max(1.0)
}

/// How far a font's glyphs must be shifted down (as a fraction of the font size) so that capitals and digits
/// sit in the middle of their line box, which is where buttons, rows and chips centre their text. egui
/// puts the baseline `ascent` below the top of a line `ascent - descent + gap` tall; capitals reach
/// `cap` above the baseline. Measured from the font file, so any font centres correctly. For the built-in
/// font this gives 0.152, matching the hand-tuned `MONO_DY`.
pub fn centre_offset(bytes: &[u8]) -> Option<f32> {
    let f = ttf_parser::Face::parse(bytes, 0).ok()?;
    let upm = f.units_per_em() as f32;
    // ttf-parser already picks the typographic metrics when the font asks for them.
    let (asc, desc, gap) = (f.ascender() as f32, f.descender() as f32, f.line_gap() as f32);
    let cap = f
        .capital_height()
        .map(|c| c as f32)
        .or_else(|| f.glyph_index('H').and_then(|g| f.glyph_bounding_box(g)).map(|b| b.y_max as f32))
        .unwrap_or(0.7 * upm);
    let off = ((asc - desc + gap) / 2.0 - (asc - cap / 2.0)) / upm;
    off.is_finite().then_some(off.clamp(-0.5, 0.5))
}

/// Font files found on this computer: display name (file name without extension) and path.
pub fn system_fonts() -> Vec<(String, String)> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    if cfg!(windows) {
        dirs.push("C:\\Windows\\Fonts".into());
        if let Some(d) = dirs::data_local_dir() {
            dirs.push(d.join("Microsoft").join("Windows").join("Fonts"));
        }
    } else {
        for d in ["/usr/share/fonts", "/usr/local/share/fonts", "/Library/Fonts", "/System/Library/Fonts"] {
            dirs.push(d.into());
        }
        if let Some(h) = dirs::home_dir() {
            dirs.push(h.join(".fonts"));
            dirs.push(h.join(".local").join("share").join("fonts"));
        }
    }
    fn walk(dir: &std::path::Path, depth: u32, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                if depth < 6 {
                    walk(&path, depth + 1, out);
                }
            } else if path.extension().and_then(|x| x.to_str()).is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "ttf" | "otf")) {
                if let Some(stem) = path.file_stem().and_then(|x| x.to_str()) {
                    out.push((stem.to_string(), path.to_string_lossy().into_owned()));
                }
            }
        }
    }
    let mut out = Vec::new();
    for d in dirs {
        walk(&d, 0, &mut out);
    }
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then(a.1.cmp(&b.1)));
    out.dedup_by(|a, b| a.1 == b.1);
    out
}

fn load_font(path: &str) -> Result<(Vec<u8>, f32), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    let off = centre_offset(&bytes).ok_or_else(|| format!("{path} is not a usable TrueType/OpenType font"))?;
    Ok((bytes, off))
}

/// Installs the fonts and sizes of `cfg`. Returns a message when a chosen font file could not be used
/// (the built-in one is used instead).
pub fn apply_fonts(ctx: &egui::Context, cfg: &crate::config::FontCfg) -> Option<String> {
    let mut problem = None;
    let mut fonts = FontDefinitions::default();

    // Data font: the numbers and tables.
    let data = if cfg.data_path.trim().is_empty() {
        None
    } else {
        match load_font(cfg.data_path.trim()) {
            Ok(v) => Some(v),
            Err(e) => {
                problem = Some(e);
                None
            }
        }
    };
    let data_font = match data {
        Some((bytes, off)) => FontData::from_owned(bytes).tweak(FontTweak { y_offset_factor: off, ..Default::default() }),
        // Kibernetyk has a tall line gap and a high ascent, so its capitals sit about 0.15 em above the
        // middle of their line box. Shift the glyphs down so text centres in buttons, rows and chips.
        None => FontData::from_static(include_bytes!("../assets/fonts/KibernetykMono-Regular.ttf")).tweak(FontTweak { y_offset_factor: MONO_DY, ..Default::default() }),
    };
    fonts.font_data.insert("kibernetyk".into(), Arc::new(data_font));
    // Named family falls back to the default fonts for glyphs the chosen font lacks.
    let mut chain = vec!["kibernetyk".to_string()];
    chain.extend(fonts.families[&FontFamily::Monospace].clone());
    fonts.families.insert(FontFamily::Name("kibernetyk".into()), chain);

    // Interface font: everything that is not a number.
    if !cfg.ui_path.trim().is_empty() {
        match load_font(cfg.ui_path.trim()) {
            Ok((bytes, off)) => {
                fonts.font_data.insert("uifont".into(), Arc::new(FontData::from_owned(bytes).tweak(FontTweak { y_offset_factor: off, ..Default::default() })));
                fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "uifont".into());
            }
            Err(e) => problem = Some(e),
        }
    }
    ctx.set_fonts(fonts);

    let ds = (cfg.data_size.clamp(8.0, 40.0) / 14.0).max(0.1);
    let us = (cfg.ui_size.clamp(8.0, 40.0) / 14.0).max(0.1);
    DATA_SCALE.store(ds.to_bits(), Ordering::Relaxed);
    UI_SCALE.store(us.to_bits(), Ordering::Relaxed);
    // egui's own text styles (buttons, labels, menus, library widgets) follow the interface size.
    let base = egui::Style::default().text_styles;
    ctx.all_styles_mut(|style| {
        for (ts, f) in style.text_styles.iter_mut() {
            if let Some(b) = base.get(ts) {
                f.size = b.size * us;
            }
        }
    });
    problem
}

pub fn install(ctx: &egui::Context, fonts: &crate::config::FontCfg) -> Option<String> {
    let problem = apply_fonts(ctx, fonts);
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
    problem
}

/// Price text the way TWS shows it: four decimals below $1, two from $1 up.
pub fn fmt_price(p: f64) -> String {
    if p.abs() < 1.0 {
        format!("{p:.4}")
    } else {
        format!("{p:.2}")
    }
}

/// A price with one more decimal (the Orders tab): fills at a fraction of a cent show up.
pub fn fmt_price3(p: f64) -> String {
    if p.abs() < 1.0 {
        format!("{p:.4}")
    } else {
        format!("{p:.3}")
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

#[cfg(test)]
mod font_tests {
    use super::*;

    #[test]
    fn measured_offset_matches_the_hand_tuned_one() {
        let bytes = include_bytes!("../assets/fonts/KibernetykMono-Regular.ttf");
        let off = centre_offset(bytes).unwrap();
        assert!((off - MONO_DY).abs() < 0.01, "{off}");
    }

    #[test]
    fn rejects_non_fonts() {
        assert!(centre_offset(b"not a font").is_none());
    }
}
