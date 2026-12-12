//! The part in hand when it is a Verilog-A model RSpice is built with: what
//! the model is and the terminals it has, every parameter it declares, and
//! its source. It has no card, so there is nothing to draw curves of until
//! an instance gives it parameters.

use std::ops::Bound;

use egui::Ui;

use rspice_app_state::state::{GeneratedVerilogAModelDescriptor, generated_veriloga_devices};
use rspice_app_state::veriloga_library::{BuiltinVerilogAModel, read_builtin_veriloga_model};

use crate::ui::tokens::Tokens;
use crate::ui::widgets::table::{Cell, Column, DataTable, TableState};
use crate::ui::widgets::{Button, DockStrip, StripTab};
use crate::workbench::design_system::Fact;
use crate::workbench::framework::feature::Cx;
use crate::workbench::framework::requests::{ArmPartPlacement, CopyVerilogAModel};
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
    let device = generated_veriloga_devices()
        .iter()
        .find(|device| device.model_name == model.registry_name);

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

    let terminals = device.map(|device| {
        let names = device.terminals.iter().map(|terminal| terminal.name);
        names.collect::<Vec<_>>().join(", ")
    });
    let mut facts = vec![
        Fact::new("Revision", model.version),
        Fact::new("Module", model.module),
    ];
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

    let parameters = device.map_or(&[][..], |device| device.parameters);
    let views: &[DetailTab] = if parameters.is_empty() {
        &[DetailTab::Text]
    } else {
        &[DetailTab::Parameters, DetailTab::Text]
    };
    let tabs = views
        .iter()
        .map(|view| match view {
            DetailTab::Parameters => StripTab::new("Parameters").count(parameters.len()),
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
    match (cx.state.workspace.tab, device) {
        (DetailTab::Parameters, Some(device)) => {
            parameter_table(ui, device, &mut cx.state.workspace.parameters);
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

    if place && let Ok(placement) = placement {
        cx.wb.outbox.push(ArmPartPlacement(placement));
        rspice_schematic_editor::view::canvas::request_focus(ui.ctx());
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
fn parameter_table(ui: &mut Ui, device: &GeneratedVerilogAModelDescriptor, state: &mut TableState) {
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
        device.parameters.len(),
    )
    .state(state)
    .standard_rows()
    .max_height(ui.available_height())
    .show(ui, |index| {
        let Some(parameter) = device.parameters.get(index) else {
            return Vec::new();
        };
        let said = |text: &str| match text.trim() {
            "" => Cell::empty(),
            text => Cell::text(text).secondary(),
        };
        let lower = bound(parameter.minimum.map(|end| (end.value, end.exclusive)));
        let upper = bound(parameter.maximum.map(|end| (end.value, end.exclusive)));
        vec![
            Cell::code(parameter.name),
            match parameter.default {
                Some(value) => Cell::quantity(card::card_number(value)),
                None => Cell::faint("worked out")
                    .hint("The model works it out from its other parameters."),
            },
            said(&range(lower, upper)),
            said(parameter.units),
            said(parameter.description),
        ]
    });
}

fn bound(end: Option<(f64, bool)>) -> Bound<f64> {
    match end {
        None => Bound::Unbounded,
        Some((value, true)) => Bound::Excluded(value),
        Some((value, false)) => Bound::Included(value),
    }
}

/// A parameter's range in words: `0 to 1`, `above 0`, `at least 1`.
fn range(lower: Bound<f64>, upper: Bound<f64>) -> String {
    use Bound::{Excluded, Included, Unbounded};
    let said = card::card_number;
    match (lower, upper) {
        (Unbounded, Unbounded) => String::new(),
        (Included(low), Unbounded) => format!("at least {}", said(low)),
        (Excluded(low), Unbounded) => format!("above {}", said(low)),
        (Unbounded, Included(high)) => format!("at most {}", said(high)),
        (Unbounded, Excluded(high)) => format!("below {}", said(high)),
        (Included(low), Included(high)) => format!("{} to {}", said(low), said(high)),
        (Excluded(low), Included(high)) => format!("above {} to {}", said(low), said(high)),
        (Included(low), Excluded(high)) => format!("{} to below {}", said(low), said(high)),
        (Excluded(low), Excluded(high)) => format!("above {} to below {}", said(low), said(high)),
    }
}
