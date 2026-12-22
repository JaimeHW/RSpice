//! The part in hand when it is a Verilog-A model RSpice is built with: what
//! the model is and the terminals it has, every parameter it declares, and
//! its source. It has no card, so there is nothing to draw curves of until
//! an instance gives it parameters.
//!
//! A compact model's terminals and parameters are its compiled device's; a
//! behavioral module's are read from its source.

use egui::Ui;

use rspice_app_state::state::{GeneratedVerilogAModelDescriptor, generated_veriloga_devices};
use rspice_app_state::veriloga_library::{
    BuiltinVerilogAModel, ModuleInterface, builtin_parameter_meaning, builtin_parameter_range,
    module_interface, module_parameter_range, read_builtin_veriloga_model,
};

use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{Cell, Column, DataTable, TableState};
use crate::ui::widgets::{Button, DockStrip, StripTab};
use crate::workbench::design_system::Fact;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::CopyVerilogAModel;
use crate::workbench::models::ModelsFeature;

use super::catalog::{Catalog, PartRow};
use super::{DetailTab, card, detail};

/// A model's source as the page shows it, read once for the part in hand.
#[derive(Debug, Clone)]
pub(super) struct ReadSource {
    /// The model, by the name its device is compiled under.
    model: &'static str,
    /// The text of its root file.
    text: String,
    /// The names of the files the root reads.
    includes: String,
    /// Apart from every source read before it, as the editor's well asks.
    revision: u64,
}

impl ReadSource {
    fn of(model: &BuiltinVerilogAModel, revision: u64) -> Self {
        let mut source = read_builtin_veriloga_model(model);
        let text = source.files.remove(&source.root).unwrap_or_default();
        let includes = source
            .files
            .keys()
            .map(|path| file_name(path))
            .collect::<Vec<_>>()
            .join(", ");
        Self {
            model: model.registry_name,
            text,
            includes,
            revision,
        }
    }
}

/// Where a model's terminals and parameters are stated.
#[derive(Clone, Copy)]
enum Declared {
    Device(&'static GeneratedVerilogAModelDescriptor),
    Module(&'static ModuleInterface),
}

impl Declared {
    /// What `model` declares; None in a build made without the compact
    /// models, for one of them.
    fn of(model: &BuiltinVerilogAModel) -> Option<Self> {
        generated_veriloga_devices()
            .iter()
            .find(|device| device.model_name == model.registry_name)
            .map(Self::Device)
            .or_else(|| module_interface(model).map(Self::Module))
    }

    fn terminals(self) -> String {
        match self {
            Self::Device(device) => {
                let names = device.terminals.iter().map(|terminal| terminal.name);
                names.collect::<Vec<_>>().join(", ")
            }
            Self::Module(module) => module.terminals.join(", "),
        }
    }

    fn parameters(self) -> usize {
        match self {
            Self::Device(device) => device.parameters.len(),
            Self::Module(module) => module.parameters.len(),
        }
    }

    /// The table's row of the parameter at `index`.
    fn row(self, index: usize) -> Option<Vec<Cell>> {
        let computed =
            || Cell::faint("worked out").hint("The model works it out from its other parameters.");
        let said = |text: &str| match text.trim() {
            "" => Cell::empty(),
            text => Cell::text(text).secondary(),
        };
        Some(match self {
            Self::Device(device) => {
                let parameter = device.parameters.get(index)?;
                vec![
                    Cell::code(parameter.name),
                    parameter
                        .default
                        .map_or_else(computed, |value| Cell::quantity(card::card_number(value))),
                    said(&builtin_parameter_range(parameter)),
                    said(parameter.units),
                    said(builtin_parameter_meaning(device.model_name, parameter)),
                ]
            }
            Self::Module(module) => {
                let parameter = module.parameters.get(index)?;
                let declared = parameter.declaration.as_ref();
                let range = declared.and_then(|declared| declared.range.as_ref());
                let text = |text: Option<&String>| said(text.map_or("", String::as_str));
                vec![
                    Cell::code(parameter.name.as_str()),
                    parameter
                        .default_display()
                        .map_or_else(computed, Cell::quantity),
                    said(&range.map(module_parameter_range).unwrap_or_default()),
                    text(declared.and_then(|declared| declared.units.as_ref())),
                    text(declared.and_then(|declared| declared.description.as_ref())),
                ]
            }
        })
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub(super) fn show(
    ui: &mut Ui,
    cx: &mut Cx<'_, ModelsFeature>,
    catalog: &Catalog,
    part: &PartRow,
    model: &'static BuiltinVerilogAModel,
) {
    let held = cx.state.workspace.source.take();
    let source = match held {
        Some(held) if held.model == model.registry_name => held,
        other => ReadSource::of(model, other.map_or(0, |other| other.revision + 1)),
    };
    let declared = Declared::of(model);

    let placement = super::in_hand::placement(part, catalog, cx.model);
    let (mut place, mut copy) = (false, false);
    let line = format!("{} \u{b7} Built into RSpice", part.kind);
    detail::head(ui, &part.name, false, &line, |ui| {
        copy = Button::new(COPY)
            .show(ui)
            .on_hover_text(
                "Copy its Verilog-A source into a library of the project, as a cell you can edit.",
            )
            .clicked();
        let refusal = placement.as_ref().err().cloned();
        let mut button = Button::new("Place");
        if refusal.is_none() {
            button = button.accent();
        }
        place = button.unavailable(refusal).show(ui).clicked();
    });

    let terminals = declared.map(Declared::terminals);
    let mut facts = Vec::new();
    if let Some(version) = model.version {
        facts.push(Fact::new("Revision", version));
    }
    facts.push(Fact::new("Module", model.module));
    if let Some(terminals) = terminals.as_deref() {
        facts.push(Fact::new("Terminals", terminals));
    }
    facts.push(Fact::new("Source", file_name(model.root)));
    if !source.includes.is_empty() {
        facts.push(Fact::new("Includes", &source.includes));
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        super::users::facts(ui, cx, part, &facts, &[]);
    });
    ui.add_space(10.0);
    cx.state.workspace.source = Some(source);

    let parameters = declared.map_or(0, Declared::parameters);
    let views: &[DetailTab] = if parameters == 0 {
        &[DetailTab::Text]
    } else {
        &[DetailTab::Parameters, DetailTab::Text]
    };
    let tabs = views
        .iter()
        .map(|view| match view {
            DetailTab::Parameters => StripTab::new("Parameters").count(parameters),
            _ => StripTab::new("Text"),
        })
        .collect::<Vec<_>>();
    let current = views
        .iter()
        .position(|view| *view == cx.state.workspace.tab)
        .unwrap_or(0);
    let asked = DockStrip::new("workbench.models.detail.tabs", "Part pages", &tabs)
        .current(current, true)
        .show(ui)
        .tab;
    cx.state.workspace.tab = views[asked.unwrap_or(current)];
    ui.painter().rect_filled(
        ui.available_rect_before_wrap(),
        0.0,
        Tokens::get(ui.ctx()).color.bg_app,
    );
    match (cx.state.workspace.tab, declared) {
        (DetailTab::Parameters, Some(declared)) => {
            parameter_table(ui, declared, &mut cx.state.workspace.parameters);
        }
        _ => {
            if let Some(source) = cx.state.workspace.source.as_mut() {
                cx.peers.code().read_only_veriloga_well(
                    ui,
                    ("workbench.models.detail.veriloga", source.revision),
                    &mut source.text,
                    source.revision,
                    cx.wb.messages(),
                );
            }
        }
    }

    if place {
        super::place_part_in_hand(cx);
    }
    if copy {
        cx.wb.outbox.push(CopyVerilogAModel {
            registry_name: model.registry_name,
        });
    }
}

/// Copying the model into the project, as the Library page calls it.
pub(super) const COPY: &str = "Copy cell\u{2026}";

/// Every parameter the model declares, in its source's order: its default,
/// the values it takes, its unit and what it means.
fn parameter_table(ui: &mut Ui, declared: Declared, state: &mut TableState) {
    let columns = [
        Column::name("Parameter", 96.0),
        Column::number("Default", 76.0),
        Column::words("Range", 110.0),
        Column::words("Unit", 56.0),
        Column::reading("Meaning", 160.0),
    ];
    DataTable::new(
        "workbench.models.detail.veriloga.parameters",
        &columns,
        declared.parameters(),
    )
    .state(state)
    .standard_rows()
    .max_height(ui.available_height())
    .show(ui, |index| declared.row(index).unwrap_or_default());
}
