//! Loading of POD Go Edit artwork as egui textures.
//!
//! Lookup order for every asset: the user-supplied `res/` folder (proprietary,
//! never in the repo — see [`openpodgo_core::res`]), then the project's own
//! neutral placeholders (embedded in the binary), then `None` so the UI can
//! fall back to drawn shapes and text.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::PathBuf;

use eframe::egui::{self, Color32, ColorImage, TextureFilter, TextureHandle, TextureOptions, Vec2};
use openpodgo_core::{catalog, res};

macro_rules! placeholders {
    ($($rel:literal),* $(,)?) => {
        &[$(($rel, include_bytes!(concat!("../../../assets/placeholder/", $rel)) as &[u8])),*]
    };
}

/// Neutral placeholder art shipped with the project (no Line 6 artwork).
const PLACEHOLDERS: &[(&str, &[u8])] = placeholders![
    "icons/category/PG_Category_Amp.png",
    "icons/category/PG_Category_Cab.png",
    "icons/category/PG_Category_Cab_Legacy.png",
    "icons/category/PG_Category_Delay.png",
    "icons/category/PG_Category_Distortion.png",
    "icons/category/PG_Category_Dynamics.png",
    "icons/category/PG_Category_EQ.png",
    "icons/category/PG_Category_EQFixed.png",
    "icons/category/PG_Category_FXLoop.png",
    "icons/category/PG_Category_Filter.png",
    "icons/category/PG_Category_IR.png",
    "icons/category/PG_Category_Input_%5.png",
    "icons/category/PG_Category_Looper.png",
    "icons/category/PG_Category_Modulation.png",
    "icons/category/PG_Category_None.png",
    "icons/category/PG_Category_Output_%2.png",
    "icons/category/PG_Category_Pitch.png",
    "icons/category/PG_Category_Preamp.png",
    "icons/category/PG_Category_Reverb.png",
    "icons/category/PG_Category_Volume.png",
    "icons/category/PG_Category_Wah.png",
    "icons/models/placeholder.png",
    "images/main/PODGoLogo-small.png",
];

/// Filtering for every texture: linear, plus linear mipmaps so that large
/// sources (e.g. 256 px model icons drawn at 56 pt) downscale smoothly.
pub const TEXTURE_OPTIONS: TextureOptions =
    TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR };

/// Logo images in `images/main`, best first: the large official logo
/// (870 × 150) stays sharp at high zoom; the small sprite (98 × 21) and the
/// embedded placeholder are fallbacks.
const LOGO_CANDIDATES: [&str; 2] = ["PODGoLogo", "PODGoLogo-small"];

/// First name in `names` for which `available` holds.
fn pick_first<'a>(names: &[&'a str], available: impl Fn(&str) -> bool) -> Option<&'a str> {
    names.iter().copied().find(|n| available(n))
}

/// `src` scaled to fit into `max`, keeping the aspect ratio.
pub fn fit_size(src: Vec2, max: Vec2) -> Vec2 {
    src * (max.x / src.x).min(max.y / src.y)
}

/// Texture cache over res/ + placeholders.
pub struct Assets {
    res: Option<PathBuf>,
    sprite_grid: HashMap<String, (u32, u32)>,
    cache: HashMap<String, Option<TextureHandle>>,
    /// Chosen logo image, decided once per resource folder.
    logo_name: OnceCell<Option<&'static str>>,
}

impl Assets {
    pub fn new(res: Option<PathBuf>) -> Self {
        let sprite_grid = res
            .as_ref()
            .and_then(|r| std::fs::read_to_string(r.join("images/main/imageinfo.xml")).ok())
            .map(|x| res::parse_imageinfo(&x))
            .unwrap_or_default();
        Self { res, sprite_grid, cache: HashMap::new(), logo_name: OnceCell::new() }
    }

    /// Raw image: official res/ first, then the embedded placeholder.
    fn load_rgba(&self, rel: &str) -> Option<image::RgbaImage> {
        if let Some(root) = &self.res
            && let Ok(img) = image::open(root.join(rel))
        {
            return Some(img.into_rgba8());
        }
        let bytes = PLACEHOLDERS.iter().find(|(p, _)| *p == rel)?.1;
        image::load_from_memory(bytes).ok().map(|i| i.into_rgba8())
    }

    fn texture(
        &mut self,
        ctx: &egui::Context,
        key: String,
        make: impl FnOnce(&Self) -> Option<image::RgbaImage>,
    ) -> Option<TextureHandle> {
        if let Some(t) = self.cache.get(&key) {
            return t.clone();
        }
        let tex = make(self).map(|img| {
            let size = [img.width() as usize, img.height() as usize];
            let ci = ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            ctx.load_texture(&key, ci, TEXTURE_OPTIONS)
        });
        self.cache.insert(key, tex.clone());
        tex
    }

    /// Official model icon, or its category icon as fallback.
    pub fn model_icon(&mut self, ctx: &egui::Context, model_name: &str) -> Option<TextureHandle> {
        if let Some(fname) = catalog::icon_file(model_name) {
            let rel = format!("icons/models/{fname}");
            if let Some(t) = self.texture(ctx, rel.clone(), |s| s.load_rgba(&rel)) {
                return Some(t);
            }
        }
        catalog::model_info(model_name)?;
        let preset_eq = catalog::eq_kind(model_name) == Some(catalog::EqKind::Preset);
        self.category_icon(ctx, catalog::display_category(model_name), preset_eq)
    }

    /// `PG_Category_*` icon for a UI category.
    pub fn category_icon(
        &mut self,
        ctx: &egui::Context,
        category: Option<&str>,
        preset_eq: bool,
    ) -> Option<TextureHandle> {
        let rel = format!("icons/category/{}", res::category_icon_file(category, preset_eq));
        self.texture(ctx, rel.clone(), |s| s.load_rgba(&rel))
    }

    /// Chain endpoint glyph ("input"/"output"): frame 1 of the sprite, tinted
    /// light so the dark monochrome art is visible.
    pub fn chain_icon(&mut self, ctx: &egui::Context, input: bool) -> Option<TextureHandle> {
        let fname = if input { res::INPUT_ICON } else { res::OUTPUT_ICON };
        let rel = format!("icons/category/{fname}");
        self.texture(ctx, format!("chain:{rel}"), |s| {
            let img = s.load_rgba(&rel)?;
            let frames = res::frames_in_name(fname).max(1);
            let h = img.height() / frames;
            let mut glyph = image::imageops::crop_imm(&img, 0, h, img.width(), h).to_image();
            for p in glyph.pixels_mut() {
                let a = p[3];
                *p = image::Rgba([0xc9, 0xcd, 0xd3, a]);
            }
            Some(glyph)
        })
    }

    /// Frame of a `res/images/main` image (sprites per imageinfo.xml).
    pub fn ui_image(&mut self, ctx: &egui::Context, name: &str, frame: u32) -> Option<TextureHandle> {
        let rel = format!("images/main/{name}.png");
        let grid = self.sprite_grid.get(name).copied().unwrap_or((1, 1));
        self.texture(ctx, format!("ui:{name}:{frame}"), |s| {
            let img = s.load_rgba(&rel)?;
            let (rows, cols) = grid;
            if (rows, cols) == (1, 1) {
                return Some(img);
            }
            let (w, h) = (img.width() / cols, img.height() / rows);
            let (row, col) = (frame / cols, frame % cols);
            if row >= rows {
                return None;
            }
            Some(image::imageops::crop_imm(&img, col * w, row * h, w, h).to_image())
        })
    }

    /// The app logo: the best of [`LOGO_CANDIDATES`] found in res/ or the placeholders.
    pub fn logo(&mut self, ctx: &egui::Context) -> Option<TextureHandle> {
        let name = *self.logo_name.get_or_init(|| {
            pick_first(&LOGO_CANDIDATES, |n| self.load_rgba(&format!("images/main/{n}.png")).is_some())
        });
        let name = name?;
        self.ui_image(ctx, name, 0)
    }

    /// Font files from res/fonts (Roboto is the official app's font).
    pub fn font_file(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.res.as_ref()?.join("fonts").join(name)).ok()
    }
}

/// Tint used to draw a bypassed block's icon.
pub const BYPASS_TINT: Color32 = Color32::from_rgba_premultiplied(90, 90, 90, 140);

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{TextureFilter, vec2};

    #[test]
    fn logo_prefers_large_file() {
        assert_eq!(pick_first(&LOGO_CANDIDATES, |_| true), Some("PODGoLogo"));
    }

    #[test]
    fn logo_falls_back_to_small() {
        assert_eq!(pick_first(&LOGO_CANDIDATES, |n| n == "PODGoLogo-small"), Some("PODGoLogo-small"));
    }

    #[test]
    fn logo_none_when_nothing_available() {
        assert_eq!(pick_first(&LOGO_CANDIDATES, |_| false), None);
    }

    #[test]
    fn placeholder_logo_is_embedded() {
        assert!(PLACEHOLDERS.iter().any(|(p, _)| *p == "images/main/PODGoLogo-small.png"));
        // The large logo exists only in res/, never as a placeholder.
        assert!(!PLACEHOLDERS.iter().any(|(p, _)| *p == "images/main/PODGoLogo.png"));
    }

    #[test]
    fn fit_size_keeps_aspect_and_bounds() {
        let max = vec2(180.0, 34.0);
        for (src, want) in [
            (vec2(870.0, 150.0), vec2(180.0, 31.03)),
            (vec2(98.0, 21.0), vec2(158.67, 34.0)),
            (vec2(360.0, 96.0), vec2(127.5, 34.0)),
        ] {
            let got = fit_size(src, max);
            assert!((got - want).length() < 0.05, "{src:?} -> {got:?}, want {want:?}");
            assert!(got.x <= max.x + 1e-3 && got.y <= max.y + 1e-3);
        }
    }

    #[test]
    fn textures_use_mipmaps() {
        assert_eq!(TEXTURE_OPTIONS.magnification, TextureFilter::Linear);
        assert_eq!(TEXTURE_OPTIONS.minification, TextureFilter::Linear);
        assert_eq!(TEXTURE_OPTIONS.mipmap_mode, Some(TextureFilter::Linear));
    }
}
