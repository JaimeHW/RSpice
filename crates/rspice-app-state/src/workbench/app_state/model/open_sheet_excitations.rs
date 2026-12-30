//! The excitations of the open sheet, kept between frames.
//!
//! The Design navigator shows the open sheet's sources and RF ports on every
//! frame. Reading them asks for the net on every pin of the sheet and judges
//! every source's netlist line, so what was read is kept until something it
//! was read from changes, and through a canvas gesture, as the design's
//! projection is.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use super::Model;
use crate::simulation::placed_sources::{
    DesignExcitations, LibraryStamp, PlacedSource, projection_terminal_nets, sheet_excitations,
};
use crate::state::CellViewRef;
use crate::state::workspace::DesignProjection;
use rspice_design::connectivity::summary::net_names_by_terminal;

/// What the open sheet's lists were last read as. Runtime only: a copy of
/// the model reads its own.
#[derive(Default)]
pub struct KeptExcitations(RefCell<Option<Kept>>);

impl Clone for KeptExcitations {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// The excitations, and everything they were read from.
struct Kept {
    view: CellViewRef,
    /// The stamp of the drawing.
    drawing: u64,
    /// The projection that runs the drawing, or none.
    projection: Weak<DesignProjection>,
    /// The stamp of the sheet catalogs, where no projection has read them.
    sheets: Option<u64>,
    library: LibraryStamp,
    /// The data folder the sources' data files were found in, or not.
    data_root: Option<PathBuf>,
    excitations: Arc<DesignExcitations>,
}

impl Model {
    /// Every source of the open sheet, read on its own and in reference
    /// order, with what the plan reads each as. Edits not saved are in it,
    /// and so is a sheet the configured design does not reach.
    pub fn open_sheet_sources(&self) -> Vec<PlacedSource> {
        let plan = self.sim_setup.analysis_plan.as_ref();
        self.open_sheet_excitations().sources(plan)
    }

    /// Every excitation of the open sheet, before any plan is read against
    /// it.
    pub(super) fn open_sheet_excitations(&self) -> Arc<DesignExcitations> {
        let content = &self.workspace.content;
        let library = &content.stimulus_library;
        let data_root = content.project.data_root();
        let drawing = self.schematic.content_stamp();
        // The projection counts only where it runs this very drawing.
        let projection = self
            .design_projection_through_gesture()
            .ok()
            .filter(|projection| {
                projection
                    .plan()
                    .binding(&content.occurrence_path())
                    .is_some_and(|binding| *binding.resolved_reference() == content.active_view)
            });
        let run_by = projection.as_ref().map(Arc::downgrade).unwrap_or_default();
        let sheets = (projection.is_none()).then(|| content.design_management.stamp());
        if let Some(kept) = &mut *self.kept_excitations.0.borrow_mut()
            && (kept.drawing == drawing || self.canvas_gesture_in_progress())
            && kept.view == content.active_view
            && kept.projection.ptr_eq(&run_by)
            && kept.sheets == sheets
            && kept.data_root.as_deref() == data_root
            && kept.library.still_describes(library)
        {
            return Arc::clone(&kept.excitations);
        }
        let excitations = Arc::new(sheet_excitations(
            &self.schematic,
            library,
            data_root,
            || {
                // The names the Nets list shows. A part left out of simulation
                // stands in no projection, so a sheet that leaves one of these
                // out names its nets itself.
                let left_out = |part: &crate::state::Component| part.is_excluded_from_simulation();
                match &projection {
                    Some(projection)
                        if !self.schematic.document().components.iter().any(left_out) =>
                    {
                        projection_terminal_nets(
                            &self.library_manager,
                            projection,
                            &content.active_view.key(),
                        )
                    }
                    _ => net_names_by_terminal(&self.schematic, self.active_sheet_catalog()),
                }
            },
        ));
        *self.kept_excitations.0.borrow_mut() = Some(Kept {
            view: content.active_view.clone(),
            drawing,
            projection: run_by,
            sheets,
            library: LibraryStamp::of(library),
            data_root: data_root.map(PathBuf::from),
            excitations: Arc::clone(&excitations),
        });
        excitations
    }
}

#[cfg(test)]
mod tests {
    use super::Model;
    use crate::state::{Component, ComponentType, Point};
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

    /// A sheet with `V1` and the RF port `P1`.
    fn sheet() -> Model {
        let mut model = Model::session_start();
        let part = |id, kind, name: &str| {
            Component::new(id, kind, Point::new(0, 100 * id as i32)).with_name_value(name, "1")
        };
        model.schematic.document_mut_for_test().components = vec![
            part(1, ComponentType::VoltageSource, "V1"),
            part(2, ComponentType::RfPort, "P1"),
        ];
        model
    }

    /// The lists' readings since the last count.
    fn readings(model: &Model) -> usize {
        reset();
        let _ = model.open_sheet_sources();
        let _ = model.open_sheet_excitations().rf_ports(None);
        count(Derivation::PlacedSources)
    }

    fn figure(model: &Model) -> String {
        model.open_sheet_sources()[0].key_figure.to_string()
    }

    /// Both lists come from one reading, which stands until the drawing or
    /// the stimulus library changes, and follows an edit not saved.
    #[test]
    fn the_open_sheets_excitations_are_read_once_for_each_change() {
        let mut model = sheet();
        assert_eq!(readings(&model), 1);
        assert_eq!(readings(&model), 0);
        let ports = model.open_sheet_excitations().rf_ports(None);
        assert_eq!(ports[0].reference, "P1");
        let before = figure(&model);

        let components = &mut model.schematic.document_mut_for_test().components;
        components[0].value = "5".to_owned();
        assert_ne!(figure(&model), before);
        assert_eq!(readings(&model), 0);
    }

    /// A drag moves the drawing on every frame. The lists stand until the
    /// drop.
    #[test]
    fn a_canvas_gesture_reads_the_excitations_once_at_the_drop() {
        let mut model = sheet();
        assert_eq!(readings(&model), 1);

        model.schematic.begin_operation("Move");
        for step in 1..4 {
            let components = &mut model.schematic.document_mut_for_test().components;
            components[0].pos = Point::new(10 * step, 100);
            assert_eq!(readings(&model), 0);
        }
        assert!(model.schematic.end_operation());

        assert_eq!(readings(&model), 1);
    }

    /// A source left out of simulation is on the sheet, and so in its list,
    /// on the net it is drawn on.
    #[test]
    fn a_source_left_out_of_simulation_keeps_its_row_and_its_net() {
        let mut model = sheet();
        let document = model.schematic.document_mut_for_test();
        document.components[0].set_excluded_from_simulation(true);
        let pin = document.components[0].terminal_positions()[0].1;
        let label = crate::state::NetLabel::new(9, pin, "supply");
        document.net_labels.push(label);

        assert_eq!(model.open_sheet_sources()[0].nets[0], "supply");
    }
}
