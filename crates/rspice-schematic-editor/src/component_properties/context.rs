//! Live display evidence and interaction results for the component editor.

/// Live, non-editable evidence shown under a component's typed parameters.
///
/// The property draft remains owned by [`super::ComponentPropertyDraft`]. This
/// projection is rebuilt from authoritative application state every frame, so
/// model provenance and the stimulus a source follows can never become a
/// second source of truth.
///
/// It carries only what this editor is for, which is changing the instance.
/// Where its pins land and what a retained run measured on it are readings of
/// the instance in place, and the design inspector states both beside the
/// schematic, where a reader can act on them without first dismissing a modal.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComponentEditorContext {
    /// What this part is, in one word: the device for a primitive, the cell
    /// and view for an instance of a master.
    pub subtitle: String,
    /// The master an instance stands for. Empty for a primitive, which the
    /// engine implements and no library holds.
    pub library_cell: String,
    /// Which stimulus this instance follows, if any. `None` for anything that
    /// is not an independent source, which is every component with no
    /// waveform to follow.
    pub stimulus: Option<StimulusEditorContext>,
}

/// What the editor shows about one source's link to the stimulus library.
///
/// Every field is read from the library and the instance when the frame is
/// built; nothing here is retained, so the section in the evidence pane and
/// Simulate's Stimuli page cannot describe one instance differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StimulusEditorContext {
    /// What the source follows.
    pub follows: SourceFollows,
    /// Whether the project has any stimulus at all: with none, there is
    /// nothing to use and the verb is not offered.
    pub library_is_empty: bool,
    /// Why Use stimulus cannot be taken now, where the sheet or the library
    /// says so: the verb is greyed with it.
    pub use_refusal: Option<String>,
    /// Why Save as stimulus cannot be taken now.
    pub save_refusal: Option<String>,
    /// Why Make local copy cannot be taken now.
    pub local_copy_refusal: Option<String>,
}

/// What a source follows, as the editor states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceFollows {
    /// Nothing: the source holds its own values.
    Nothing,
    /// The stimulus of this name.
    Stimulus(String),
    /// A stimulus the project no longer has.
    Missing,
}

/// Result of the component editor interaction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ComponentPropertyDialogResult {
    /// No action taken
    #[default]
    None,
    /// User clicked Apply - commit and retain the editor.
    Applied,
    /// User clicked OK - commit and close after the host accepts the change.
    AppliedAndClose,
    /// Close the editor and open the use half of the stimulus link dialog.
    UseStimulus,
    /// Close the editor and open the save half of the stimulus link dialog.
    SaveAsStimulus,
    /// Close the editor and show the followed stimulus in the Stimulus
    /// Library workspace.
    OpenInLibrary,
    /// Give this instance its stimulus's values as its own now, and reload
    /// the editor from what that leaves behind.
    MakeLocalCopy,
    /// User clicked Cancel - changes discarded
    Cancelled,
}
