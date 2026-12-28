//! Transactional schematic grid, snap, and wire-routing settings.
//!
//! Grid display is device-local presentation state, snap targets are exact
//! runtime interaction state, and grid pitch is project-owned document policy.
//! Keeping one isolated draft across those owners gives the upgraded mockup a
//! real Apply/Cancel boundary and prevents partially applied canvas settings.

use egui::Context;

use crate::state::{GridStyle, SchematicWireRoutingStyle, WireRoutingMode};
use crate::ui::widgets::{CommandForm, DialogChoice, FormRows};
use crate::workbench::app::SchematicEditAuthority;
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

/// Governed snap-spacing choices shown by the upgraded schematic toolbar
/// transaction. `Free` disables snapping without replacing the document's
/// retained pitch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum GridSnapSpacingChoice {
    #[default]
    Free,
    Mm1,
    Mm1_25,
    Mm2_5,
}

impl GridSnapSpacingChoice {
    /// Free first, then the pitches finest first.
    pub(crate) const ALL: [Self; 4] = [Self::Free, Self::Mm1, Self::Mm1_25, Self::Mm2_5];

    /// The choice as the open sheet reads lengths.
    pub(crate) fn label(self, unit: crate::state::DrawingSheetDisplayUnit) -> String {
        self.pitch().map_or_else(
            || "Free".to_owned(),
            |pitch| crate::state::policy_labels::grid_pitch_label(pitch, unit),
        )
    }

    pub(crate) const fn pitch(self) -> Option<crate::state::SchematicGridPitch> {
        match self {
            Self::Free => None,
            Self::Mm1_25 => Some(crate::state::SchematicGridPitch::Mm1_25),
            Self::Mm2_5 => Some(crate::state::SchematicGridPitch::Mm2_5),
            Self::Mm1 => Some(crate::state::SchematicGridPitch::Mm1),
        }
    }

    pub(crate) const fn from_pitch(pitch: crate::state::SchematicGridPitch) -> Self {
        match pitch {
            crate::state::SchematicGridPitch::Mm1_25 => Self::Mm1_25,
            crate::state::SchematicGridPitch::Mm2_5 => Self::Mm2_5,
            crate::state::SchematicGridPitch::Mm1 => Self::Mm1,
        }
    }
}

/// Complete isolated candidate published by Grid, snap and wire routing.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GridSnapRoutingDraft {
    pub(crate) grid_style: crate::state::GridStyle,
    pub(crate) snap_spacing: GridSnapSpacingChoice,
    pub(crate) snap_engine: crate::state::SnapEngine,
    pub(crate) wire_routing: crate::state::WireRoutingMode,
}

impl Default for GridSnapRoutingDraft {
    fn default() -> Self {
        Self {
            grid_style: crate::state::GridStyle::Dots,
            snap_spacing: GridSnapSpacingChoice::Mm2_5,
            snap_engine: crate::state::SnapEngine::default(),
            wire_routing: crate::state::WireRoutingMode::HorizontalFirst,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GridSnapRoutingFocusTarget {
    SnapSpacing,
}

/// Application-modal transactional owner for the schematic canvas settings
/// popover. The original and draft are kept separately so Cancel is exact.
#[derive(Debug, Clone, Default)]
pub struct GridSnapRoutingDialogState {
    pub open: bool,
    pub(crate) draft: GridSnapRoutingDraft,
    pub(crate) authority: Option<SchematicEditAuthority>,
    pub(crate) validation_error: Option<String>,
    pub(crate) focus_target: Option<GridSnapRoutingFocusTarget>,
}

impl GridSnapRoutingDialogState {
    pub(crate) fn open(&mut self, draft: GridSnapRoutingDraft, authority: SchematicEditAuthority) {
        *self = Self {
            open: true,
            draft,
            authority: Some(authority),
            validation_error: None,
            focus_target: None,
        };
    }

    pub(crate) fn close(&mut self) {
        *self = Self::default();
    }
}

pub(crate) const TITLE: &str = "Grid, snap and wire routing";
pub const PRIMARY: &str = "Apply canvas settings";
/// Why the canvas settings cannot change while something is being drawn.
pub const SETTINGS_BLOCKED: &str =
    "Finish or cancel the drawing in progress before changing snap or routing.";
const DESCRIPTION: &str = "The grid is drawn at the snap spacing and thinned as you zoom out. Snap targets are what the cursor locks onto.";
const GRID_STYLES: [GridStyle; 3] = [GridStyle::Dots, GridStyle::Lines, GridStyle::Off];

pub fn open_grid_snap_routing_dialog(
    dialog: &mut GridSnapRoutingDialogState,
    grid: GridStyle,
    model: &Model,
    workbench: &mut WorkbenchSession,
) -> bool {
    if dialog.open {
        return false;
    }
    if model.schematic.canvas_settings_change_blocked() {
        workbench.prompt_warning(SETTINGS_BLOCKED);
        return false;
    }

    let snap = &model.schematic.session.editor.snap_engine;
    let spacing = if snap.enabled && snap.snap_to_grid {
        GridSnapSpacingChoice::from_pitch(model.schematic.document().document_policy.grid_pitch)
    } else {
        GridSnapSpacingChoice::Free
    };
    let draft = GridSnapRoutingDraft {
        grid_style: grid,
        snap_spacing: spacing,
        snap_engine: model.schematic.session.editor.snap_engine.clone(),
        // A session left in angled routing opens on Orthogonal where the
        // document cannot take angled wires, so the draft can be applied.
        wire_routing: match model.schematic.session.editor.wire_drawing.routing_mode {
            mode if mode.is_orthogonal() || angled_routing_allowed(model) => mode,
            _ => WireRoutingMode::HorizontalFirst,
        },
    };
    let authority = SchematicEditAuthority::capture(model);
    dialog.open(draft, authority);
    true
}

/// Draw Grid, snap and wire routing over its draft and what the model
/// allows; what the reader chose.
pub(in crate::workbench) fn show_grid_snap_routing_form(
    transaction: &mut GridSnapRoutingDialogState,
    model: &Model,
    ctx: &Context,
) -> DialogChoice {
    let read_only = model.schematic_edit_read_only();
    let angled_routing = angled_routing_allowed(model);
    let validation_error = transaction.validation_error.clone();
    let mut spacing_id = None;
    let choice = CommandForm::new(TITLE, PRIMARY)
        .describe(DESCRIPTION)
        // A refusal is known only once Apply is pressed.
        .status(validation_error.as_deref().map_or(Ok(None), Err))
        .show(ctx, |rows| {
            let (grid, spacing) = grid_snap_routing_rows(
                rows,
                transaction,
                read_only,
                angled_routing,
                model.active_sheet_display_unit(),
            );
            spacing_id = Some(spacing);
            Some(grid)
        });
    if let Some(GridSnapRoutingFocusTarget::SnapSpacing) = transaction.focus_target.take()
        && let Some(id) = spacing_id
    {
        ctx.memory_mut(|memory| memory.request_focus(id));
    }

    choice
}

/// Why Apply refused, and the field the refusal belongs to.
#[derive(Debug)]
pub(crate) struct GridSnapRoutingCommitError {
    pub(crate) message: String,
    pub(crate) focus_target: Option<GridSnapRoutingFocusTarget>,
}

impl GridSnapRoutingCommitError {
    pub(crate) fn new(
        message: impl Into<String>,
        focus_target: Option<GridSnapRoutingFocusTarget>,
    ) -> Self {
        Self {
            message: message.into(),
            focus_target,
        }
    }
}

/// Why 45° and free routing are unavailable under an orthogonal policy.
pub(crate) const ANGLED_ROUTING_REASON: &str = "45\u{00b0} and free routing need the any-angle junction policy; \
     this document keeps its wiring and junctions orthogonal.";

/// Angled wires are drawn only where the document's junction policy keeps
/// dots at angled joins too.
pub(crate) fn angled_routing_allowed(model: &Model) -> bool {
    model.schematic.document().document_policy.wire_junctions
        == crate::state::WireJunctionPolicy::AnyAngle
}

pub(in crate::workbench) const fn routing_style(
    mode: WireRoutingMode,
) -> SchematicWireRoutingStyle {
    match mode {
        WireRoutingMode::HorizontalFirst | WireRoutingMode::VerticalFirst => {
            SchematicWireRoutingStyle::Orthogonal
        }
        WireRoutingMode::FortyFiveDegree => SchematicWireRoutingStyle::FortyFiveDegree,
        WireRoutingMode::Diagonal => SchematicWireRoutingStyle::FreeAngle,
    }
}

/// The form's rows. Returns the grid display's and the snap spacing's
/// controls: the first takes the caret on open, the second after Apply
/// refused the spacing.
fn grid_snap_routing_rows(
    rows: &mut FormRows<'_>,
    transaction: &mut GridSnapRoutingDialogState,
    read_only: bool,
    angled_routing: bool,
    unit: crate::state::DrawingSheetDisplayUnit,
) -> (egui::Id, egui::Id) {
    let grid_options = GRID_STYLES.map(|style| grid_style_label(style).to_owned());
    let grid = rows.select_with_response(
        "Grid display",
        "grid-snap-routing-display",
        grid_style_label(transaction.draft.grid_style),
        &grid_options,
    );
    if let Some(index) = grid.picked {
        transaction.draft.grid_style = GRID_STYLES[index];
        transaction.validation_error = None;
    }

    let spacing_labels = GridSnapSpacingChoice::ALL.map(|choice| choice.label(unit));
    let spacing = rows.select_with_response(
        "Snap spacing",
        "grid-snap-routing-spacing",
        &transaction.draft.snap_spacing.label(unit),
        &spacing_labels,
    );
    if let Some(index) = spacing.picked {
        transaction.draft.snap_spacing = GridSnapSpacingChoice::ALL[index];
        // A pitch is a grid to snap to; Free is no grid. The object targets
        // are kept either way.
        transaction.draft.snap_engine.enabled = true;
        transaction.draft.snap_engine.snap_to_grid =
            transaction.draft.snap_spacing != GridSnapSpacingChoice::Free;
        transaction.validation_error = None;
    }
    if read_only {
        rows.derived("Only Free applies here: this view cannot change the document pitch.");
    }

    // The spacing is the grid's switch: a pitch snaps to that grid, Free to
    // none, so the grid is not ticked again among the targets.
    let snap = &mut transaction.draft.snap_engine;
    if rows.checks(
        "Snap targets",
        &mut [
            ("Terminals", &mut snap.snap_to_terminals),
            ("Junctions", &mut snap.snap_to_junctions),
            ("Wire endpoints", &mut snap.snap_to_wire_endpoints),
            ("Wire segments", &mut snap.snap_to_wire_segments),
        ],
    ) {
        transaction.validation_error = None;
    }
    if transaction.draft.snap_spacing == GridSnapSpacingChoice::Free {
        rows.derived("Free snaps to no grid; the pins, junctions and wires ticked here still catch the pointer.");
    }

    // The two square bends are always offered; the angled routes only where
    // the document keeps dots at angled joins. "/" flips between the square
    // bends while routing.
    let routing_modes: &[WireRoutingMode] = if angled_routing {
        &ROUTING_MODES
    } else {
        &ROUTING_MODES[..2]
    };
    let routing_options = routing_modes
        .iter()
        .map(|mode| routing_label(*mode).to_owned())
        .collect::<Vec<_>>();
    if let Some(index) = rows.select(
        "Wire routing",
        "grid-snap-routing-wire-routing",
        routing_label(transaction.draft.wire_routing),
        &routing_options,
    ) && let Some(mode) = routing_modes.get(index)
    {
        transaction.draft.wire_routing = *mode;
        transaction.validation_error = None;
    }
    if !angled_routing {
        rows.derived(
            "45\u{00b0} and free routing need a schematic created with Wire routing set to Any angle in Preferences.",
        );
    }
    (grid.response.id, spacing.response.id)
}

pub const fn grid_style_label(style: GridStyle) -> &'static str {
    match style {
        GridStyle::Dots => "Dots",
        GridStyle::Lines => "Lines",
        GridStyle::Off => "Off",
    }
}

/// The routing choices, square bends first.
const ROUTING_MODES: [WireRoutingMode; 4] = [
    WireRoutingMode::HorizontalFirst,
    WireRoutingMode::VerticalFirst,
    WireRoutingMode::FortyFiveDegree,
    WireRoutingMode::Diagonal,
];

const fn routing_label(mode: WireRoutingMode) -> &'static str {
    match mode {
        WireRoutingMode::HorizontalFirst => "Horizontal first",
        WireRoutingMode::VerticalFirst => "Vertical first",
        WireRoutingMode::FortyFiveDegree => "45\u{00b0}",
        WireRoutingMode::Diagonal => "Free",
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::state::write_policy::LocalSafeModeOptions;
    use crate::state::{SchematicGridPitch, SchematicWireRoutingStyle, Tool};
    use crate::workbench::design::test_host::DesignTestHost;

    /// Apply, over the slot, the model and the session.
    fn commit_grid_snap_routing(
        state: &mut DesignTestHost,
    ) -> Result<(), GridSnapRoutingCommitError> {
        state
            .design
            .commit_grid_snap_routing(&mut state.model, &mut state.workbench)
    }

    #[test]
    fn open_captures_an_isolated_exact_draft_and_models_free_without_fake_pitch() {
        let mut state = DesignTestHost::default();
        state.design.set_grid_style(GridStyle::Lines);
        state.model.schematic.session.editor.snap_engine.enabled = false;
        state.model.schematic.session.editor.snap_engine.snap_radius = 7;
        state
            .model
            .schematic
            .session
            .editor
            .snap_engine
            .snap_to_wire_segments = false;
        state
            .model
            .schematic
            .session
            .editor
            .wire_drawing
            .routing_mode = WireRoutingMode::VerticalFirst;

        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        let draft = &state.design.grid_snap_routing.draft;
        assert_eq!(draft.grid_style, GridStyle::Lines);
        assert_eq!(draft.snap_spacing, GridSnapSpacingChoice::Free);
        assert_eq!(draft.snap_engine.snap_radius, 7);
        assert!(!draft.snap_engine.snap_to_wire_segments);
        assert_eq!(draft.wire_routing, WireRoutingMode::VerticalFirst);

        state.design.grid_snap_routing.draft.grid_style = GridStyle::Off;
        assert_eq!(
            state.design.grid,
            GridStyle::Lines,
            "editing the draft must not publish live presentation state"
        );
    }

    #[test]
    fn apply_publishes_every_owner_and_records_only_the_document_pitch() {
        let mut state = DesignTestHost::default();
        // 45° routing is offered only under the any-angle junction policy.
        state
            .model
            .schematic
            .document_mut_for_test()
            .document_policy
            .wire_junctions = crate::state::WireJunctionPolicy::AnyAngle;
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        let draft = &mut state.design.grid_snap_routing.draft;
        draft.grid_style = GridStyle::Lines;
        draft.snap_spacing = GridSnapSpacingChoice::Mm1_25;
        draft.snap_engine.snap_radius = 9;
        draft.snap_engine.snap_to_terminals = false;
        draft.snap_engine.snap_to_junctions = false;
        draft.snap_engine.snap_to_wire_endpoints = false;
        draft.snap_engine.snap_to_wire_segments = true;
        draft.wire_routing = WireRoutingMode::FortyFiveDegree;

        assert!(commit_grid_snap_routing(&mut state).is_ok());

        assert_eq!(state.design.grid, GridStyle::Lines);
        assert_eq!(
            state.model.schematic.document().document_policy.grid_pitch,
            SchematicGridPitch::Mm1_25
        );
        assert_eq!(state.model.schematic.document().grid_size, 5);
        assert!(state.model.schematic.can_undo());
        assert!(state.model.schematic.session.editor.snap_engine.enabled);
        assert_eq!(
            state.model.schematic.session.editor.snap_engine.grid_size,
            5
        );
        assert_eq!(
            state.model.schematic.session.editor.snap_engine.snap_radius,
            9
        );
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_grid,
            "a pitch snaps to its grid"
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_terminals
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_junctions
        );
        assert!(
            !state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_wire_endpoints
        );
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_wire_segments
        );
        assert_eq!(
            state.design.schematic_snap,
            state.model.schematic.session.editor.snap_engine
        );
        assert_eq!(
            state
                .model
                .schematic
                .session
                .editor
                .wire_drawing
                .routing_mode,
            WireRoutingMode::FortyFiveDegree
        );
        assert_eq!(
            state
                .model
                .schematic
                .session
                .editor
                .bus_drawing
                .routing_mode,
            WireRoutingMode::FortyFiveDegree
        );
        assert_eq!(
            state.design.schematic_visibility.wire_routing,
            SchematicWireRoutingStyle::FortyFiveDegree
        );
        assert!(!state.design.grid_snap_routing.open);
    }

    /// "Orthogonal" stood for both square bends, so choosing it kept
    /// whichever the session had and vertical first could not be chosen.
    /// Each bend is its own choice and applies as chosen, under either
    /// junction policy.
    #[test]
    fn vertical_first_is_a_choice_of_its_own() {
        let mut state = DesignTestHost::default();
        assert_eq!(
            state
                .model
                .schematic
                .session
                .editor
                .wire_drawing
                .routing_mode,
            WireRoutingMode::HorizontalFirst
        );
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.wire_routing = WireRoutingMode::VerticalFirst;

        assert!(commit_grid_snap_routing(&mut state).is_ok());

        let editor = &state.model.schematic.session.editor;
        assert_eq!(
            editor.wire_drawing.routing_mode,
            WireRoutingMode::VerticalFirst
        );
        assert_eq!(
            editor.bus_drawing.routing_mode,
            WireRoutingMode::VerticalFirst
        );
        assert_eq!(
            state.design.schematic_routing_mode,
            WireRoutingMode::VerticalFirst
        );
        assert_eq!(
            routing_label(WireRoutingMode::VerticalFirst),
            "Vertical first"
        );
    }

    /// Under an orthogonal junction policy nothing maintains dots at angled
    /// crossings the policy promises not to have, so 45° and free routing
    /// are refused there with the reason, and offered under any-angle.
    #[test]
    fn angled_routing_needs_the_any_angle_junction_policy() {
        for mode in [WireRoutingMode::FortyFiveDegree, WireRoutingMode::Diagonal] {
            let mut state = DesignTestHost::default();
            assert!(open_grid_snap_routing_dialog(
                &mut state.design.grid_snap_routing,
                state.design.grid,
                &state.model,
                &mut state.workbench
            ));
            state.design.grid_snap_routing.draft.wire_routing = mode;

            let error = commit_grid_snap_routing(&mut state)
                .expect_err("an orthogonal junction policy refuses angled routing");
            assert!(error.message.contains("junction"), "{}", error.message);
            assert_eq!(
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .wire_drawing
                    .routing_mode,
                WireRoutingMode::HorizontalFirst
            );

            let mut state = DesignTestHost::default();
            state
                .model
                .schematic
                .document_mut_for_test()
                .document_policy
                .wire_junctions = crate::state::WireJunctionPolicy::AnyAngle;
            assert!(open_grid_snap_routing_dialog(
                &mut state.design.grid_snap_routing,
                state.design.grid,
                &state.model,
                &mut state.workbench
            ));
            state.design.grid_snap_routing.draft.wire_routing = mode;
            assert!(commit_grid_snap_routing(&mut state).is_ok());
            assert_eq!(
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .wire_drawing
                    .routing_mode,
                mode
            );
        }
    }

    #[test]
    fn free_snap_and_session_only_choices_do_not_dirty_document_history() {
        let mut state = DesignTestHost::default();
        // Free routing is offered only under the any-angle junction policy.
        state
            .model
            .schematic
            .document_mut_for_test()
            .document_policy
            .wire_junctions = crate::state::WireJunctionPolicy::AnyAngle;
        let topology = state.model.schematic.topology_version();
        let pitch = state.model.schematic.document().document_policy.grid_pitch;
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.grid_style = GridStyle::Off;
        state.design.grid_snap_routing.draft.snap_spacing = GridSnapSpacingChoice::Free;
        state.design.grid_snap_routing.draft.wire_routing = WireRoutingMode::Diagonal;

        assert!(commit_grid_snap_routing(&mut state).is_ok());

        assert_eq!(
            state.model.schematic.document().document_policy.grid_pitch,
            pitch
        );
        assert_eq!(state.model.schematic.topology_version(), topology);
        assert!(!state.model.schematic.can_undo());
        let snap = &state.model.schematic.session.editor.snap_engine;
        assert!(!snap.snap_to_grid, "Free snaps to no grid");
        assert!(
            snap.enabled && snap.snap_to_terminals,
            "Free keeps the object targets"
        );
        assert_eq!(
            snap.grid_size,
            pitch.canvas_grid_size(),
            "Free keeps the active document pitch ready without snapping to it"
        );
        assert_eq!(state.design.grid, GridStyle::Off);
        assert_eq!(
            state
                .model
                .schematic
                .session
                .editor
                .wire_drawing
                .routing_mode,
            WireRoutingMode::Diagonal
        );
    }

    /// Free turned every snap off, so a wire end drawn at a pin had to hit
    /// the pin's exact point to connect. Free drops the grid only: a point
    /// off the grid stays where it is, and a point near a pin lands on it.
    #[test]
    fn free_spacing_still_lands_a_wire_end_on_a_pin() {
        use crate::state::{Component, ComponentType, Point};

        let mut state = DesignTestHost::default();
        let part = Component::new(1, ComponentType::Resistor, Point::origin());
        let pin = part.terminal_positions()[0].1;
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(part);
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.snap_spacing = GridSnapSpacingChoice::Free;
        assert!(commit_grid_snap_routing(&mut state).is_ok());

        let snap = state.model.schematic.session.editor.snap_engine.clone();
        let document = state.model.schematic.document();
        let near_the_pin = Point::new(pin.x + 1, pin.y + 1);
        assert_eq!(
            snap.find_snap_target_resolved(
                near_the_pin,
                &document.components,
                &document.wires,
                &document.junctions,
                |_| None,
            )
            .snapped_position,
            pin
        );
        let off_grid = Point::new(pin.x + 1000 + 3, pin.y + 1000 + 7);
        assert_eq!(
            snap.find_snap_target_resolved(
                off_grid,
                &document.components,
                &document.wires,
                &document.junctions,
                |_| None,
            )
            .snapped_position,
            off_grid,
            "nothing near: the point is exact, not on a grid"
        );
    }

    #[test]
    fn read_only_pitch_change_rejects_the_whole_transaction_without_partial_apply() {
        let mut state = DesignTestHost::default();
        state.model.schematic.session.read_only = true;
        let original_snap = state.model.schematic.session.editor.snap_engine.clone();
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.grid_style = GridStyle::Lines;
        state.design.grid_snap_routing.draft.snap_spacing = GridSnapSpacingChoice::Mm1_25;

        let error = commit_grid_snap_routing(&mut state).expect_err("read-only pitch must fail");

        assert!(error.message.contains("read-only"));
        assert_eq!(
            error.focus_target,
            Some(GridSnapRoutingFocusTarget::SnapSpacing)
        );
        assert_eq!(state.design.grid, GridStyle::Dots);
        assert_eq!(
            state.model.schematic.session.editor.snap_engine,
            original_snap
        );
        assert_eq!(
            state.model.schematic.document().document_policy.grid_pitch,
            SchematicGridPitch::Mm2_5
        );
        assert!(state.design.grid_snap_routing.open);
        assert!(!state.model.schematic.can_undo());
    }

    #[test]
    fn late_safe_mode_activation_rejects_pitch_change_without_partial_apply() {
        let mut state = DesignTestHost::default();
        let original_snap = state.model.schematic.session.editor.snap_engine.clone();
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.grid_style = GridStyle::Lines;
        state.design.grid_snap_routing.draft.snap_spacing = GridSnapSpacingChoice::Mm1_25;

        state.model.safe_mode.activate(
            LocalSafeModeOptions {
                open_project_read_only: true,
                ..LocalSafeModeOptions::default()
            },
            String::new(),
        );

        let error =
            commit_grid_snap_routing(&mut state).expect_err("late read-only policy must win");
        assert!(error.message.contains("read-only"));
        assert_eq!(
            error.focus_target,
            Some(GridSnapRoutingFocusTarget::SnapSpacing)
        );
        assert_eq!(state.design.grid, GridStyle::Dots);
        assert_eq!(
            state.model.schematic.session.editor.snap_engine,
            original_snap
        );
        assert_eq!(
            state.model.schematic.document().document_policy.grid_pitch,
            SchematicGridPitch::Mm2_5
        );
        assert!(!state.model.schematic.can_undo());
    }

    #[test]
    fn stale_authority_rejects_every_candidate_before_any_owner_changes() {
        let mut state = DesignTestHost::default();
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.grid_style = GridStyle::Lines;
        state
            .design
            .grid_snap_routing
            .draft
            .snap_engine
            .snap_to_terminals = false;
        state.model.schematic.bump_topology_version();

        let error = commit_grid_snap_routing(&mut state).expect_err("stale authority must fail");

        assert!(error.message.contains("topology"));
        assert_eq!(state.design.grid, GridStyle::Dots);
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .snap_to_terminals
        );
        assert!(state.design.grid_snap_routing.open);
    }

    #[test]
    fn wire_gesture_started_after_open_rejects_every_candidate_without_cancelling_it() {
        let mut state = DesignTestHost::default();
        let original_snap = state.model.schematic.session.editor.snap_engine.clone();
        assert!(open_grid_snap_routing_dialog(
            &mut state.design.grid_snap_routing,
            state.design.grid,
            &state.model,
            &mut state.workbench
        ));
        state.design.grid_snap_routing.draft.grid_style = GridStyle::Lines;
        state.design.grid_snap_routing.draft.snap_spacing = GridSnapSpacingChoice::Mm1_25;
        state.model.schematic.arm_tool(Tool::Wire);
        state.model.schematic.session.editor.wire_drawing.active = true;

        let error =
            commit_grid_snap_routing(&mut state).expect_err("started wire must block stale apply");

        assert!(error.message.contains("authoring gesture"));
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Wire);
        assert_eq!(state.design.grid, GridStyle::Dots);
        assert_eq!(
            state.model.schematic.session.editor.snap_engine,
            original_snap
        );
        assert_eq!(
            state.model.schematic.document().document_policy.grid_pitch,
            SchematicGridPitch::Mm2_5
        );
        assert!(state.design.grid_snap_routing.open);
        assert!(!state.model.schematic.can_undo());
    }

    #[test]
    fn every_governed_snap_spacing_drives_find_snap_target_at_that_exact_pitch() {
        use crate::state::Point;

        for (choice, expected_size, expected_position) in [
            (GridSnapSpacingChoice::Mm2_5, 10, Point::new(10, 10)),
            (GridSnapSpacingChoice::Mm1_25, 5, Point::new(5, 5)),
            (GridSnapSpacingChoice::Mm1, 4, Point::new(8, 8)),
        ] {
            let mut state = DesignTestHost::default();
            assert!(open_grid_snap_routing_dialog(
                &mut state.design.grid_snap_routing,
                state.design.grid,
                &state.model,
                &mut state.workbench
            ));
            let draft = &mut state.design.grid_snap_routing.draft;
            draft.snap_spacing = choice;
            draft.snap_engine.snap_to_grid = true;
            draft.snap_engine.snap_to_terminals = false;
            draft.snap_engine.snap_to_junctions = false;
            draft.snap_engine.snap_to_wire_endpoints = false;
            draft.snap_engine.snap_to_wire_segments = false;

            commit_grid_snap_routing(&mut state).expect("valid pitch applies");

            assert_eq!(
                state.model.schematic.session.editor.snap_engine.grid_size,
                expected_size
            );
            let snapped = state
                .model
                .schematic
                .session
                .editor
                .snap_engine
                .find_snap_target_resolved(Point::new(6, 6), &[], &[], &[], |_| None);
            assert_eq!(
                snapped.snapped_position, expected_position,
                "{choice:?} must be the snap engine's real behavior, not display-only state"
            );
        }
    }

    /// The spacing is the grid's one switch. A pitch applied with every
    /// object target unticked still snaps to that grid and the form reopens
    /// on it; Free reopens on Free. A separate grid tick used to disagree
    /// with the spacing: unticked under 2.5 mm, the form reopened on Free.
    #[test]
    fn the_snap_spacing_reopens_as_applied_whatever_the_object_targets() {
        use crate::state::Point;
        let mut state = DesignTestHost::default();
        for choice in [GridSnapSpacingChoice::Mm1_25, GridSnapSpacingChoice::Free] {
            assert!(open_grid_snap_routing_dialog(
                &mut state.design.grid_snap_routing,
                state.design.grid,
                &state.model,
                &mut state.workbench
            ));
            let draft = &mut state.design.grid_snap_routing.draft;
            draft.snap_spacing = choice;
            draft.snap_engine.snap_to_terminals = false;
            draft.snap_engine.snap_to_junctions = false;
            draft.snap_engine.snap_to_wire_endpoints = false;
            draft.snap_engine.snap_to_wire_segments = false;

            assert!(commit_grid_snap_routing(&mut state).is_ok(), "{choice:?}");
            let free = choice == GridSnapSpacingChoice::Free;
            let snap = &state.model.schematic.session.editor.snap_engine;
            assert_eq!(snap.snap_to_grid, !free, "{choice:?} snaps to its grid");
            if !free {
                let snapped =
                    snap.find_snap_target_resolved(Point::new(6, 6), &[], &[], &[], |_| None);
                assert_eq!(snapped.snapped_position, Point::new(5, 5));
            }

            assert!(open_grid_snap_routing_dialog(
                &mut state.design.grid_snap_routing,
                state.design.grid,
                &state.model,
                &mut state.workbench
            ));
            assert_eq!(
                state.design.grid_snap_routing.draft.snap_spacing, choice,
                "the form reopens on the spacing applied"
            );
            state.design.grid_snap_routing.close();
        }
    }
}
