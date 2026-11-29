//! Line 6 artwork source setting (pure logic, unit-tested).

use std::path::Path;

use openpodgo_core::res::ResChoice;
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

#[cfg(test)]
mod tests {
    use super::*;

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
