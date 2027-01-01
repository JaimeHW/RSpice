//! The DC sweep form: what it steps, its fields, and what a retrace does to
//! them.
//!
//! What a sweep steps is a kind and a name, and the deck carries only the
//! name: `.dc TEMP …`, `.dc rload …`, `.dc R1:R …`, `.dc V1 …`. So the kind
//! is not stored. It is read back from the name the way the engine reads it,
//! and the row under it offers that kind's names from the design.
//!
//! Split out because this one analysis carries two settings that exclude each
//! other. The exclusion is the reason: a
//! nested sweep is a family of curves over two sources, a retrace is one source
//! travelled twice, and "retrace a nested sweep" does not name an analysis —
//! there is no answer to which axis rewinds, or whether the outer source
//! rewinds between branches. Neither control is offered while the other is on,
//! so the pair can never be configured and then refused at preflight.

use egui::Ui;

use crate::quantity::StatedUnit;
use crate::workbench::app_state::DcSetup;
use crate::workbench::app_state::design_names::DesignNames;
use rspice_app_workbench::workbench::state::schematic_pick::PickKind;
use rspice_simulation_contract::design_names::DesignNameKind;

use crate::workbench::surfaces::simulate::drafts;

use super::{
    FormNames, NameRow, QuantityPresentationPolicy, UiNumberLocale, choice_row, field_cell,
    input_row, name_input_row, offered_name_row, quantity_input_row, refusal_line, switch_row,
};

/// The design's names a DC sweep can step, which its name row offers.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DcSweepNames<'a> {
    /// The design's independent voltage and current sources.
    pub sources: &'a [String],
    /// The test's design variables.
    pub variables: &'a [String],
    /// The design's resistors, capacitors and inductors, each spelled as the
    /// parameter a sweep of it steps: `R1:R`.
    pub devices: &'a [String],
    /// The models the design's parts are bound to, by card name.
    pub models: &'a [String],
}

/// What a DC sweep steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SweepKind {
    Source,
    Temperature,
    Variable,
    Device,
    /// A parameter of a model card, which moves every part bound to it.
    Model,
}

impl SweepKind {
    /// What the first sweep can step, in the Sweep row's order.
    const ALL: [Self; 5] = [
        Self::Source,
        Self::Temperature,
        Self::Variable,
        Self::Device,
        Self::Model,
    ];
    /// What a nested sweep can step: its outer loop sets a source or the
    /// temperature between curves, and nothing else.
    const OUTER: [Self; 2] = [Self::Source, Self::Temperature];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Temperature => "Temperature",
            Self::Variable => "Design variable",
            Self::Device => "Device parameter",
            Self::Model => "Model parameter",
        }
    }

    /// The row under the Sweep row: its label, and the name it shows faint
    /// while empty. A temperature has no name to pick.
    const fn name_row(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Source => Some(("Source", "V1")),
            Self::Temperature => None,
            Self::Variable => Some(("Variable", "name")),
            Self::Device => Some(("Parameter", "R1:R")),
            // Two rows of its own: the model, then its parameter.
            Self::Model => None,
        }
    }

    /// What a pick on the schematic names for this kind, when it names
    /// anything: a design variable is not drawn.
    const fn pick(self) -> Option<PickKind> {
        match self {
            Self::Source => Some(PickKind::Source),
            Self::Device => Some(PickKind::Instance),
            Self::Temperature | Self::Variable | Self::Model => None,
        }
    }

    fn offered<'a>(self, names: &DcSweepNames<'a>) -> &'a [String] {
        match self {
            Self::Source => names.sources,
            Self::Temperature => &[],
            Self::Variable => names.variables,
            Self::Device => names.devices,
            Self::Model => names.models,
        }
    }
}

impl SweepKind {
    /// What the name row lists, said of a design that has none.
    const fn plural(self) -> &'static str {
        match self {
            Self::Source => "sources",
            Self::Temperature => "temperatures",
            Self::Variable => "design variables",
            Self::Device => "resistors, capacitors or inductors",
            Self::Model => "models",
        }
    }
}

/// The parts at the top of the design a DC sweep can step, each spelled as
/// the parameter the engine steps when a sweep names the part: `R1:R`.
fn sweepable_devices(parts: &[String]) -> Vec<String> {
    parts
        .iter()
        .filter(|part| !part.contains('.'))
        .filter_map(|part| {
            let parameter = match part.chars().next()?.to_ascii_uppercase() {
                'R' => "R",
                'C' => "C",
                'L' => "L",
                _ => return None,
            };
            Some(format!("{part}:{parameter}"))
        })
        .collect()
}

/// How the engine spells a temperature sweep.
const TEMPERATURE: &str = "TEMP";

/// The spacings a DC sweep steps by, in the order of its mode.
const SPACINGS: [&str; 4] = ["Linear", "List", "Per decade", "Per octave"];

/// What `source` steps, read as the engine reads a `.dc` name: the
/// temperature first, then a design variable, then a device parameter, then
/// a source. A name the design does not hold, and an empty one, step what
/// was last chosen in the Sweep row (`chosen`), or a source.
pub(super) fn kind_of(
    source: &str,
    names: &DcSweepNames<'_>,
    chosen: Option<SweepKind>,
) -> SweepKind {
    let name = source.trim();
    let holds = |list: &[String]| {
        !name.is_empty() && list.iter().any(|held| held.eq_ignore_ascii_case(name))
    };
    let device = |spelling: &String| {
        spelling
            .split_once(':')
            .map_or(spelling.as_str(), |(device, _)| device)
            .eq_ignore_ascii_case(name)
    };
    if name.eq_ignore_ascii_case(TEMPERATURE) || name.eq_ignore_ascii_case("TEMPER") {
        SweepKind::Temperature
    } else if holds(names.variables) {
        SweepKind::Variable
    } else if let Some((model, _)) = name.split_once(':')
        && (names
            .models
            .iter()
            .any(|held| held.eq_ignore_ascii_case(model.trim()))
            || chosen == Some(SweepKind::Model))
    {
        SweepKind::Model
    } else if name.contains([':', '@']) || (!name.is_empty() && names.devices.iter().any(device)) {
        SweepKind::Device
    } else if holds(names.sources) {
        SweepKind::Source
    } else {
        chosen.unwrap_or(SweepKind::Source)
    }
}

/// The Sweep row and the name row under it, for the axis `suffix` names
/// ("" for the first, " 2" for the nested one), offering `kinds`. A kind
/// chosen there empties the name, or for a temperature writes the engine's
/// spelling of it. Returns what the axis steps now, and whether the Sweep
/// row changed it.
fn stepped_rows(
    ui: &mut Ui,
    kinds: &[SweepKind],
    suffix: &str,
    source: &mut String,
    names: &DcSweepNames<'_>,
    form: FormNames<'_>,
) -> (SweepKind, bool) {
    let memory = ui.id().with(("dc-sweep-kind", suffix));
    let chosen = ui.data(|data| data.get_temp::<SweepKind>(memory));
    let current = Some(kind_of(source, names, chosen))
        .filter(|kind| kinds.contains(kind))
        .unwrap_or(SweepKind::Source);
    let labels = kinds.iter().map(|kind| kind.label()).collect::<Vec<_>>();
    let mut index = kinds.iter().position(|kind| *kind == current).unwrap_or(0);
    let mut kind = current;
    if choice_row(ui, &format!("Sweep{suffix}"), &labels, &mut index)
        && let Some(picked) = kinds.get(index).copied()
        && picked != current
    {
        ui.data_mut(|data| data.insert_temp(memory, picked));
        *source = if picked == SweepKind::Temperature {
            TEMPERATURE.to_owned()
        } else {
            String::new()
        };
        kind = picked;
    }
    // An empty name is refused at whichever row takes it.
    let name_row = match kind {
        SweepKind::Model => Some("Model"),
        _ => kind.name_row().map(|(row, _)| row),
    };
    if let Some(row) = name_row {
        crate::workbench::surfaces::simulate::drafts::stand_for(
            ui,
            &format!("{row}{suffix}"),
            &format!("Source{suffix}"),
        );
    }
    if let Some((row, _)) = kind.name_row() {
        let offered = kind.offered(names);
        let before = source.clone();
        offered_name_row(
            ui,
            &format!("{row}{suffix}"),
            None,
            source,
            NameRow {
                offered,
                list: false,
                // A section switched off says nothing about its names.
                stale: ui
                    .is_enabled()
                    .then(|| form.stale(DesignNameKind::Swept, false, &before))
                    .flatten(),
                pick: kind.pick(),
                repeat: false,
                empty: format!("The design has no {}", kind.plural()),
                notes: &[],
            },
            ui.is_enabled(),
        );
        // A part picked on the schematic steps the parameter a sweep of it
        // steps: `R1` becomes `R1:R`.
        if *source != before && kind == SweepKind::Device && !source.contains(':') {
            let prefix = format!("{}:", source.trim());
            if let Some(spelled) = offered.iter().find(|device| {
                device
                    .to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            }) {
                source.clone_from(spelled);
            }
        }
    }
    if kind == SweepKind::Model {
        model_rows(ui, suffix, source, names.models, form.names);
    }
    // What a sweep steps is refused as its source, whatever its row calls it.
    if let Some(reason) = drafts::take_field_refusal(ui, &format!("Source{suffix}")) {
        refusal_line(ui, &drafts::capitalised(&reason));
    }
    (kind, kind != current)
}

/// The rows of a model-parameter sweep: the model, offered from the models
/// the design's parts are bound to, then one of its card's parameters, each
/// listed with the value the card runs it at: those the card states, then
/// those it leaves at the engine's defaults, which a sweep moves as well. The
/// deck writes the pair as one name, `NM:VTO`, and the engine refuses a
/// parameter the model does not have by name before the sweep.
fn model_rows(
    ui: &mut Ui,
    suffix: &str,
    source: &mut String,
    models: &[String],
    design: &DesignNames,
) {
    let (mut model, mut parameter) = source.split_once(':').map_or_else(
        || (source.trim().to_owned(), String::new()),
        |(model, parameter)| (model.trim().to_owned(), parameter.trim().to_owned()),
    );
    let enabled = ui.is_enabled();
    // A section switched off says nothing about its names.
    let stale = enabled.then(|| design.stale_model(&model)).flatten();
    offered_name_row(
        ui,
        &format!("Model{suffix}"),
        None,
        &mut model,
        NameRow {
            offered: models,
            list: false,
            stale,
            pick: None,
            repeat: false,
            empty: "The design binds no models".to_owned(),
            notes: &[],
        },
        enabled,
    );
    let card = design.model_parameters(&model);
    let (offered, notes): (Vec<String>, Vec<String>) = card
        .unwrap_or_default()
        .iter()
        .map(|held| {
            let note = if held.defaulted {
                format!("{}, default", held.value)
            } else {
                held.value.clone()
            };
            (held.name.clone(), note)
        })
        .unzip();
    let empty = if model.trim().is_empty() {
        "Name the model first".to_owned()
    } else if card.is_none() {
        format!("No library holds the card of {}", model.trim())
    } else {
        format!("The card of {} has no parameters", model.trim())
    };
    let stale = enabled
        .then(|| design.stale_model_parameter(&model, &parameter))
        .flatten();
    offered_name_row(
        ui,
        &format!("Parameter{suffix}"),
        None,
        &mut parameter,
        NameRow {
            offered: &offered,
            list: false,
            stale,
            pick: None,
            repeat: false,
            empty,
            notes: &notes,
        },
        enabled,
    );
    let spelled = if model.trim().is_empty() && parameter.trim().is_empty() {
        String::new()
    } else {
        format!("{}:{}", model.trim(), parameter.trim())
    };
    if spelled != *source {
        *source = spelled;
    }
}

/// The rows of one axis's values, for `mode`'s spacing: a list, or a start,
/// a stop and a step or a count per decade or octave.
fn value_rows(
    ui: &mut Ui,
    suffix: &str,
    setup: &mut DcAxis<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    if setup.mode == 1 {
        name_input_row(ui, &format!("Values{suffix}"), setup.values);
        return;
    }
    let level = |ui: &mut Ui, name: &str, value: &mut String, unit: StatedUnit<'static>| {
        let label = format!("{name}{suffix}");
        if setup.temperature {
            quantity_input_row(ui, &label, value, unit, policy, locale);
        } else {
            input_row(ui, &label, value);
        }
    };
    level(ui, "Start", setup.start, StatedUnit::of("\u{00b0}C"));
    level(ui, "Stop", setup.stop, StatedUnit::of("\u{00b0}C"));
    let per = match setup.mode {
        0 => {
            let step = StatedUnit::difference_in("\u{00b0}C");
            level(ui, "Step", setup.step, step);
            return;
        }
        2 => "decade",
        _ => "octave",
    };
    input_row(ui, &format!("Points per {per}{suffix}"), setup.points);
}

/// One axis of a DC sweep, borrowed from its setup.
struct DcAxis<'a> {
    temperature: bool,
    mode: usize,
    values: &'a mut String,
    start: &'a mut String,
    stop: &'a mut String,
    step: &'a mut String,
    points: &'a mut String,
}

/// Render the DC sweep fields, offering the design's names to pick what it
/// steps.
pub(super) fn fields(
    ui: &mut Ui,
    setup: &mut DcSetup,
    form: FormNames<'_>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) {
    let devices = sweepable_devices(form.names.offered(DesignNameKind::Instance));
    let names = DcSweepNames {
        sources: form.names.offered(DesignNameKind::Source),
        variables: form.variables,
        devices: &devices,
        models: form.names.models(),
    };
    let (kind, changed) = stepped_rows(ui, &SweepKind::ALL, "", &mut setup.source, &names, form);
    if changed && kind != SweepKind::Source {
        // A retrace continues one source's solve, and is refused over
        // anything else.
        setup.hysteresis = false;
    }
    choice_row(ui, "Spacing", &SPACINGS, &mut setup.mode);
    value_rows(
        ui,
        "",
        &mut DcAxis {
            temperature: kind == SweepKind::Temperature,
            mode: setup.mode,
            values: &mut setup.values,
            start: &mut setup.start,
            stop: &mut setup.stop,
            step: &mut setup.step,
            points: &mut setup.points,
        },
        policy,
        locale,
    );
    // Offered wherever the engine retraces, which is over a source: it steps
    // a temperature, a variable or a device parameter by re-solving every
    // point from cold, so a retrace there is refused. Over those the row says
    // so in place of a switch, unless a retrace is on and has to be turned
    // off where the refusal points.
    if kind == SweepKind::Source || setup.hysteresis {
        ui.add_enabled_ui(!setup.nested, |ui| {
            super::hinted_switch_row(ui, "Bidirectional", &mut setup.hysteresis, RETRACE);
        });
    } else {
        let faint = crate::ui::tokens::Tokens::get(ui.ctx()).color.text_faint;
        field_cell(ui, "Bidirectional", Some(RETRACE), |ui| {
            ui.label(
                egui::RichText::new(NO_RETRACE)
                    .font(crate::ui::theme::sans(
                        crate::ui::tokens::FS_0,
                        crate::ui::theme::FontWeight::Regular,
                    ))
                    .color(faint),
            );
        });
    }
    ui.add_enabled_ui(!setup.hysteresis, |ui| {
        switch_row(ui, "Nested sweep", &mut setup.nested);
    });
    ui.add_enabled_ui(setup.nested, |ui| {
        let (kind, _) = stepped_rows(
            ui,
            &SweepKind::OUTER,
            " 2",
            &mut setup.source2,
            &names,
            form,
        );
        choice_row(ui, "Spacing 2", &SPACINGS, &mut setup.mode2);
        value_rows(
            ui,
            " 2",
            &mut DcAxis {
                temperature: kind == SweepKind::Temperature,
                mode: setup.mode2,
                values: &mut setup.values2,
                start: &mut setup.start2,
                stop: &mut setup.stop2,
                step: &mut setup.step2,
                points: &mut setup.points2,
            },
            policy,
            locale,
        );
    });
}

/// What the Bidirectional row says over a sweep the engine does not retrace.
const NO_RETRACE: &str = "Only over a source";

/// What a retrace does, on the Bidirectional switch's hover.
///
/// The retracing sentence is specific on purpose. A reverse branch is not a
/// second run: it continues from the state the forward branch ended in, which
/// is the only way the two branches can disagree and therefore the only reason
/// to ask for one. It also says where the answer appears — two named traces
/// over the same source values — because the direction cannot be read off the
/// axis, which both branches share.
///
/// And it says which sweep sources continue that way, because only some do.
/// `DcSweepConfig::validate` refuses a retrace over anything but an
/// independent voltage or current source: the engine dispatches `TEMP`, a
/// `.param` and a device parameter by cloning the netlist and re-solving from
/// cold at every point, so those branches are bit-identical and the retrace is
/// a second run of the same numbers under two trace names.
const RETRACE: &str = "Sweeps the source up and then back down in one continued solve, carrying \
     the forward branch's final state into the reverse branch. Each signal is reported as two \
     traces, [forward] and [reverse], over the same source values. Only an independent V or I \
     source carries state that way, so a retrace over a temperature, a parameter or a device \
     parameter is refused rather than run as two identical branches.";

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    use crate::workbench::app_state::design_names::DesignNames;

    /// One thing the reader does to the form.
    #[derive(Clone, Copy)]
    enum Step<'a> {
        /// Press the control that announces this label.
        Press(&'a str),
        /// Put the keyboard in the field that announces this label.
        Focus(&'a str),
        /// Type into the field that has the keyboard.
        Type(&'a str),
        Key(egui::Key),
    }
    use Step::{Focus, Key, Press, Type};

    /// A design holding `sources` and `parts`, with `variables` to step.
    fn design(sources: &[&str], parts: &[&str]) -> DesignNames {
        DesignNames::listed(
            "amp",
            vec!["0".to_owned()],
            sources.iter().map(|name| (*name).to_owned()).collect(),
            parts.iter().map(|name| (*name).to_owned()).collect(),
            Vec::new(),
        )
    }

    /// Draw the form for `setup` against `names`, doing each of `steps` in
    /// turn. What the last frame announces.
    fn pressed(
        setup: &mut DcSetup,
        names: FormNames<'_>,
        steps: &[Step<'_>],
    ) -> Vec<egui::accesskit::Node> {
        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let pass = |setup: &mut DcSetup, events: Vec<egui::Event>| {
            ctx.run_headless(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(964.0, 900.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            let policy = QuantityPresentationPolicy::default();
                            fields(ui, setup, names, policy, UiNumberLocale::default());
                        });
                },
            )
            .platform_output
            .accesskit_update
            .expect("the form publishes an AccessKit tree")
            .nodes
        };
        let action = |target, action| {
            egui::Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
                action,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            })
        };
        let mut nodes = pass(setup, Vec::new());
        for step in steps {
            let find = |field: bool, label: &str| {
                nodes
                    .iter()
                    .find(|(_, node)| {
                        node.label() == Some(label)
                            && (!field || node.role() == egui::accesskit::Role::TextInput)
                    })
                    .map(|(id, _)| *id)
                    .unwrap_or_else(|| panic!("no control announces {label:?}"))
            };
            let events = match *step {
                Press(label) => vec![action(find(false, label), egui::accesskit::Action::Click)],
                Focus(label) => vec![action(find(true, label), egui::accesskit::Action::Focus)],
                Type(text) => vec![egui::Event::Text(text.to_owned())],
                Key(key) => vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            };
            pass(setup, events);
            nodes = pass(setup, Vec::new());
        }
        nodes.into_iter().map(|(_, node)| node).collect()
    }

    /// The `.dc` line a setup writes with `source` typed as its name.
    fn typed(source: &str) -> String {
        DcSetup {
            source: source.to_owned(),
            ..DcSetup::default()
        }
        .to_config()
        .expect("the setup reads")
        .to_spice()
    }

    /// Each kind the Sweep row offers, with its name picked from the design's
    /// list, writes the line its name typed by hand writes, which is the
    /// engine's `.dc name start stop step`: the temperature as TEMP, a design
    /// variable by its name, a device parameter as device:parameter, a
    /// source by its name. Read back, the Sweep row shows the kind.
    #[test]
    fn each_kind_picked_writes_the_line_its_name_typed_writes() {
        let design = design(&["V1", "VDD"], &["V1", "VDD", "R1", "C1"]);
        let variables = ["rload".to_owned()];
        let names = FormNames {
            names: &design,
            variables: &variables,
        };
        let down = Key(egui::Key::ArrowDown);
        let enter = Key(egui::Key::Enter);
        for (steps, name, kind) in [
            (
                &[Press("Sweep"), Press("Temperature")][..],
                "TEMP",
                "Temperature",
            ),
            (
                &[
                    Press("Sweep"),
                    Press("Design variable"),
                    Focus("Variable"),
                    down,
                    enter,
                ][..],
                "rload",
                "Design variable",
            ),
            (
                &[
                    Press("Sweep"),
                    Press("Device parameter"),
                    Focus("Parameter"),
                    down,
                    enter,
                ][..],
                "R1:R",
                "Device parameter",
            ),
            (
                &[
                    Press("Sweep"),
                    Press("Temperature"),
                    Press("Sweep"),
                    Press("Source"),
                    Focus("Source"),
                    Type("VD"),
                    down,
                    enter,
                ][..],
                "VDD",
                "Source",
            ),
        ] {
            let mut setup = DcSetup::default();
            let nodes = pressed(&mut setup, names, steps);
            assert_eq!(setup.source, name, "{kind}");
            assert_eq!(setup.to_config().expect("reads").to_spice(), typed(name));
            assert_eq!(typed(name), format!(".dc {name} 0 5 0.01"));
            let shown = nodes
                .iter()
                .find(|node| {
                    node.role() == egui::accesskit::Role::ComboBox && node.label() == Some("Sweep")
                })
                .and_then(|node| node.value().map(str::to_owned));
            assert_eq!(shown.as_deref(), Some(kind));
        }
    }

    /// A swept temperature takes the unit it is typed in, and its step is a
    /// difference: nine degrees Fahrenheit are five Celsius.
    #[test]
    fn a_swept_temperature_is_read_in_the_unit_it_is_typed_in() {
        let design = design(&["V1"], &["V1"]);
        let names = FormNames {
            names: &design,
            variables: &[],
        };
        let mut setup = DcSetup {
            source: "TEMP".to_owned(),
            ..DcSetup::default()
        };
        for value in [&mut setup.start, &mut setup.stop, &mut setup.step] {
            value.clear();
        }
        let tab = Key(egui::Key::Tab);
        pressed(
            &mut setup,
            names,
            &[
                Focus("Start"),
                Type("250 K"),
                tab,
                Focus("Stop"),
                Type("212 \u{b0}F"),
                tab,
                Focus("Step"),
                Type("9 \u{b0}F"),
                tab,
            ],
        );
        assert_eq!(
            [setup.start, setup.stop, setup.step].map(|value| value.to_owned()),
            ["-23.15", "100", "5"]
        );
    }

    /// A model parameter is picked, not typed: the Model row lists the models
    /// the design's parts are bound to, and the Parameter row that card's
    /// parameters, each with the value it runs at, those the card leaves at
    /// the engine's defaults among them. A parameter the card neither states
    /// nor takes at a default is marked by name.
    #[test]
    fn a_model_parameter_is_picked_from_the_cards_parameters_defaults_included() {
        use crate::workbench::app_state::design_names::ModelParameter;
        let parameter = |name: &str, value: &str, defaulted| ModelParameter {
            name: name.to_owned(),
            value: value.to_owned(),
            defaulted,
        };
        let design = design(&["VDD"], &["VDD", "M1"])
            .with_models(vec!["NM".to_owned()])
            .with_model_parameters(vec![(
                "NM".to_owned(),
                vec![
                    parameter("VTO", "700mV", false),
                    parameter("GAMMA", "0 V^0.5", true),
                ],
            )]);
        let names = FormNames {
            names: &design,
            variables: &[],
        };
        let down = Key(egui::Key::ArrowDown);
        let enter = Key(egui::Key::Enter);
        let picking = [
            Press("Sweep"),
            Press("Model parameter"),
            Focus("Model"),
            down,
            enter,
            Focus("Parameter"),
            Type("GAM"),
        ];
        let mut setup = DcSetup::default();
        let nodes = pressed(&mut setup, names, &picking);
        let listed = nodes
            .iter()
            .find(|node| {
                node.role() == egui::accesskit::Role::ListBoxOption && node.label() == Some("GAMMA")
            })
            .expect("the card's parameter the card leaves out is listed");
        assert_eq!(listed.description(), Some("0 V^0.5, default"));

        let mut setup = DcSetup::default();
        pressed(&mut setup, names, &[&picking[..], &[down, enter]].concat());
        assert_eq!(setup.source, "NM:GAMMA");
        assert_eq!(typed("NM:GAMMA"), ".dc NM:GAMMA 0 5 0.01");

        let mut setup = DcSetup {
            source: "NM:TOX".to_owned(),
            ..DcSetup::default()
        };
        let nodes = pressed(&mut setup, names, &[]);
        assert!(
            nodes.iter().any(|node| {
                node.description() == Some("Model NM has no parameter TOX")
                    || node
                        .label()
                        .is_some_and(|label| label.contains("Model NM has no parameter TOX"))
            }),
            "a parameter the card does not have is marked by name"
        );
    }

    /// Bidirectional is a switch wherever the engine retraces, over a source,
    /// and over a temperature, a variable or a device parameter the row says
    /// it is only over a source in place of one.
    #[test]
    fn bidirectional_is_offered_only_where_the_engine_retraces() {
        let design = design(&["V1"], &["V1", "R1"]);
        let variables = ["rload".to_owned()];
        let names = FormNames {
            names: &design,
            variables: &variables,
        };
        let switch = |nodes: &[egui::accesskit::Node]| {
            nodes
                .iter()
                .any(|node| node.label() == Some("Bidirectional"))
        };
        let says = |nodes: &[egui::accesskit::Node]| {
            nodes
                .iter()
                .any(|node| node.label() == Some(NO_RETRACE) || node.value() == Some(NO_RETRACE))
        };
        let mut setup = DcSetup::default();
        let nodes = pressed(&mut setup, names, &[Press("Bidirectional")]);
        assert!(
            setup.hysteresis,
            "over a source the switch turns a retrace on"
        );
        assert!(switch(&nodes) && !says(&nodes));
        for source in ["TEMP", "rload", "R1:R"] {
            let mut setup = DcSetup {
                source: source.to_owned(),
                ..DcSetup::default()
            };
            let nodes = pressed(&mut setup, names, &[]);
            assert!(
                !switch(&nodes),
                "{source}: no switch the engine would refuse"
            );
            assert!(says(&nodes), "{source}: the row says why there is none");
        }
    }

    /// The nested sweep's rows stand greyed while it is off, and a name there
    /// the design does not hold is not marked: a section switched off says
    /// nothing is wrong with it. Switched on, the same name is marked.
    #[test]
    fn a_nested_sweep_switched_off_marks_none_of_its_names() {
        let design = design(&["V1"], &["V1", "R1"]);
        let names = FormNames {
            names: &design,
            variables: &[],
        };
        let marked = |nodes: &[egui::accesskit::Node]| {
            nodes
                .iter()
                .find(|node| {
                    node.role() == egui::accesskit::Role::TextInput
                        && node.label() == Some("Source 2")
                })
                .expect("the nested sweep's source is drawn")
                .invalid()
                .is_some()
        };
        let mut setup = DcSetup {
            source: "V1".to_owned(),
            source2: "V9".to_owned(),
            ..DcSetup::default()
        };
        assert!(!marked(&pressed(&mut setup, names, &[])));
        setup.nested = true;
        assert!(marked(&pressed(&mut setup, names, &[])));
    }

    /// A name typed by hand is read as the engine reads it: TEMPER is the
    /// temperature, a device named alone steps its own parameter, and a name
    /// the design does not hold steps what the Sweep row last chose.
    #[test]
    fn a_typed_name_is_read_as_the_engine_reads_it() {
        let variables = ["rload".to_owned()];
        let devices = ["R1:R".to_owned()];
        let models = ["NM".to_owned()];
        let names = DcSweepNames {
            sources: &[],
            variables: &variables,
            devices: &devices,
            models: &models,
        };
        assert_eq!(kind_of("temper", &names, None), SweepKind::Temperature);
        assert_eq!(kind_of("RLOAD", &names, None), SweepKind::Variable);
        assert_eq!(kind_of("r1", &names, None), SweepKind::Device);
        assert_eq!(kind_of("M3:W", &names, None), SweepKind::Device);
        assert_eq!(kind_of("V9", &names, None), SweepKind::Source);
        assert_eq!(kind_of("nm:vto", &names, None), SweepKind::Model);
        assert_eq!(
            kind_of("PM:", &names, Some(SweepKind::Model)),
            SweepKind::Model,
            "a model typed by hand stays a model parameter"
        );
        assert_eq!(
            kind_of("vth", &names, Some(SweepKind::Variable)),
            SweepKind::Variable
        );
        assert_eq!(
            kind_of("", &names, Some(SweepKind::Device)),
            SweepKind::Device
        );
    }

    /// The hover names the two things a reader cannot see anywhere else: that
    /// the branches are one continued solve, and that they arrive as two
    /// traces.
    #[test]
    fn the_hover_states_what_a_retracing_sweep_actually_does() {
        assert!(RETRACE.contains("one continued solve"), "{RETRACE}");
        assert!(
            RETRACE.contains("final state into the reverse branch"),
            "{RETRACE}"
        );
        assert!(RETRACE.contains("[forward]"), "{RETRACE}");
        assert!(RETRACE.contains("[reverse]"), "{RETRACE}");
    }

    /// The hover names the sources a retrace is available over.
    ///
    /// `DcSweepConfig::validate` refuses one over a temperature, a parameter or
    /// a device parameter, because those re-solve from cold at every point and
    /// carry no state between branches.
    #[test]
    fn the_hover_says_which_sources_a_retrace_is_available_over() {
        assert!(RETRACE.contains("independent V or I source"), "{RETRACE}");
        assert!(RETRACE.contains("refused"), "{RETRACE}");
    }
}
