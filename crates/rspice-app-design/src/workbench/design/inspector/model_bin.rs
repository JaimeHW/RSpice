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
//! thousands of transistors that takes far longer than one. The rows state
//! the last answer until the next arrives.

use std::sync::Arc;

use rspice_app_runs::workbench::model_bins::{DesignBins, InstanceBin};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_runs::workbench::model_bins::{DesignBinsJob, DesignBinsRequest};
use rspice_core::engine::{ModelBinAxisRange, ModelBinCardInspection, ModelBinCoverageGap};

use super::*;
use crate::workbench::framework::command_registry::ids;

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

/// What the inspector keeps of the design's bins between frames.
#[derive(Clone, Default)]
struct KeptBins {
    /// What the design deck read when the newest answer was asked for.
    inputs: Option<crate::product::ContentDigest>,
    /// The newest answer.
    bins: Option<Arc<Result<DesignBins, String>>>,
    /// The answer under way, for `inputs`.
    #[cfg(not(target_arch = "wasm32"))]
    job: Option<Arc<DesignBinsJob>>,
}

/// Where the inspector keeps them.
fn kept_bins_id() -> egui::Id {
    egui::Id::new("design-inspector-model-bins")
}

/// The design's bins, worked out again only when what the design deck reads
/// has changed, and off the frame: building the deck over a foundry library
/// and resolving every transistor of a large design costs far more than a
/// frame. The last answer stands until the next arrives; `None` until the
/// first does.
fn design_bins(ui: &Ui, model: &Model) -> Option<Arc<Result<DesignBins, String>>> {
    let inputs = crate::simulation::controller::prepared_run::design_inspection_input_digest(model);
    let id = kept_bins_id();
    let mut kept = ui
        .ctx()
        .data(|data| data.get_temp::<KeptBins>(id))
        .unwrap_or_default();
    if kept.inputs != Some(inputs) {
        kept.inputs = Some(inputs);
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
    let bins = kept.bins.clone();
    ui.ctx().data_mut(|data| data.insert_temp(id, kept));
    bins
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

/// What the Bin row says until the design's bins are first worked out.
pub const WORKING_OUT_THE_BIN: &str = "Working out the bin\u{2026}";

/// The rows that say which bin a transistor runs as, under its Model row:
/// the bin's card and the lengths, widths and fin counts it holds. A
/// transistor no bin holds says so, with a link to the run check's finding
/// about it. A transistor whose model is not binned has no rows, and neither
/// does one whose design deck does not build, which the run check reports.
/// Until the design's bins are first worked out, a transistor bound to a
/// binned family `model` says its bin is being worked out.
pub(super) fn bin_rows(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    component: &Component,
    model: &str,
) {
    if component.kind.spice_prefix() != "M" {
        return;
    }
    let Some(bins) = design_bins(ui, cx.model) else {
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
            property_row(ui, "Bin", &card.model);
            for (label, range, unit) in [
                ("Bin length", card.geometry.length, Some("\u{b5}m")),
                ("Bin width", card.geometry.width, Some("\u{b5}m")),
                ("Bin fins", card.geometry.nfin, None),
            ] {
                if let Some(text) = range_text(range, unit) {
                    property_row(ui, label, &text);
                }
            }
        }
        Some(ComponentBin::Differs(names)) => {
            property_row(ui, "Bin", &format!("{}, by placement", names.join(" or ")));
        }
        Some(ComponentBin::Outside(gap)) => {
            property_row_problem(ui, "Bin", "Outside every bin", Some(Problem::Failure))
                .on_hover_text(outside_sentence(&gap));
            let cell_view = cx.model.workspace.content.active_schematic_reference();
            let finding = rspice_app_runs::workbench::model_bins::uncovered_bin_finding(
                cx.model,
                &cell_view,
                component.id,
            )
            .map(|record| record.canonical.diagnostic_id);
            let hover = if finding.is_some() {
                "Open Problems at the run check's finding about this transistor"
            } else {
                "Run the design's check and open Problems, which lists its findings"
            };
            let link = [(SHOW_IN_PROBLEMS.to_owned(), hover.to_owned())];
            if crate::workbench::design_system::property_row_links(ui, "", &link).is_some() {
                match finding {
                    Some(finding) => cx.model.diagnostics.set_current_finding(Some(finding)),
                    None => cx.execute(ids::CHECK_AND_NETLIST),
                }
                cx.execute(ids::OPEN_PROBLEMS);
            }
        }
    }
}

/// What the link under a transistor outside every bin says.
pub const SHOW_IN_PROBLEMS: &str = "Show in Problems";

/// The whole of what the run check says of a transistor outside every bin,
/// for the row's hover.
fn outside_sentence(gap: &ModelBinCoverageGap) -> String {
    let at = |value: Option<f64>, unit: Option<&str>| {
        value.map_or_else(
            || "unset".to_owned(),
            |value| match unit {
                Some(unit) => format!("{} {unit}", significant(value * 1e6)),
                None => significant(value),
            },
        )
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
        if let Some(text) = range_text(range, unit) {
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

/// A bin's window on one axis, in micrometres for a length or a width and
/// as a count for fins: both ends, an open end said in words, `None` where
/// the card does not bound the axis.
fn range_text(range: ModelBinAxisRange, unit: Option<&str>) -> Option<String> {
    let value = |bound: f64| match unit {
        Some(_) => significant(bound * 1e6),
        None => significant(bound),
    };
    let unit = unit.map_or_else(String::new, |unit| format!(" {unit}"));
    match (range.min, range.max) {
        (Some(min), Some(max)) => Some(format!("{}\u{2013}{}{unit}", value(min), value(max))),
        (Some(min), None) => Some(format!("{}{unit} and up", value(min))),
        (None, Some(max)) => Some(format!("up to {}{unit}", value(max))),
        (None, None) => None,
    }
}

/// Four significant figures, without trailing zeros.
fn significant(value: f64) -> String {
    let text = format!("{value:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() || text == "-" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_reads_in_micrometres_with_its_open_ends_in_words() {
        let range = |min, max| ModelBinAxisRange { min, max };
        let um = Some("\u{b5}m");
        assert_eq!(
            range_text(range(Some(0.28e-6), Some(0.5e-6)), um).as_deref(),
            Some("0.28\u{2013}0.5 \u{b5}m")
        );
        assert_eq!(
            range_text(range(Some(10e-6), None), um).as_deref(),
            Some("10 \u{b5}m and up")
        );
        assert_eq!(
            range_text(range(None, Some(100e-6)), um).as_deref(),
            Some("up to 100 \u{b5}m")
        );
        assert_eq!(range_text(range(None, None), um), None);
        assert_eq!(
            range_text(range(Some(2.0), Some(8.0)), None).as_deref(),
            Some("2\u{2013}8")
        );
    }
}
