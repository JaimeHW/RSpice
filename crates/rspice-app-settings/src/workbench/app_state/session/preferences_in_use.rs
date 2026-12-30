//! The preferences something in the window has already read.
//!
//! Most preferences are read where they are used, each time. These few were
//! read once, to set something up, so a change to one of them is passed on:
//! by the pages, by an import, and when another RSpice window changed it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rspice_app_services::workbench::slots::platform::trim_recent_files;

use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::framework::requests::{ApplyPathVariables, ApplyWaveformDefaults};
use crate::workbench::{
    ChoicePreference, FolderListPreference, TogglePreference, UserPreferences, WorkbenchSession,
};

/// Those preferences as they were before a change.
#[derive(Debug, Clone)]
pub(crate) struct PreferencesInUse {
    path_variables: BTreeMap<String, String>,
    library_folders: Vec<PathBuf>,
    waveform_defaults: (usize, bool),
    recent_files_listed: usize,
}

impl PreferencesInUse {
    pub(crate) fn of(preferences: &UserPreferences) -> Self {
        Self {
            path_variables: preferences.path_variables().clone(),
            library_folders: preferences
                .folders(FolderListPreference::LibraryFolders)
                .to_vec(),
            waveform_defaults: (
                preferences.choice(ChoicePreference::AcPhase),
                preferences.toggle(TogglePreference::WaveMinorGrid),
            ),
            recent_files_listed: preferences.recent_files_listed(),
        }
    }

    /// Make each of them that has changed since take effect.
    pub(crate) fn put_changes_in_effect(
        self,
        model: &mut Model,
        workbench: &mut WorkbenchSession,
        platform: &mut PlatformState,
    ) {
        let now = Self::of(&model.preferences);
        if now.path_variables != self.path_variables {
            // A library a variable may now name is read again.
            workbench.outbox.push(ApplyPathVariables {
                variables: now.path_variables,
            });
        }
        if now.library_folders != self.library_folders {
            // A validated deck was validated through the folders that were,
            // the way a change to a project's own search paths leaves its
            // validation behind.
            model.invalidate_source_evidence();
        }
        if now.waveform_defaults != self.waveform_defaults {
            // The open viewer starts from them, as a new one would.
            workbench.outbox.push(ApplyWaveformDefaults);
        }
        if now.recent_files_listed != self.recent_files_listed {
            trim_recent_files(model, platform);
        }
    }
}
