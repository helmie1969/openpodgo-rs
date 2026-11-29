//! Locating the user-supplied POD Go Edit resources (`res/`).
//!
//! The official icons, images and fonts are proprietary and are **never**
//! part of this repository. Users copy the `res/` folder of their own POD Go
//! Edit installation; this module finds it. The user picks one of three
//! sources ([`ResChoice`]):
//!
//! * **Auto** (default) – `res/` in the same folder as the executable (the
//!   release layout). No other locations are searched.
//! * **Custom** – exactly the configured folder, for a `res/` anywhere else;
//!   an invalid folder does *not* fall back to `Auto`.
//! * **Off** – no Line 6 artwork at all, even if a `res/` exists.
//!
//! A directory qualifies when it contains `icons/models/`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Does `dir` look like a POD Go Edit `res/` folder?
pub fn is_res_dir(dir: &Path) -> bool {
    dir.join("icons").join("models").is_dir()
}

/// Where the Line 6 artwork should come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResChoice<'a> {
    /// `res/` next to the executable (see [`auto_res_dir`]).
    Auto,
    /// Exactly this folder (`None` or blank = no folder set).
    Custom(Option<&'a Path>),
    /// No Line 6 artwork; neutral placeholders only.
    Off,
}

/// Outcome of [`resolve`]; only `Auto` and `Custom` carry a usable folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResStatus {
    /// Found next to the executable.
    Auto(PathBuf),
    /// No valid `res/` next to the executable.
    NotFound,
    /// The configured custom folder is valid and in use.
    Custom(PathBuf),
    /// The configured custom folder has no `icons/models/` (or does not exist).
    Invalid(PathBuf),
    /// "Custom" was chosen, but no folder is set.
    NoPath,
    /// Line 6 artwork switched off by the user.
    Off,
}

impl ResStatus {
    /// The `res/` folder to load artwork from; `None` = placeholders.
    pub fn dir(&self) -> Option<&Path> {
        match self {
            ResStatus::Auto(p) | ResStatus::Custom(p) => Some(p),
            _ => None,
        }
    }
}

/// Resolve the user's choice. `Custom` and `Off` never look next to the executable.
pub fn resolve(choice: ResChoice<'_>) -> ResStatus {
    match choice {
        ResChoice::Off => ResStatus::Off,
        ResChoice::Custom(p) => match p.filter(|p| !p.as_os_str().to_string_lossy().trim().is_empty()) {
            None => ResStatus::NoPath,
            Some(p) if is_res_dir(p) => ResStatus::Custom(p.to_path_buf()),
            Some(p) => ResStatus::Invalid(p.to_path_buf()),
        },
        ResChoice::Auto => find_auto().map_or(ResStatus::NotFound, ResStatus::Auto),
    }
}

/// `res/` next to the running executable, if it is a valid `res/` folder.
pub fn find_auto() -> Option<PathBuf> {
    find_auto_for(&std::env::current_exe().ok()?)
}

/// `res/` next to `exe`, if valid. Parent folders are not searched.
pub fn find_auto_for(exe: &Path) -> Option<PathBuf> {
    res_next_to(exe).filter(|p| is_res_dir(p))
}

/// The `res/` folder belonging to the executable `exe` (whether or not it exists).
pub fn res_next_to(exe: &Path) -> Option<PathBuf> {
    exe.parent().map(|d| d.join("res"))
}

/// Where `Auto` looks, for display: `<folder of the executable>/res`.
pub fn auto_res_dir() -> Option<PathBuf> {
    res_next_to(&std::env::current_exe().ok()?)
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

    /// Fresh, empty temp directory unique to this test.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("openpodgo-res-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn valid_res(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        std::fs::create_dir_all(dir.join("icons").join("models")).unwrap();
        dir
    }

    #[test]
    fn off_ignores_valid_dir() {
        let _dir = valid_res("off");
        let status = resolve(ResChoice::Off);
        assert_eq!(status, ResStatus::Off);
        assert_eq!(status.dir(), None);
    }

    #[test]
    fn custom_valid_dir_used() {
        let dir = valid_res("custom-valid");
        let status = resolve(ResChoice::Custom(Some(&dir)));
        assert_eq!(status, ResStatus::Custom(dir.clone()));
        assert_eq!(status.dir(), Some(dir.as_path()));
    }

    #[test]
    fn custom_invalid_no_fallback() {
        // Exists, but has no icons/models/: must not fall back to auto-detect.
        let dir = temp_dir("custom-invalid");
        let status = resolve(ResChoice::Custom(Some(&dir)));
        assert_eq!(status, ResStatus::Invalid(dir));
        assert_eq!(status.dir(), None);
    }

    #[test]
    fn custom_missing_path() {
        let dir = temp_dir("custom-missing").join("does-not-exist");
        let status = resolve(ResChoice::Custom(Some(&dir)));
        assert_eq!(status, ResStatus::Invalid(dir));
        assert_eq!(status.dir(), None);
    }

    #[test]
    fn custom_none_is_no_path() {
        let status = resolve(ResChoice::Custom(None));
        assert_eq!(status, ResStatus::NoPath);
        assert_eq!(status.dir(), None);
        // A blank path counts as "no folder set" too.
        assert_eq!(resolve(ResChoice::Custom(Some(Path::new("  ")))), ResStatus::NoPath);
    }

    #[test]
    fn auto_status_matches_find_auto() {
        // Environment-dependent: only check consistency, not a concrete result.
        match resolve(ResChoice::Auto) {
            ResStatus::Auto(p) => assert_eq!(find_auto(), Some(p)),
            ResStatus::NotFound => assert_eq!(find_auto(), None),
            other => panic!("unexpected status for Auto: {other:?}"),
        }
    }

    #[test]
    fn auto_res_dir_is_next_to_executable() {
        let exe = Path::new("/opt/openpodgo/openpodgo");
        assert_eq!(res_next_to(exe), Some(PathBuf::from("/opt/openpodgo/res")));
    }

    #[test]
    fn auto_finds_res_next_to_executable() {
        // <base>/openpodgo with <base>/res → found.
        let base = temp_dir("auto-next");
        std::fs::create_dir_all(base.join("res").join("icons").join("models")).unwrap();
        assert_eq!(find_auto_for(&base.join("openpodgo")), Some(base.join("res")));
    }

    #[test]
    fn auto_ignores_parent_folders() {
        // <base>/res exists, but the program is in <base>/bin → not found.
        let base = temp_dir("auto-parent");
        std::fs::create_dir_all(base.join("res").join("icons").join("models")).unwrap();
        std::fs::create_dir_all(base.join("bin")).unwrap();
        assert_eq!(find_auto_for(&base.join("bin").join("openpodgo")), None);
    }

    #[test]
    fn frames() {
        assert_eq!(frames_in_name(INPUT_ICON), 5);
        assert_eq!(frames_in_name("PG_Category_Amp.png"), 1);
    }
}
