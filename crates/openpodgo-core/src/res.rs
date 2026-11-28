//! Locating the user-supplied POD Go Edit resources (`res/`).
//!
//! The official icons, images and fonts are proprietary and are **never**
//! part of this repository. Users copy the `res/` folder of their own POD Go
//! Edit installation; this module finds it. Search order:
//!
//! 1. an explicitly configured directory (app settings),
//! 2. the `OPENPODGO_RES` environment variable,
//! 3. `res/` next to the executable or in any parent directory of it,
//! 4. `res/` in the current working directory or its parents (dev checkout),
//! 5. `$XDG_DATA_HOME/openpodgo/res` (default `~/.local/share/openpodgo/res`).
//!
//! A directory qualifies when it contains `icons/models/`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const ENV_VAR: &str = "OPENPODGO_RES";

/// Does `dir` look like a POD Go Edit `res/` folder?
pub fn is_res_dir(dir: &Path) -> bool {
    dir.join("icons").join("models").is_dir()
}

/// `$XDG_DATA_HOME/openpodgo/res` (or `~/.local/share/openpodgo/res`).
pub fn user_res_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))?;
    Some(base.join("openpodgo").join("res"))
}

fn search_upwards(start: &Path) -> Option<PathBuf> {
    start.ancestors().map(|a| a.join("res")).find(|c| is_res_dir(c))
}

/// Find the resources directory; `None` means the UI uses placeholders.
pub fn find_res_dir(configured: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured.filter(|p| is_res_dir(p)) {
        return Some(p.to_path_buf());
    }
    if let Some(p) = std::env::var_os(ENV_VAR).map(PathBuf::from).filter(|p| is_res_dir(p)) {
        return Some(p);
    }
    if let Some(p) = std::env::current_exe().ok().and_then(|e| e.parent().and_then(search_upwards)) {
        return Some(p);
    }
    if let Some(p) = std::env::current_dir().ok().and_then(|d| search_upwards(&d)) {
        return Some(p);
    }
    user_res_dir().filter(|p| is_res_dir(p))
}

/// Parse `images/main/imageinfo.xml`: image name → (rows, columns) of its
/// sprite grid. Tolerant line-based parse of `<image rows=".." columns="..">name</image>`.
pub fn parse_imageinfo(xml: &str) -> HashMap<String, (u32, u32)> {
    let attr = |tag: &str, name: &str| -> Option<u32> {
        let key = format!("{name}=\"");
        let start = tag.find(&key)? + key.len();
        let end = tag[start..].find('"')? + start;
        tag[start..end].parse().ok()
    };
    let mut out = HashMap::new();
    let mut rest = xml;
    while let Some(open) = rest.find("<image ") {
        let after = &rest[open..];
        let Some(gt) = after.find('>') else { break };
        let tag = &after[..gt];
        let Some(close) = after[gt..].find("</image>") else { break };
        let name = after[gt + 1..gt + close].trim().to_string();
        let rows = attr(tag, "rows").unwrap_or(1);
        let cols = attr(tag, "columns").unwrap_or(1);
        out.insert(name, (rows.max(1), cols.max(1)));
        rest = &after[gt + close..];
    }
    out
}

/// UI category → `PG_Category_*.png` icon file.
pub fn category_icon_file(category: Option<&str>, preset_eq: bool) -> &'static str {
    match category {
        Some("EQ") if preset_eq => "PG_Category_EQFixed.png",
        Some("Amp") => "PG_Category_Amp.png",
        Some("Cab") => "PG_Category_Cab.png",
        Some("Dist") => "PG_Category_Distortion.png",
        Some("Dyn") => "PG_Category_Dynamics.png",
        Some("EQ") => "PG_Category_EQ.png",
        Some("Mod") => "PG_Category_Modulation.png",
        Some("Delay") => "PG_Category_Delay.png",
        Some("Reverb") => "PG_Category_Reverb.png",
        Some("Pitch") => "PG_Category_Pitch.png",
        Some("Filter") => "PG_Category_Filter.png",
        Some("Wah") => "PG_Category_Wah.png",
        Some("Vol") => "PG_Category_Volume.png",
        Some("Send/Return") => "PG_Category_FXLoop.png",
        Some("Looper") => "PG_Category_Looper.png",
        _ => "PG_Category_None.png",
    }
}

/// Chain endpoint sprites (Line 6's `%N` = frame count convention).
pub const INPUT_ICON: &str = "PG_Category_Input_%5.png";
pub const OUTPUT_ICON: &str = "PG_Category_Output_%2.png";

/// Frame count encoded in a file name (`Foo_%5.png` → 5).
pub fn frames_in_name(fname: &str) -> u32 {
    fname
        .rsplit_once("_%")
        .and_then(|(_, r)| r.strip_suffix(".png"))
        .and_then(|n| n.parse().ok())
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imageinfo_parse() {
        let xml = r#"<image_list>
    <image ID="1" columns="1" rows="12" use="yes">animate-connect-small</image>
    <image ID="3" columns="2" rows="1" use="yes">bg-about</image>
</image_list>"#;
        let m = parse_imageinfo(xml);
        assert_eq!(m["animate-connect-small"], (12, 1));
        assert_eq!(m["bg-about"], (1, 2));
    }

    #[test]
    fn frames() {
        assert_eq!(frames_in_name(INPUT_ICON), 5);
        assert_eq!(frames_in_name("PG_Category_Amp.png"), 1);
    }
}
