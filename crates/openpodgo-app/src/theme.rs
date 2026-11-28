//! Dark theme and the official POD Go Edit category palette.

use eframe::egui::{self, Color32};

/// General app background (POD Go Edit main window).
pub const BACKGROUND: Color32 = Color32::from_rgb(0x18, 0x19, 0x1b);
pub const PANEL: Color32 = Color32::from_rgb(0x1f, 0x21, 0x24);
pub const LINE: Color32 = Color32::from_rgb(0x3a, 0x3f, 0x47);
pub const LABEL: Color32 = Color32::from_rgb(0x9a, 0xa0, 0xa8);
pub const CARET: Color32 = Color32::from_rgb(0xe6, 0xe6, 0xe6);
pub const EMPTY_BORDER: Color32 = Color32::from_rgb(0x4a, 0x4f, 0x57);
pub const GLYPH: Color32 = Color32::from_rgb(0xc9, 0xcd, 0xd3);
/// Loaded preset in the librarian (amber text).
pub const LOADED_AMBER: Color32 = Color32::from_rgb(0xf5, 0xa6, 0x23);

/// Official hex per UI category (`color` field of PGModelCatalog.json).
pub fn category_color(category: Option<&str>) -> Color32 {
    let hex: u32 = match category {
        Some("Amp") | Some("Cab") => 0xDD1111,
        Some("Dist") => 0xf5901e,
        Some("Dyn") | Some("EQ") => 0xDDCC00,
        Some("Mod") => 0x0094E9,
        Some("Delay") => 0x00CC00,
        Some("Reverb") => 0xFF5C00,
        Some("Pitch") | Some("Filter") => 0xAD46E2,
        Some("Wah") => 0xA844DB,
        Some("Vol") => 0x38A696,
        None => 0x606060,
        _ => 0x9C9C9C,
    };
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Short label drawn on a block when no icon is available.
pub fn category_abbrev(category: Option<&str>) -> &'static str {
    match category {
        Some("Amp") => "AMP",
        Some("Cab") => "CAB",
        Some("Dist") => "DRV",
        Some("Dyn") => "DYN",
        Some("EQ") => "EQ",
        Some("Mod") => "MOD",
        Some("Delay") => "DLY",
        Some("Reverb") => "REV",
        Some("Pitch") => "PIT",
        Some("Filter") => "FLT",
        Some("Wah") => "WAH",
        Some("Vol") => "VOL",
        Some("Send/Return") => "FX",
        Some("Looper") => "LPR",
        Some(_) => "?",
        None => "",
    }
}

/// Dimmed version of a color (bypassed block).
pub fn dimmed(c: Color32) -> Color32 {
    let hsva = egui::ecolor::Hsva::from(c);
    egui::ecolor::Hsva::new(hsva.h, hsva.s * 0.4, hsva.v * 0.5, hsva.a).into()
}

/// Near-black background tinted with the color (inspector header).
pub fn tinted_bg(c: Color32) -> Color32 {
    let mix = |b: u8, x: u8| (b as f32 * 0.85 + x as f32 * 0.15).round() as u8;
    Color32::from_rgb(mix(BACKGROUND.r(), c.r()), mix(BACKGROUND.g(), c.g()), mix(BACKGROUND.b(), c.b()))
}

/// Apply the dark theme.
pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = BACKGROUND;
    v.faint_bg_color = Color32::from_rgb(0x24, 0x26, 0x2a);
    v.selection.bg_fill = Color32::from_rgb(0x3b, 0x4a, 0x63);
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.set_theme(egui::ThemePreference::Dark);
}
