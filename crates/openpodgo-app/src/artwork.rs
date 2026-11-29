//! Line 6 artwork source setting (pure logic, unit-tested).

use std::path::Path;

use openpodgo_core::res::{ResChoice, ResStatus};
use serde::{Deserialize, Serialize};

/// Where the Line 6 artwork comes from, as chosen in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtworkMode {
    /// Search the default locations (the `res/` folder).
    Auto,
    /// The folder stored in `Settings.res_dir`.
    Custom,
    /// No Line 6 artwork, neutral placeholders only.
    Off,
}

/// Mode in effect. `None` means settings from a version before this option:
/// a stored `res_dir` was a custom folder, otherwise auto-detect.
pub fn effective_mode(mode: Option<ArtworkMode>, res_dir: Option<&Path>) -> ArtworkMode {
    mode.unwrap_or(if res_dir.is_some() {
        ArtworkMode::Custom
    } else {
        ArtworkMode::Auto
    })
}

/// The core lookup choice for a mode and the stored custom folder.
pub fn choice(mode: Option<ArtworkMode>, res_dir: Option<&Path>) -> ResChoice<'_> {
    match effective_mode(mode, res_dir) {
        ArtworkMode::Auto => ResChoice::Auto,
        ArtworkMode::Custom => ResChoice::Custom(res_dir),
        ArtworkMode::Off => ResChoice::Off,
    }
}

/// Severity of a [`status_line`], for colouring in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Line 6 artwork is in use.
    Ok,
    /// Placeholders, as intended or because nothing was found.
    Info,
    /// The custom folder setting is unusable.
    Error,
}

/// One-line, user-facing description of the resolved artwork source.
pub fn status_line(status: &ResStatus) -> (Level, String) {
    match status {
        ResStatus::Auto(p) => (
            Level::Ok,
            format!("In use: {} (found automatically)", p.display()),
        ),
        ResStatus::Custom(p) => (
            Level::Ok,
            format!("In use: {} (custom folder)", p.display()),
        ),
        ResStatus::NotFound => (
            Level::Info,
            "Not found \u{2013} neutral placeholders".into(),
        ),
        ResStatus::Off => (Level::Info, "Off \u{2013} neutral placeholders".into()),
        ResStatus::Invalid(p) => (
            Level::Error,
            format!(
                "Invalid folder (no icons/models/): {} \u{2013} neutral placeholders",
                p.display()
            ),
        ),
        ResStatus::NoPath => (
            Level::Error,
            "No folder set \u{2013} neutral placeholders".into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let p = std::path::PathBuf::from("/x");
        assert_eq!(
            status_line(&ResStatus::Off),
            (Level::Info, "Off \u{2013} neutral placeholders".into())
        );
        assert_eq!(
            status_line(&ResStatus::Auto(p.clone())),
            (Level::Ok, "In use: /x (found automatically)".into())
        );
        assert_eq!(
            status_line(&ResStatus::Custom(p.clone())),
            (Level::Ok, "In use: /x (custom folder)".into())
        );
        assert_eq!(status_line(&ResStatus::Invalid(p)).0, Level::Error);
        assert_eq!(status_line(&ResStatus::NoPath).0, Level::Error);
        assert_eq!(status_line(&ResStatus::NotFound).0, Level::Info);
    }

    #[test]
    fn legacy_res_dir_means_custom() {
        let p = Path::new("/x");
        assert_eq!(effective_mode(None, Some(p)), ArtworkMode::Custom);
        assert_eq!(choice(None, Some(p)), ResChoice::Custom(Some(p)));
    }

    #[test]
    fn legacy_without_res_dir_means_auto() {
        assert_eq!(effective_mode(None, None), ArtworkMode::Auto);
        assert_eq!(choice(None, None), ResChoice::Auto);
    }

    #[test]
    fn explicit_mode_wins_and_keeps_path() {
        let p = Path::new("/x");
        assert_eq!(choice(Some(ArtworkMode::Off), Some(p)), ResChoice::Off);
        assert_eq!(choice(Some(ArtworkMode::Auto), Some(p)), ResChoice::Auto);
        assert_eq!(
            choice(Some(ArtworkMode::Custom), None),
            ResChoice::Custom(None)
        );
    }
}
