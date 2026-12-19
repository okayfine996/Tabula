//! Type colors are saved by name rather than RGB. Each choice has a light
//! and a dark variant, so a system appearance change stays legible.
use serde::{Deserialize, Serialize};

/// Stable names for the per-type choices in the local preferences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Shade {
    Neutral,
    Teal,
    Blue,
    Purple,
    Rose,
    Amber,
    Green,
    #[default]
    #[serde(other)]
    Auto,
}

/// The row order may change without reinterpreting an existing preference.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct CellColors {
    pub(crate) text: Shade,
    pub(crate) integer: Shade,
    pub(crate) decimal: Shade,
    pub(crate) boolean: Shade,
    pub(crate) date_time: Shade,
    pub(crate) json: Shade,
    pub(crate) bytes: Shade,
    pub(crate) null: Shade,
}

impl CellColors {
    pub(crate) const DISTINCT: Self = Self {
        text: Shade::Neutral,
        integer: Shade::Blue,
        decimal: Shade::Teal,
        boolean: Shade::Green,
        date_time: Shade::Purple,
        json: Shade::Amber,
        bytes: Shade::Rose,
        null: Shade::Auto,
    };
}

#[cfg(test)]
mod tests {
    use super::{CellColors, Shade};
    use crate::config::settings::AppSettings;

    #[test]
    fn test_should_read_old_settings_and_roundtrip_colors() -> anyhow::Result<()> {
        let mut old: AppSettings = toml::from_str("editor_font_size = 17")?;
        assert_eq!(old.cell_colors, CellColors::default());
        old.cell_colors = CellColors::DISTINCT;
        let restored: AppSettings = toml::from_str(&toml::to_string(&old)?)?;
        assert_eq!(restored.editor_font_size, 17);
        assert_eq!(restored.cell_colors, CellColors::DISTINCT);
        let other: AppSettings =
            toml::from_str("[cellColors]\nbytes = 'custom'\ndateTime = 'teal'")?;
        assert_eq!(other.cell_colors.bytes, Shade::Auto);
        assert_eq!(other.cell_colors.date_time, Shade::Teal);
        Ok(())
    }
}
