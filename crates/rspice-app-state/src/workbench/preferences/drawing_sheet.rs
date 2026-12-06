//! The personal drawing-sheet default.
//!
//! Project-owned formats live in `DesignManagementCatalog`. This domain is
//! deliberately owned by `UserPreferences`: it seeds new projects and is the
//! format a sheet whose format comes from the personal default reads.

use serde::{Deserialize, Deserializer, Serialize};

use crate::state::{DrawingSheetInheritance, SchematicSheetFormat};

use super::UserPreferences;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DrawingSheetPersonalPreferences {
    pub default_format: SchematicSheetFormat,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DrawingSheetPersonalPreferencesWire {
    default_format: SchematicSheetFormat,
}

impl<'de> Deserialize<'de> for DrawingSheetPersonalPreferences {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = DrawingSheetPersonalPreferencesWire::deserialize(deserializer)?;
        let value = Self {
            default_format: wire.default_format,
        };
        value.validate().map_err(serde::de::Error::custom)?;
        Ok(value)
    }
}

impl Default for DrawingSheetPersonalPreferences {
    fn default() -> Self {
        Self {
            default_format: SchematicSheetFormat::default()
                .try_update(|draft| {
                    draft.inheritance = DrawingSheetInheritance::UserDefault;
                })
                .expect("the canonical personal drawing-sheet default is valid"),
        }
    }
}

impl DrawingSheetPersonalPreferences {
    pub fn validate(&self) -> Result<(), String> {
        if self.default_format.inheritance != DrawingSheetInheritance::UserDefault {
            return Err(
                "The personal drawing-sheet default must retain personal-default ownership."
                    .to_owned(),
            );
        }
        self.default_format
            .validate()
            .map_err(|error| error.to_string())?;
        if self.default_format != self.default_format.without_project_owned_title_values() {
            return Err(
                "Personal drawing-sheet defaults cannot duplicate project-owned title values."
                    .to_owned(),
            );
        }
        Ok(())
    }
}

impl UserPreferences {
    /// Typed personal sheet preferences; the defaults where the stored ones
    /// do not validate.
    #[must_use]
    pub fn drawing_sheet_personal_preferences(&self) -> DrawingSheetPersonalPreferences {
        if self.drawing_sheet.validate().is_ok() {
            self.drawing_sheet.clone()
        } else {
            DrawingSheetPersonalPreferences::default()
        }
    }

    /// Atomically replace the personal drawing-sheet preference domain.
    pub fn set_drawing_sheet_personal_preferences(
        &mut self,
        settings: DrawingSheetPersonalPreferences,
    ) -> Result<(), String> {
        settings.validate()?;
        self.drawing_sheet = settings;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DrawingSheetDisplayUnit;

    #[test]
    fn personal_sheet_preferences_round_trip_through_user_preference_authority() {
        let mut preferences = UserPreferences::default();
        let mut settings = preferences.drawing_sheet_personal_preferences();
        settings.default_format = settings
            .default_format
            .try_update(|draft| {
                draft.display_unit = DrawingSheetDisplayUnit::Inches;
            })
            .unwrap();

        preferences
            .set_drawing_sheet_personal_preferences(settings.clone())
            .unwrap();
        let encoded = serde_json::to_string(&preferences).unwrap();
        let restored: UserPreferences = serde_json::from_str(&encoded).unwrap();

        assert_eq!(restored.drawing_sheet_personal_preferences(), settings);
    }
}
