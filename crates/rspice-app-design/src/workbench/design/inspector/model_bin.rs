//! The bin a selected transistor runs as, stated under its Model row.
//!
//! A binned family is bound by its name; which bin runs is the engine's
//! choice from the instance's L, W and NFIN. This reads that choice, never a
//! second one: [`DesignBins`] is the engine's own bin resolution over the
//! deck the run executes, through the whole configured hierarchy, so a
//! transistor on a sheet below the root is stated where it is drawn. A
//! transistor no bin holds is refused by the run check, and its row leads to
//! that finding.
//!
//! The deck is bound and every transistor resolved on the task threads the
//! runs share, never in the frame: over a foundry library or a design of
//! thousands of transistors that takes far longer than one. A drag asks
//! nothing before the drop. While an answer is under way, the rows of a part
//! that is sized as it was keep the last one, and any other part's say that
//! its bin is being worked out.

use std::sync::Arc;

use rspice_app_runs::workbench::model_bins::{DesignBins, InstanceBin};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_runs::workbench::model_bins::{DesignBinsJob, DesignBinsRequest};
use rspice_core::engine::{ModelBinCardInspection, ModelBinCoverageGap};
use rspice_model_library::{bin_range_text, bin_size_text};

use super::*;

/// What the inspector states of a transistor's bin.
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentBin {
    /// The bin card it runs as, wherever it is placed.
    Runs(ModelBinCardInspection),
    /// No bin of its family holds it, at one place at least.
    Outside(ModelBinCoverageGap),
    /// The places the open drawing stands at run different bins, named here.
    Differs(Vec<String>),
}

/// What `component` of the open drawing runs as, from the design's `bins`:
/// at the occurrence the drawing is open at, when it was opened down from
/// the top of the design the test runs, else at every place the design puts
/// it. `None` for a transistor whose model is not binned.
pub fn component_bin(
    model: &Model,
    bins: &DesignBins,
    component: &Component,
) -> Option<ComponentBin> {
    let occurrence = model.workspace.content.active_occurrence_or_root();
    let path = occurrence.instance_path();
    let opened_from_the_top = occurrence.root == model.plan_root_reference();
    let found = bins.component(
        model,
        &model.workspace.content.active_schematic_reference(),
        opened_from_the_top.then_some(&path),
        component,
    );
    if let Some(gap) = found.iter().find_map(|(_, bin)| match bin {
        InstanceBin::Outside(gap) => Some(gap),
        InstanceBin::Runs(_) => None,
    }) {
        return Some(ComponentBin::Outside(gap.clone()));
    }
    let mut cards = found.iter().filter_map(|(_, bin)| match bin {
        InstanceBin::Runs(card) => Some(card),
        InstanceBin::Outside(_) => None,
    });
    let first = cards.next()?;
    let mut names = vec![first.model.clone()];
    for card in cards {
        if !names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&card.model))
        {
            names.push(card.model.clone());
        }
    }
    Some(if names.len() == 1 {
        ComponentBin::Runs(first.clone())
    } else {
        names.sort_by_key(|name| name.to_ascii_lowercase());
        ComponentBin::Differs(names)
    })
}

/// What settles a transistor's bin, as it stood when the inspector stated
/// one: the part's own values, and the variables and models they are read
/// with. Where it stands on the sheet settles none of it.
#[derive(Clone, PartialEq)]
struct StatedFor {
    drawing: String,
    part: u64,
    value: String,
    params: String,
    variables: Vec<crate::state::DesignVariable>,
    setup: u64,
    models: u64,
}

impl StatedFor {
    fn of(model: &Model, component: &Component) -> Self {
        let content = &model.workspace.content;
        let plan = model.sim_setup.analysis_plan.as_ref();
        Self {
            drawing: content.active_schematic_reference().key(),
            part: component.id,
            value: component.value.clone(),
            params: component.params.clone(),
            variables: plan
                .and_then(|plan| content.plan_data(plan.id()))
                .map(|payload| payload.design_variables.clone())
                .unwrap_or_default(),
            setup: model.sim_setup.setup.content_stamp(),
            models: model.model_library_manager.content_stamp(),
        }
    }
}

/// What the inspector keeps of the design's bins between frames.
#[derive(Clone, Default)]
struct KeptBins {
    /// What the design deck read when the newest answer was asked for.
    inputs: Option<crate::product::ContentDigest>,
    /// The newest answer.
    bins: Option<Arc<Result<DesignBins, String>>>,
    /// The part the newest answer was last stated for.
    stated: Option<StatedFor>,
    /// The answer under way, for `inputs`.
    #[cfg(not(target_arch = "wasm32"))]
    job: Option<Arc<DesignBinsJob>>,
}

/// Where the inspector keeps them.
fn kept_bins_id() -> egui::Id {
    egui::Id::new("design-inspector-model-bins")
}

/// The design's bins as they can be stated of `component`, worked out again
/// only when what the design deck reads has changed, and off the frame:
/// building the deck over a foundry library and resolving every transistor
/// of a large design costs far more than a frame. A drag changes the drawing
/// at every step and the bin of nothing, so it asks at the drop. `None`
/// while the answer for `component` as it is sized now is being worked out.
fn design_bins(
    ui: &Ui,
    model: &Model,
    component: &Component,
) -> Option<Arc<Result<DesignBins, String>>> {
    use crate::simulation::controller::prepared_run::design_inspection_input_digest;
    let inputs =
        (!model.canvas_gesture_in_progress()).then(|| design_inspection_input_digest(model));
    let id = kept_bins_id();
    let mut kept = ui
        .ctx()
        .data(|data| data.get_temp::<KeptBins>(id))
        .unwrap_or_default();
    if inputs.is_some() && kept.inputs != inputs {
        kept.inputs = inputs;
        #[cfg(not(target_arch = "wasm32"))]
        {
            // The job asked for before is let go: its answer is stale.
            kept.job = match DesignBinsRequest::of(model) {
                Ok(request) => {
                    let ctx = ui.ctx().clone();
                    Some(Arc::new(DesignBinsJob::start(request, move || {
                        ctx.request_repaint();
                    })))
                }
                Err(reason) => {
                    kept.bins = Some(Arc::new(Err(reason)));
                    None
                }
            };
        }
        // The browser has no task threads to work on.
        #[cfg(target_arch = "wasm32")]
        {
            kept.bins = Some(Arc::new(DesignBins::of(model)));
        }
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(answer) = kept.job.as_ref().and_then(|job| job.take()) {
            kept.bins = Some(Arc::new(answer));
            kept.job = None;
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let answered = kept.job.is_none();
    #[cfg(target_arch = "wasm32")]
    let answered = true;
    let now = StatedFor::of(model, component);
    let stands = kept.stated.as_ref() == Some(&now);
    let bins = (stands || (answered && inputs.is_some()))
        .then(|| kept.bins.clone())
        .flatten();
    if bins.is_some() && !stands {
        kept.stated = Some(now);
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, kept));
    bins
}

/// Whether the inspector in `ctx` is working the design's bins out.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub fn is_working_out_design_bins(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<KeptBins>(kept_bins_id()))
        .is_some_and(|kept| kept.job.is_some())
}

/// Wait until the bins the inspector in `ctx` is working out are ready, so
/// its next frame states them.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-support")))]
pub fn wait_for_design_bins(ctx: &egui::Context) {
    let job = ctx
        .data(|data| data.get_temp::<KeptBins>(kept_bins_id()))
        .and_then(|kept| kept.job);
    if let Some(job) = job {
        job.wait();
    }
}

/// Whether a model file of the project states `name` as a binned family.
fn names_a_binned_family(model: &Model, name: &str) -> bool {
    model
        .model_library_manager
        .catalog()
        .libraries()
        .any(|library| library.bin_family(name).is_some())
}

/// Whether `component` is a placed part whose subcircuit is a transistor, as
/// a process kit writes one: its pins are a drain, a gate, a source and a
/// bulk.
fn is_a_kits_transistor(model: &Model, component: &Component) -> bool {
    let definition = model.part_definition(component);
    definition
        .and_then(|definition| {
            let subcircuit = model.subcircuit_defining(&definition)?;
            let roles = rspice_design::pin_roles::infer_pin_roles(&subcircuit.ports, None);
            Some(rspice_design::symbol_generation::is_transistor_pin_set(
                &roles,
            ))
        })
        .unwrap_or(false)
}

/// What the Bin row says while the part's bin is being worked out.
pub const WORKING_OUT_THE_BIN: &str = "Working out the bin\u{2026}";

/// The rows that say which bin a transistor runs as, under its Model row:
/// the bin's card and the lengths, widths and fin counts it holds. A
/// transistor no bin holds says so, and its hover names the nearest bin and
/// says the run check lists it in Problems. A transistor whose model is not binned
/// has no rows, and neither does one whose design deck does not build,
/// which the run check reports.
/// While the bins of a changed design are being worked out, a transistor
/// bound to a binned family `model` says so, unless it is sized as it was.
pub(super) fn bin_rows(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    model: &str,
) {
    if component.kind.spice_prefix() != "M" && !is_a_kits_transistor(cx.model, component) {
        return;
    }
    let Some(bins) = design_bins(ui, cx.model, component) else {
        if names_a_binned_family(cx.model, model) {
            let faint = crate::ui::tokens::Tokens::get(ui.ctx()).color.text_faint;
            crate::workbench::design_system::property_row_toned(
                ui,
                "Bin",
                WORKING_OUT_THE_BIN,
                faint,
            );
        }
        return;
    };
    let Ok(bins) = bins.as_ref() else {
        return;
    };
    match component_bin(cx.model, bins, component) {
        None => {}
        Some(ComponentBin::Runs(card)) => {
            crate::workbench::design_system::property_row_name(ui, "Bin", &card.model);
            for (label, range, unit) in [
                ("Bin length", card.geometry.length, Some("\u{b5}m")),
                ("Bin width", card.geometry.width, Some("\u{b5}m")),
                ("Bin fins", card.geometry.nfin, None),
            ] {
                if let Some(text) = bin_range_text(range, unit) {
                    property_row(ui, label, &text);
                }
            }
        }
        Some(ComponentBin::Differs(names)) => {
            crate::workbench::design_system::property_row_whole(
                ui,
                "Bin",
                &format!("{}, by placement", names.join(" or ")),
            );
        }
        Some(ComponentBin::Outside(gap)) => {
            crate::workbench::design_system::property_row_problem_explained(
                ui,
                "Bin",
                "Outside every bin",
                Some(Problem::Failure),
                &format!(
                    "{} The run check lists it in Problems.",
                    outside_sentence(&gap)
                ),
            );
        }
    }
}

/// The whole of what the run check says of a transistor outside every bin,
/// for the row's hover.
fn outside_sentence(gap: &ModelBinCoverageGap) -> String {
    let at = |value: Option<f64>, unit: Option<&str>| {
        value.map_or_else(|| "unset".to_owned(), |value| bin_size_text(value, unit))
    };
    let nearest = &gap.nearest.geometry;
    let mut size = vec![
        format!("L = {}", at(gap.length, Some("\u{b5}m"))),
        format!("W = {}", at(gap.width, Some("\u{b5}m"))),
    ];
    let mut window = Vec::new();
    for (axis, range, unit) in [
        ("L", nearest.length, Some("\u{b5}m")),
        ("W", nearest.width, Some("\u{b5}m")),
        ("NFIN", nearest.nfin, None),
    ] {
        if let Some(text) = bin_range_text(range, unit) {
            window.push(format!("{axis} {text}"));
        }
    }
    if gap.nfin.is_some() || nearest.nfin.min.is_some() || nearest.nfin.max.is_some() {
        size.push(format!("NFIN = {}", at(gap.nfin, None)));
    }
    format!(
        "At {}, it falls in no bin of {}. The nearest bin, {}, holds {}.",
        size.join(", "),
        gap.family,
        gap.nearest.model,
        window.join(", ")
    )
}
