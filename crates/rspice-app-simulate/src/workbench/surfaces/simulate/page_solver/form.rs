//! The form: every engine option the test's plan holds, a field a row, in
//! two columns of sections.
//!
//! A typed field commits when it is let go of, by Enter or by moving away,
//! and Escape puts back what it held. A value that does not read, or that
//! its option does not take, is refused on the field: the field keeps what
//! was typed behind the failure ring and says what to change, on hover and on
//! the status line, until it is corrected, reset or let go with Escape. A
//! choice commits when it is picked. Hovering a field names the option the
//! deck writes and its default; right-clicking one offers Reset to default.

use egui::Ui;
use rspice_simulation_contract::design_variable_quantity::typed_quantity;
use rspice_ui_kit::panels::{
    panel_body, property_row_control, property_row_input_with_default, section_header,
};

use crate::quantity::StatedUnit;
use crate::simulation::dialog::{
    DampingStrategy, IntegrationMethod, MatrixSolver, SimulationCompatibility, SimulationOptions,
};
use crate::simulation::plan::OptionsDialogState;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    MenuRow, SegmentedWidth, context_menu_popup, segmented, select_panel, select_with_response,
};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};

use super::{commit_options_transaction, released};

/// A field the plan refused, with what was typed and what to change.
#[derive(Debug, Clone)]
pub(in crate::workbench::surfaces::simulate) struct Refused {
    pub(in crate::workbench::surfaces::simulate) field: Field,
    pub(in crate::workbench::surfaces::simulate) text: String,
    pub(in crate::workbench::surfaces::simulate) reason: String,
}

/// One typed field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Field {
    Reltol,
    Vntol,
    Iabstol,
    Chgtol,
    ResidualReltol,
    Gmin,
    Itl1,
    Rshunt,
    BypassReltol,
    BypassAbstol,
    MinTimestep,
    MaxTimestep,
    Itl4,
    Trtol,
    LteReltol,
    LteAbstol,
    Pivrel,
    Pivtol,
    Tnom,
    Seed,
}

/// What a field's option takes.
#[derive(Clone, Copy)]
enum Takes {
    Positive,
    NonNegative,
    AtMostOne,
    Count,
    Temperature,
    PositiveOrEmpty,
    WholeOrEmpty,
}

impl Field {
    pub(crate) const ALL: [Self; 20] = [
        Self::Reltol,
        Self::Vntol,
        Self::Iabstol,
        Self::Chgtol,
        Self::ResidualReltol,
        Self::Gmin,
        Self::Itl1,
        Self::Rshunt,
        Self::BypassReltol,
        Self::BypassAbstol,
        Self::MinTimestep,
        Self::MaxTimestep,
        Self::Itl4,
        Self::Trtol,
        Self::LteReltol,
        Self::LteAbstol,
        Self::Pivrel,
        Self::Pivtol,
        Self::Tnom,
        Self::Seed,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Reltol => "Relative tolerance",
            Self::Vntol => "Voltage tolerance",
            Self::Iabstol => "Current tolerance",
            Self::Chgtol => "Charge tolerance",
            Self::ResidualReltol => "Residual tolerance",
            Self::Gmin => "GMIN",
            Self::Itl1 => "DC iterations",
            Self::Rshunt => "Node shunt to ground",
            Self::BypassReltol => "Bypass tolerance",
            Self::BypassAbstol => "Bypass voltage",
            Self::MinTimestep => "Minimum timestep",
            Self::MaxTimestep => "Maximum timestep",
            Self::Itl4 => "Timestep iterations",
            Self::Trtol => "Truncation factor",
            Self::LteReltol => "Relative step error",
            Self::LteAbstol => "Absolute step error",
            Self::Pivrel => "Pivot threshold",
            Self::Pivtol => "Absolute pivot",
            Self::Tnom => "TNOM",
            Self::Seed => "Random seed",
        }
    }

    /// The option the deck writes the field as.
    const fn option(self) -> &'static str {
        match self {
            Self::Reltol => "reltol",
            Self::Vntol => "vntol",
            Self::Iabstol => "iabstol",
            Self::Chgtol => "chgtol",
            Self::ResidualReltol => "residual_reltol",
            Self::Gmin => "gmin",
            Self::Itl1 => "itl1",
            Self::Rshunt => "rshunt",
            Self::BypassReltol => "bypassreltol",
            Self::BypassAbstol => "bypassabstol",
            Self::MinTimestep => "timeint mintimestep",
            Self::MaxTimestep => "maxtimestep",
            Self::Itl4 => "itl4",
            Self::Trtol => "trtol",
            Self::LteReltol => "timeint reltol",
            Self::LteAbstol => "timeint abstol",
            Self::Pivrel => "pivrel",
            Self::Pivtol => "pivtol",
            Self::Tnom => "tnom",
            Self::Seed => "seed",
        }
    }

    const fn takes(self) -> Takes {
        match self {
            Self::Reltol
            | Self::Vntol
            | Self::Iabstol
            | Self::Chgtol
            | Self::ResidualReltol
            | Self::MinTimestep
            | Self::Pivtol => Takes::Positive,
            Self::Gmin | Self::BypassReltol | Self::BypassAbstol => Takes::NonNegative,
            Self::Pivrel => Takes::AtMostOne,
            Self::Itl1 | Self::Itl4 => Takes::Count,
            Self::Tnom => Takes::Temperature,
            Self::Rshunt | Self::MaxTimestep | Self::Trtol | Self::LteReltol | Self::LteAbstol => {
                Takes::PositiveOrEmpty
            }
            Self::Seed => Takes::WholeOrEmpty,
        }
    }

    /// The unit the field's value is read in; `None` for a ratio or a count.
    const fn unit(self) -> Option<&'static str> {
        match self {
            Self::Tnom => Some("\u{b0}C"),
            Self::Vntol | Self::BypassAbstol | Self::LteAbstol => Some("V"),
            Self::Iabstol => Some("A"),
            Self::Chgtol => Some("C"),
            Self::Gmin => Some("S"),
            Self::Rshunt => Some("\u{3a9}"),
            Self::MinTimestep | Self::MaxTimestep => Some("s"),
            _ => None,
        }
    }

    pub(crate) fn text(self, draft: &OptionsDialogState) -> &String {
        match self {
            Self::Reltol => &draft.reltol,
            Self::Vntol => &draft.vntol,
            Self::Iabstol => &draft.iabstol,
            Self::Chgtol => &draft.chgtol,
            Self::ResidualReltol => &draft.residual_reltol,
            Self::Gmin => &draft.gmin,
            Self::Itl1 => &draft.itl1,
            Self::Rshunt => &draft.rshunt,
            Self::BypassReltol => &draft.bypass_reltol,
            Self::BypassAbstol => &draft.bypass_abstol,
            Self::MinTimestep => &draft.min_timestep,
            Self::MaxTimestep => &draft.max_timestep,
            Self::Itl4 => &draft.itl4,
            Self::Trtol => &draft.trtol,
            Self::LteReltol => &draft.transient_lte_reltol,
            Self::LteAbstol => &draft.transient_lte_abstol,
            Self::Pivrel => &draft.pivrel,
            Self::Pivtol => &draft.pivtol,
            Self::Tnom => &draft.tnom,
            Self::Seed => &draft.statistical_seed,
        }
    }

    pub(crate) fn text_mut(self, draft: &mut OptionsDialogState) -> &mut String {
        match self {
            Self::Reltol => &mut draft.reltol,
            Self::Vntol => &mut draft.vntol,
            Self::Iabstol => &mut draft.iabstol,
            Self::Chgtol => &mut draft.chgtol,
            Self::ResidualReltol => &mut draft.residual_reltol,
            Self::Gmin => &mut draft.gmin,
            Self::Itl1 => &mut draft.itl1,
            Self::Rshunt => &mut draft.rshunt,
            Self::BypassReltol => &mut draft.bypass_reltol,
            Self::BypassAbstol => &mut draft.bypass_abstol,
            Self::MinTimestep => &mut draft.min_timestep,
            Self::MaxTimestep => &mut draft.max_timestep,
            Self::Itl4 => &mut draft.itl4,
            Self::Trtol => &mut draft.trtol,
            Self::LteReltol => &mut draft.transient_lte_reltol,
            Self::LteAbstol => &mut draft.transient_lte_abstol,
            Self::Pivrel => &mut draft.pivrel,
            Self::Pivtol => &mut draft.pivtol,
            Self::Tnom => &mut draft.tnom,
            Self::Seed => &mut draft.statistical_seed,
        }
    }

    /// What an untouched plan holds, as the field writes it: empty for an
    /// option an untouched plan does not state.
    fn default_text(self) -> String {
        self.text(&OptionsDialogState::from_options(
            &SimulationOptions::default(),
        ))
        .clone()
    }

    /// The default in words: "none" for an option an untouched plan does not
    /// state, so the engine's own applies.
    fn default_words(self) -> String {
        let text = self.default_text();
        if text.is_empty() {
            "none".to_owned()
        } else {
            text
        }
    }

    /// What an empty field shows in its value's place: what the engine does
    /// while the plan states no value, read from the engine, not a default
    /// of the page's own. A field an untouched plan states shows that value.
    /// A number carries its unit here; words have none.
    fn stand_in(self, options: &SimulationOptions) -> String {
        let unit = self
            .unit()
            .map_or_else(String::new, |unit| format!(" {unit}"));
        match self {
            // Each transient steps at up to its own step time.
            Self::MaxTimestep => "Transient step".to_owned(),
            Self::Trtol => crate::simulation::plan::option_text(options.applied_trtol()),
            Self::LteReltol => format!(
                "{} (relative tolerance)",
                crate::simulation::plan::option_text(options.reltol)
            ),
            Self::LteAbstol => format!(
                "{}{unit} (voltage tolerance)",
                crate::simulation::plan::option_text(options.vntol)
            ),
            // No resistance from the nodes to ground.
            Self::Rshunt => "None".to_owned(),
            // The statistical functions draw from the engine's fixed stream.
            Self::Seed => rspice_core::netlist::expr::DEFAULT_RANDOM_SEED.to_string(),
            _ => self.default_text() + &unit,
        }
    }

    /// The unit to print behind `text` in the field: only behind a number,
    /// so words, an empty field's hint and a number typed with its own unit
    /// take none.
    fn unit_behind(self, text: &str) -> Option<&'static str> {
        self.unit().filter(|_| text.trim().parse::<f64>().is_ok())
    }

    /// What hovering the field says: the option it writes and what applies
    /// while it is untouched.
    fn hover(self, options: &SimulationOptions) -> String {
        let unit = self
            .unit()
            .filter(|_| !self.default_text().is_empty())
            .map_or_else(String::new, |unit| format!(" {unit}"));
        let default = if self.default_text().is_empty() {
            let words = self.stand_in(&SimulationOptions {
                compatibility: options.compatibility,
                ..SimulationOptions::default()
            });
            let mut letters = words.chars();
            letters.next().map_or_else(String::new, |first| {
                first.to_lowercase().chain(letters).collect()
            })
        } else {
            self.default_words()
        };
        format!("{}, default {default}{unit}", self.option())
    }

    /// Why the field cannot take what was typed, as what to type instead.
    fn what_to_change(self, committed: &SimulationOptions) -> String {
        let default = self.default_words();
        match (self, committed.max_timestep) {
            (Self::MinTimestep, Some(max)) => {
                return format!(
                    "Type a number above 0 and below the maximum timestep, {}.",
                    crate::simulation::plan::option_text(max)
                );
            }
            (Self::MaxTimestep, _) => {
                return format!(
                    "Type a number above the minimum timestep, {}, or leave the field empty.",
                    crate::simulation::plan::option_text(committed.min_timestep)
                );
            }
            _ => {}
        }
        match self.takes() {
            Takes::Positive => format!("Type a number above 0, such as {default}."),
            Takes::NonNegative => format!("Type a number of 0 or more, such as {default}."),
            Takes::AtMostOne => format!("Type a number above 0 and at most 1, such as {default}."),
            Takes::Count => format!("Type a whole number above 0, such as {default}."),
            Takes::Temperature => {
                "Type a temperature above -273.15 \u{b0}C, such as 27.".to_owned()
            }
            Takes::PositiveOrEmpty => "Type a number above 0, or leave the field empty.".to_owned(),
            Takes::WholeOrEmpty => "Type a whole number, or leave the field empty.".to_owned(),
        }
    }

    /// Why the field takes no entry while `options` stand, if it does not.
    fn idle(self, options: &SimulationOptions) -> Option<&'static str> {
        match self {
            Self::BypassReltol | Self::BypassAbstol if !options.bypass_enabled => {
                Some("Applies only while Device bypass is On.")
            }
            _ => None,
        }
    }
}

/// One chosen field of the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Damping,
    Bypass,
    Method,
    Solver,
    Behaviour,
}

impl Choice {
    const fn label(self) -> &'static str {
        match self {
            Self::Damping => "Newton damping",
            Self::Bypass => "Device bypass",
            Self::Method => "Default method",
            Self::Solver => "Solver",
            Self::Behaviour => "Netlist dialect",
        }
    }

    const fn option(self) -> &'static str {
        match self {
            Self::Damping => "damping",
            Self::Bypass => "bypass",
            Self::Method => "method",
            Self::Solver => "solver",
            Self::Behaviour => "rspice_dialect",
        }
    }

    /// What the field offers, in the order its list shows them.
    fn offered(self, netlist_test: bool) -> Vec<String> {
        match self {
            Self::Damping => DampingStrategy::all()
                .iter()
                .map(|strategy| strategy.display_name().to_owned())
                .collect(),
            Self::Bypass => vec!["Off".to_owned(), "On".to_owned()],
            Self::Method => IntegrationMethod::all()
                .iter()
                .map(|method| method.display_name().to_owned())
                .collect(),
            Self::Solver => MatrixSolver::all()
                .iter()
                .map(|solver| solver.display_name().to_owned())
                .collect(),
            Self::Behaviour => SimulationCompatibility::offered(netlist_test)
                .iter()
                .map(|policy| policy.label(netlist_test).to_owned())
                .collect(),
        }
    }

    /// What `options` hold, as the field shows it.
    fn shown(self, options: &SimulationOptions, netlist_test: bool) -> String {
        match self {
            Self::Damping => options.damping.display_name().to_owned(),
            Self::Bypass => if options.bypass_enabled { "On" } else { "Off" }.to_owned(),
            Self::Method => options.method.display_name().to_owned(),
            Self::Solver => options.solver.display_name().to_owned(),
            Self::Behaviour => options.compatibility.label(netlist_test).to_owned(),
        }
    }

    /// `options` with the field's `index`th offer chosen.
    fn chose(self, options: &mut SimulationOptions, index: usize, netlist_test: bool) {
        match self {
            Self::Damping => {
                if let Some(strategy) = DampingStrategy::all().get(index) {
                    options.damping = *strategy;
                }
            }
            Self::Bypass => options.bypass_enabled = index == 1,
            Self::Method => {
                if let Some(method) = IntegrationMethod::all().get(index) {
                    options.method = *method;
                }
            }
            Self::Solver => {
                if let Some(solver) = MatrixSolver::all().get(index) {
                    options.solver = *solver;
                }
            }
            Self::Behaviour => {
                if let Some(policy) = SimulationCompatibility::offered(netlist_test).get(index) {
                    options.compatibility = *policy;
                }
            }
        }
    }

    /// `options` with the field at its default.
    fn reset(self, options: &mut SimulationOptions) {
        let default = SimulationOptions::default();
        match self {
            Self::Damping => options.damping = default.damping,
            Self::Bypass => options.bypass_enabled = default.bypass_enabled,
            Self::Method => options.method = default.method,
            Self::Solver => options.solver = default.solver,
            Self::Behaviour => options.compatibility = default.compatibility,
        }
    }

    fn hover(self, netlist_test: bool) -> String {
        if matches!(self, Self::Behaviour) {
            return "How to read the root netlist. Libraries can declare their own dialect. LTspice and QSPICE support covers selected expressions and source defaults.".to_owned();
        }
        format!(
            "{}, default {}",
            self.option(),
            self.shown(&SimulationOptions::default(), netlist_test)
        )
    }
}

/// The continuation methods Homotopy runs, in the order the solve tries
/// them, with the word the field's summary uses for each.
const HOMOTOPY: [(&str, &str); 4] = [
    ("GMIN stepping", "GMIN"),
    ("Source stepping", "source"),
    ("Pseudo-transient", "pseudo-transient"),
    ("Arc length", "arc length"),
];

fn homotopy(options: &SimulationOptions) -> [bool; 4] {
    [
        options.gmin_stepping,
        options.source_stepping,
        options.pseudo_transient,
        options.arc_length,
    ]
}

fn set_homotopy(options: &mut SimulationOptions, methods: [bool; 4]) {
    let [gmin, source, pseudo_transient, arc_length] = methods;
    options.gmin_stepping = gmin;
    options.source_stepping = source;
    options.pseudo_transient = pseudo_transient;
    options.arc_length = arc_length;
}

/// The methods `on` names: All, None, or the ones run, in order.
fn homotopy_words(on: [bool; 4]) -> String {
    if on.iter().all(|on| *on) {
        return "All".to_owned();
    }
    let words = HOMOTOPY
        .iter()
        .zip(on)
        .filter(|(_, on)| *on)
        .map(|((_, word), _)| *word)
        .collect::<Vec<_>>()
        .join(", ");
    let mut characters = words.chars();
    characters.next().map_or_else(
        || "None".to_owned(),
        |first| first.to_uppercase().chain(characters).collect(),
    )
}

/// The engine's named presets, in the order it offers them.
fn preset_names() -> Vec<&'static str> {
    SimulationOptions::PRESETS
        .iter()
        .map(|(name, _)| *name)
        .collect()
}

/// Apply the engine's preset at `index`: it decides the tolerances, the
/// iteration limits and the convergence aids, and keeps the temperatures,
/// seed, step limits and startup rows. Returns whether the plan changed.
pub(crate) fn apply_preset(cx: &mut Cx<'_, SimulateFeature>, index: usize) -> bool {
    let Some((_, build)) = SimulationOptions::PRESETS.get(index) else {
        return false;
    };
    let options = cx.model.sim_setup.options.with_preset(*build);
    commit_options(cx, &options, "Preset")
}

/// Make `options` the plan's, or say why the plan did not take them, naming
/// the field `label`. Returns whether the plan changed.
fn commit_options(
    cx: &mut Cx<'_, SimulateFeature>,
    options: &SimulationOptions,
    label: &str,
) -> bool {
    match commit_options_transaction(cx, options) {
        Ok(changed) => {
            cx.model.sim_setup.session.options_draft =
                OptionsDialogState::from_options(&cx.model.sim_setup.options);
            changed
        }
        Err(error) => {
            record_plan_refusal(cx, format!("{label} was not changed. {error}"));
            false
        }
    }
}

/// Commit `text` as `field`'s value over the plan's options, or refuse it on
/// the field with what to change. Returns whether the plan changed.
pub(crate) fn commit_field(
    cx: &mut Cx<'_, SimulateFeature>,
    field: Field,
    text: &str,
) -> Result<bool, String> {
    let committed = cx.model.sim_setup.options.clone();
    let mut draft = OptionsDialogState::from_options(&committed);
    // The text the field already holds, or takes back as its default, is the
    // plan's own.
    let read = if text == field.text(&draft) || text == field.default_text() {
        Ok(text.to_owned())
    } else {
        typed_quantity(
            text,
            StatedUnit::of(field.unit().unwrap_or_default()),
            cx.model.preferences.quantity_presentation_policy(),
            cx.wb.number_locale,
        )
    };
    let outcome = read.and_then(|read| {
        *field.text_mut(&mut draft) = read;
        match draft
            .to_options()
            .ok()
            .filter(|options| options.validate().is_ok())
        {
            Some(options) => commit_options_transaction(cx, &options),
            None => Err(field.what_to_change(&committed)),
        }
    });
    cx.model.sim_setup.session.options_draft =
        OptionsDialogState::from_options(&cx.model.sim_setup.options);
    match outcome {
        Ok(changed) => {
            cx.state.options.refused = None;
            Ok(changed)
        }
        Err(reason) => {
            cx.state.options.refused = Some(Refused {
                field,
                text: text.to_owned(),
                reason: reason.clone(),
            });
            record_plan_refusal(cx, format!("{} was not changed. {reason}", field.label()));
            Err(reason)
        }
    }
}

/// Put `field` back to its default, as one step of Undo.
pub(crate) fn reset_field(cx: &mut Cx<'_, SimulateFeature>, field: Field) {
    let _ = commit_field(cx, field, &field.default_text());
}

/// Let go of what `field` holds unsaid: the committed value comes back.
fn let_go(cx: &mut Cx<'_, SimulateFeature>, field: Field) {
    if cx
        .state
        .options
        .refused
        .as_ref()
        .is_some_and(|refused| refused.field == field)
    {
        cx.state.options.refused = None;
    }
    let committed = OptionsDialogState::from_options(&cx.model.sim_setup.options);
    field
        .text(&committed)
        .clone_into(field.text_mut(&mut cx.model.sim_setup.session.options_draft));
}

/// Commit the field typed into and not yet let go of, before a command that
/// reads the plan's options. A field the plan refuses, now or before, keeps
/// its text and is named in the error.
pub(crate) fn commit_open_field(cx: &mut Cx<'_, SimulateFeature>) -> Result<(), String> {
    if let Some(refused) = &cx.state.options.refused {
        return Err(format!(
            "{} was not changed. {}",
            refused.field.label(),
            refused.reason
        ));
    }
    let committed = OptionsDialogState::from_options(&cx.model.sim_setup.options);
    let typed = Field::ALL.into_iter().find_map(|field| {
        let text = field.text(&cx.model.sim_setup.session.options_draft);
        (text.trim() != field.text(&committed)).then(|| (field, text.clone()))
    });
    match typed {
        Some((field, text)) => commit_field(cx, field, &text)
            .map(|_| ())
            .map_err(|reason| format!("{} was not changed. {reason}", field.label())),
        None => Ok(()),
    }
}

/// A row of the form.
#[derive(Clone, Copy)]
enum Row {
    Preset,
    Homotopy,
    Typed(Field),
    Chosen(Choice),
}

type Section = (&'static str, &'static [Row]);

const LEFT: [Section; 2] = [
    (
        "Tolerances",
        &[
            Row::Preset,
            Row::Typed(Field::Reltol),
            Row::Typed(Field::Vntol),
            Row::Typed(Field::Iabstol),
            Row::Typed(Field::Chgtol),
            Row::Typed(Field::ResidualReltol),
        ],
    ),
    (
        "Convergence aids",
        &[
            Row::Homotopy,
            Row::Typed(Field::Gmin),
            Row::Chosen(Choice::Damping),
            Row::Typed(Field::Itl1),
            Row::Typed(Field::Rshunt),
            Row::Chosen(Choice::Bypass),
            Row::Typed(Field::BypassReltol),
            Row::Typed(Field::BypassAbstol),
        ],
    ),
];

const RIGHT: [Section; 3] = [
    (
        "Time integration",
        &[
            Row::Chosen(Choice::Method),
            Row::Typed(Field::MinTimestep),
            Row::Typed(Field::MaxTimestep),
            Row::Typed(Field::Itl4),
            Row::Typed(Field::Trtol),
            Row::Typed(Field::LteReltol),
            Row::Typed(Field::LteAbstol),
        ],
    ),
    (
        "Matrix",
        &[
            Row::Chosen(Choice::Solver),
            Row::Typed(Field::Pivrel),
            Row::Typed(Field::Pivtol),
        ],
    ),
    (
        "Temperature and netlist",
        &[
            Row::Typed(Field::Tnom),
            Row::Chosen(Choice::Behaviour),
            Row::Typed(Field::Seed),
        ],
    ),
];

/// One column of the form: the left one's sections, or the right one's.
pub(super) fn column(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, right: bool) {
    let sections: &[Section] = if right { &RIGHT } else { &LEFT };
    panel_body(ui, |ui| {
        for (title, rows) in sections {
            section_header(ui, title, None);
            for row in *rows {
                match *row {
                    Row::Preset => preset_row(ui, cx),
                    Row::Homotopy => homotopy_row(ui, cx),
                    Row::Typed(field) => {
                        ui.push_id(field.option(), |ui| typed_row(ui, cx, field))
                            .inner
                    }
                    Row::Chosen(choice) => chosen_row(ui, cx, choice),
                }
            }
        }
    });
}

fn preset_row(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let names = preset_names();
    // A field edited away from every preset leaves no segment filled.
    let mut chosen = cx
        .model
        .sim_setup
        .options
        .preset_name()
        .and_then(|name| names.iter().position(|offered| *offered == name))
        .unwrap_or(usize::MAX);
    let picked = property_row_control(ui, "Preset", |ui| {
        segmented(
            ui,
            "simulation.options.preset",
            &names,
            &mut chosen,
            SegmentedWidth::Fitted,
        )
    });
    if picked {
        apply_preset(cx, chosen);
    }
}

fn homotopy_row(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>) {
    let on = homotopy(&cx.model.sim_setup.options);
    let shown = homotopy_words(on);
    let mut toggled = None;
    let response = property_row_control(ui, "Homotopy", |ui| {
        let span = ui.max_rect().x_range();
        let width = ui.available_width();
        select_panel(
            ui,
            "simulation.options.homotopy",
            "Homotopy",
            &shown,
            width,
            move |_| span,
            |ui, _| {
                for (index, (name, _)) in HOMOTOPY.iter().enumerate() {
                    if MenuRow::check(name, on[index])
                        .stays_open()
                        .show(ui)
                        .clicked()
                    {
                        toggled = Some(index);
                    }
                }
            },
        )
        .0
    });
    let default = homotopy(&SimulationOptions::default());
    let response = response.on_hover_text(format!(
        "gminstepping, sourcestepping, pseudotransient and arclength, default {}",
        homotopy_words(default)
    ));
    let reset = reset_menu(&response);
    let methods = match (toggled, reset) {
        (Some(index), _) => {
            let mut methods = on;
            methods[index] = !methods[index];
            Some(methods)
        }
        (None, true) => Some(default),
        (None, false) => None,
    };
    if let Some(methods) = methods {
        let mut options = cx.model.sim_setup.options.clone();
        set_homotopy(&mut options, methods);
        commit_options(cx, &options, "Homotopy");
    }
}

fn chosen_row(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, choice: Choice) {
    let netlist_test = cx.model.runs_its_deck();
    let offered = choice.offered(netlist_test);
    let shown = choice.shown(&cx.model.sim_setup.options, netlist_test);
    let output = property_row_control(ui, choice.label(), |ui| {
        let width = ui.available_width();
        select_with_response(
            ui,
            &format!("simulation.options.{}", choice.option()),
            choice.label(),
            &shown,
            &offered,
            width,
        )
    });
    let response = output.response.on_hover_text(choice.hover(netlist_test));
    let reset = reset_menu(&response);
    let mut options = cx.model.sim_setup.options.clone();
    match (output.picked, reset) {
        (Some(index), _) => choice.chose(&mut options, index, netlist_test),
        (None, true) => choice.reset(&mut options),
        (None, false) => return,
    }
    commit_options(cx, &options, choice.label());
}

fn typed_row(ui: &mut Ui, cx: &mut Cx<'_, SimulateFeature>, field: Field) {
    let idle = field.idle(&cx.model.sim_setup.options);
    let default = field.stand_in(&cx.model.sim_setup.options);
    let hover = field.hover(&cx.model.sim_setup.options);
    let page = &mut cx.state.options;
    let reason = page
        .refused
        .as_ref()
        .filter(|refused| refused.field == field)
        .map(|refused| refused.reason.clone());
    let text = match &mut page.refused {
        Some(refused) if refused.field == field => &mut refused.text,
        _ => field.text_mut(&mut cx.model.sim_setup.session.options_draft),
    };
    let response = ui
        .add_enabled_ui(idle.is_none(), |ui| {
            property_row_input_with_default(ui, field.label(), text, &default, reason.is_some())
        })
        .inner;
    if let Some(unit) = field.unit_behind(text) {
        paint_unit(ui, &response, text, unit);
    }
    let escaped = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Escape));
    let typed = text.clone();
    let response = match (idle, &reason) {
        (Some(idle), _) => response.on_disabled_hover_text(format!("{idle}\n{hover}")),
        (None, Some(reason)) => response.on_hover_text(format!("{reason}\n{hover}")),
        (None, None) => response.on_hover_text(hover),
    };
    let reset = idle.is_none() && reset_menu(&response);
    if escaped {
        let_go(cx, field);
    } else if released(&response) {
        let _ = commit_field(cx, field, &typed);
    }
    if reset {
        reset_field(cx, field);
    }
}

/// The unit after the number `shown`, muted, as a reading prints it.
fn paint_unit(ui: &Ui, response: &egui::Response, shown: &str, unit: &str) {
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter();
    let value = painter.layout_no_wrap(shown.to_owned(), theme::field_mono(), t.color.text);
    let space = painter
        .layout_no_wrap(" ".to_owned(), theme::field_mono(), t.color.text)
        .size()
        .x;
    let unit = painter.layout_no_wrap(
        unit.to_owned(),
        theme::sans(theme::field_mono().size, FontWeight::Regular),
        t.color.text_faint,
    );
    let left = response.rect.left() + tokens::FIELD_TEXT_INSET + value.size().x + space;
    painter.with_clip_rect(response.rect).galley(
        egui::pos2(left, response.rect.center().y - unit.size().y * 0.5),
        unit,
        t.color.text_faint,
    );
}

/// The field's right-click menu: Reset to default. Whether it was chosen.
fn reset_menu(response: &egui::Response) -> bool {
    let mut reset = false;
    context_menu_popup(response).show(|ui| {
        if ui.button("Reset to default").clicked() {
            reset = true;
        }
    });
    reset
}

#[cfg(test)]
mod tests {
    use super::{Choice, Field, SimulationCompatibility, SimulationOptions};

    /// An empty field says what the engine does while the plan states no
    /// value: a transient steps at up to its own step, the truncation factor
    /// is the compatibility's, the step error is bounded by the voltage
    /// tolerances, no node is shunted, and the statistical functions draw
    /// from the engine's fixed stream. A number there carries its unit, and
    /// the field prints one of its own only behind a number typed in it.
    #[test]
    fn an_empty_field_says_what_applies() {
        let options = SimulationOptions {
            reltol: 2e-3,
            vntol: 5e-6,
            ..SimulationOptions::default()
        };
        let shown = [
            Field::MaxTimestep,
            Field::Trtol,
            Field::LteReltol,
            Field::LteAbstol,
            Field::Rshunt,
            Field::Seed,
        ]
        .map(|field| field.stand_in(&options));
        assert_eq!(
            shown,
            [
                "Transient step",
                "2",
                "2e-3 (relative tolerance)",
                "5e-6 V (voltage tolerance)",
                "None",
                "1",
            ]
        );
        for compatibility in SimulationCompatibility::ALL {
            let selected = SimulationOptions {
                compatibility,
                ..options.clone()
            };
            for field in [
                Field::Trtol,
                Field::LteReltol,
                Field::LteAbstol,
                Field::Itl4,
            ] {
                assert_eq!(field.stand_in(&selected), field.stand_in(&options));
                assert_eq!(field.idle(&selected), None);
            }
        }
        assert_eq!(
            Field::Reltol.stand_in(&options),
            "1e-3",
            "a stated field shows its default"
        );
        assert_eq!(Field::Gmin.stand_in(&options), "1e-12 S");
        assert_eq!(Field::Gmin.unit_behind("2e-12"), Some("S"));
        for text in ["", "2 pS", "none"] {
            assert_eq!(Field::Gmin.unit_behind(text), None, "{text}");
        }
    }

    /// Behaviour offers "As the netlist says" only on a netlist test, whose
    /// deck may state a policy of its own; a test drawn from a schematic has
    /// none and starts with RSpice.
    #[test]
    fn as_the_netlist_says_is_offered_only_on_a_netlist_test() {
        assert_eq!(
            Choice::Behaviour.offered(false),
            [
                "RSpice",
                "ngspice",
                "Xyce",
                "LTspice (partial)",
                "QSPICE (partial)"
            ]
        );
        let netlist = Choice::Behaviour.offered(true);
        assert!(
            netlist.iter().any(|label| label == "As the netlist says"),
            "{netlist:?}"
        );
    }
}
