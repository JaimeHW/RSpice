//! A run that sweeps a part's parameter writes that parameter as a deck
//! parameter of its own, which each point of the run sets as it sets a
//! variable. The drawing keeps the value it shows, as Virtuoso's instance
//! parameters leave the schematic alone.
//!
//! A part inside a cell is swept in one copy of the cell only. The deck
//! parameter is a formal of every cell on the path down to the part,
//! defaulting to the part's own value, and only the instances on that path
//! pass it on: every other copy keeps the value its drawing gives it.

use rspice_design::hierarchy::HierarchySource;
use rspice_design::parameters::{OWN_VALUE, numeric_parameters};
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::stimulus_library::test_choice::TestStimuli;
use rspice_design_model::cell_view::CellViewRef;
use rspice_simulation_contract::run_set::PartSweep;
use rspice_vocabulary::hierarchy_path::InstancePath;

/// What the deck of a run that sweeps parts' parameters writes for them.
#[derive(Debug, Default)]
pub struct PartSweepRoutes {
    /// Each swept part, by the cell view holding it and its name, with the
    /// parameter the deck writes as a deck parameter.
    written: Vec<Written>,
    /// Each formal a cell view's definition declares for a part below it,
    /// with its default: the part's own value.
    formals: Vec<(CellViewRef, String, String)>,
    /// Each instance, by the cell view placing it and its name, that passes
    /// a deck parameter on to the part below it.
    passed: Vec<(CellViewRef, String, String)>,
    /// The deck's own card for each deck parameter, at the part's own value.
    deck: Vec<(String, String)>,
}

#[derive(Debug)]
struct Written {
    cell_view: CellViewRef,
    part: String,
    parameter: String,
    deck_name: String,
}

/// Why a sweep of a part cannot run: the axis, and the words that say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartSweepRefusal {
    pub dimension_id: String,
    pub message: String,
}

impl PartSweepRoutes {
    /// The routes `sweeps` take through the design `root` (the cell view
    /// `root_view`) and the cells `hierarchy` binds below it, or why one of
    /// them cannot run: its part is gone, holds no such number, sits in a
    /// cell that is not a drawing, or is swept in two copies of one cell.
    /// A source following a stimulus holds the numbers of `stimuli`'s.
    pub fn resolve(
        sweeps: &[PartSweep],
        root: &SchematicDocument,
        root_view: &CellViewRef,
        hierarchy: &HierarchySource<'_>,
        stimuli: &TestStimuli<'_>,
    ) -> Result<Self, PartSweepRefusal> {
        let mut routes = Self::default();
        for sweep in sweeps {
            let refuse = |message: String| PartSweepRefusal {
                dimension_id: sweep.dimension_id.clone(),
                message,
            };
            let Some((part_name, cells)) = sweep.part.segments().split_last() else {
                return Err(refuse("This sweep names no part.".to_owned()));
            };
            let gone = || refuse(format!("{part_name} is not in the design any more."));
            let mut document = root;
            let mut view = root_view.clone();
            let mut path = InstancePath::root();
            let mut route = Vec::with_capacity(cells.len());
            for cell in cells {
                let instance = document
                    .components
                    .iter()
                    .find(|component| {
                        component.kind == ComponentType::CellInstance
                            && component.name.eq_ignore_ascii_case(cell)
                    })
                    .ok_or_else(gone)?;
                path = path.child(&instance.name).map_err(|_| gone())?;
                let reference = hierarchy
                    .execution_binding(&path)
                    .map(|binding| binding.resolved_reference().clone())
                    .or_else(|| {
                        instance
                            .library_cell
                            .as_ref()
                            .map(HierarchySource::placed_master)
                    })
                    .ok_or_else(gone)?;
                let master = hierarchy
                    .master_view(&reference.library, &reference.cell, &reference.view)
                    .ok_or_else(|| {
                        refuse(format!(
                            "{part_name} is inside {}, which is not a drawing a run can set it in.",
                            instance.name
                        ))
                    })?;
                route.push((view, instance.name.clone(), reference.clone()));
                document = master;
                view = reference;
            }
            let part = document
                .components
                .iter()
                .find(|component| component.name.eq_ignore_ascii_case(part_name))
                .map(|component| stimuli.driven(Some(&view), component))
                .ok_or_else(gone)?;
            // The caption of a cell is never a quantity. A module may
            // declare an electrical parameter called value alongside it.
            let primary = if part.kind == ComponentType::CellInstance {
                ""
            } else {
                &part.value
            };
            // A parameter the part leaves at its module's default is swept
            // from that default, as Spectre sweeps any instance parameter.
            let written = numeric_parameters(primary, &part.params)
                .into_iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&sweep.parameter))
                .map(|(_, authored)| authored);
            let Some(authored) = written.or_else(|| {
                let at = path.child(&part.name).ok()?;
                module_default(hierarchy, &at, &part, &sweep.parameter)
            }) else {
                return Err(refuse(if sweep.parameter == OWN_VALUE {
                    format!("{part_name} has no numeric value to sweep.")
                } else {
                    format!("{part_name} has no parameter {} to sweep.", sweep.parameter)
                }));
            };
            if routes.written.iter().any(|written| {
                same_view(&written.cell_view, &view)
                    && written.part.eq_ignore_ascii_case(&part.name)
                    && written.parameter.eq_ignore_ascii_case(&sweep.parameter)
            }) {
                return Err(refuse(format!(
                    "{} is swept in two copies of {}; sweep it in one copy at a time.",
                    part.name, view.cell
                )));
            }
            for (placing, instance, placed) in route {
                routes
                    .formals
                    .push((placed, sweep.deck_name.clone(), authored.clone()));
                routes
                    .passed
                    .push((placing, instance, sweep.deck_name.clone()));
            }
            routes.written.push(Written {
                cell_view: view,
                part: part.name.clone(),
                parameter: sweep.parameter.clone(),
                deck_name: sweep.deck_name.clone(),
            });
            routes.deck.push((sweep.deck_name.clone(), authored));
        }
        Ok(routes)
    }

    /// The value the part a deck parameter sweeps has of its own, as the
    /// drawing or its module's default writes it.
    pub(crate) fn own_value(&self, deck_name: &str) -> Option<&str> {
        self.deck
            .iter()
            .find(|(name, _)| name == deck_name)
            .map(|(_, value)| value.as_str())
    }

    /// `component` of the cell view `view` as the deck writes it: each swept
    /// parameter of it written as its deck parameter, or `None` when none of
    /// its parameters is swept.
    pub(super) fn written(&self, view: &CellViewRef, component: &Component) -> Option<Component> {
        let mut swept = None::<Component>;
        for sweep in self.written.iter().filter(|written| {
            same_view(&written.cell_view, view)
                && written.part.eq_ignore_ascii_case(&component.name)
        }) {
            let part = swept.get_or_insert_with(|| component.clone());
            let deck = format!("{{{}}}", sweep.deck_name);
            if sweep.parameter == OWN_VALUE && part.kind != ComponentType::CellInstance {
                part.value = deck;
            } else if let Ok(params) = rspice_design::parameters::set_parameter_value(
                &part.params,
                &sweep.parameter,
                &deck,
            ) {
                part.params = params;
            }
        }
        swept
    }

    /// The formals the definition of `view` declares beyond its own, each
    /// at its default: ` rspice_sweep_1=2.2k`.
    pub(super) fn formals(&self, view: &CellViewRef) -> String {
        let mut declared: Vec<&str> = Vec::new();
        let mut formals = String::new();
        for (_, name, default) in self
            .formals
            .iter()
            .filter(|(placed, _, _)| same_view(placed, view))
        {
            if !declared.contains(&name.as_str()) {
                declared.push(name);
                formals.push_str(&format!(" {name}={default}"));
            }
        }
        formals
    }

    /// What the instance `name` placed in `view` passes on to a swept part
    /// below it: ` rspice_sweep_1={rspice_sweep_1}`.
    pub(super) fn passed(&self, view: &CellViewRef, name: &str) -> String {
        self.passed
            .iter()
            .filter(|(placing, instance, _)| {
                same_view(placing, view) && instance.eq_ignore_ascii_case(name)
            })
            .map(|(_, _, deck)| format!(" {deck}={{{deck}}}"))
            .collect()
    }

    /// The deck's card for each deck parameter, at the swept part's own
    /// value; every point of the run sets it after.
    pub(super) fn parameter_lines(&self) -> Vec<String> {
        self.deck
            .iter()
            .map(|(name, value)| format!(".param {name}={value}"))
            .collect()
    }
}

fn same_view(a: &CellViewRef, b: &CellViewRef) -> bool {
    a.key().eq_ignore_ascii_case(&b.key())
}

/// The number the module of the cell instance `part`, at `at`, declares as
/// `parameter`'s default, when the instance may set it on its own line: the
/// nominal a sweep of a parameter the instance leaves at its default starts
/// from. `None` for a part that is no module instance, a parameter the
/// module does not declare, computes from others or gives no number, and a
/// model parameter of an instance whose card holds it.
fn module_default(
    hierarchy: &HierarchySource<'_>,
    at: &InstancePath,
    part: &Component,
    parameter: &str,
) -> Option<String> {
    use rspice_design::library::metadata::{ParameterScope, cell_parameter_contract};
    if part.kind != ComponentType::CellInstance {
        return None;
    }
    let placed = part.library_cell.as_ref()?;
    let reference = hierarchy
        .execution_binding(at)
        .map(|binding| binding.resolved_reference().clone())
        .unwrap_or_else(|| HierarchySource::placed_master(placed));
    let (cell, view) = hierarchy.cell_declaration(&reference)?;
    let declared = cell_parameter_contract(cell, view)
        .ok()?
        .into_iter()
        .find(|declared| {
            declared.name.eq_ignore_ascii_case(parameter)
                || declared
                    .aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(parameter))
        })?;
    let on_a_card = placed.model_card.is_some();
    if on_a_card
        && declared
            .declaration
            .as_ref()
            .is_some_and(|declaration| declaration.scope == ParameterScope::Model)
    {
        return None;
    }
    let default = declared.default_value?;
    rspice_vocabulary::quantity::engineering::parse_engineering_value(&default)
        .is_ok_and(f64::is_finite)
        .then_some(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::library::metadata::{
        CellParameter, ParameterDeclaration, ParameterScope, ParameterValueType,
        VERILOGA_PARAMETER_CONTRACT_KEY, encode_veriloga_parameter_contract,
    };
    use rspice_design::library::{Cell, Library, LibraryCatalog, View, ViewType};
    use rspice_design::schematic::component::LibraryCellInstance;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design::stimulus_library::library::StimulusLibrary;
    use rspice_design_model::Point;

    /// A library holding the cell `amp`, whose `veriloga` view's compile
    /// declared `gain` with a default of 5, and a drawing placing `X1` of it
    /// with `params` written on the instance.
    fn module_instance(params: &str) -> (LibraryCatalog, Schematic) {
        let gain = CellParameter {
            name: "gain".to_owned(),
            aliases: Vec::new(),
            required: false,
            default_value: Some("5".to_owned()),
            units: None,
            description: None,
            declaration: Some(ParameterDeclaration {
                value_type: ParameterValueType::Real,
                scope: ParameterScope::Instance,
                range: None,
                authored_default: None,
                is_array: false,
                array_length: None,
            }),
        };
        let mut view = View::new("veriloga", ViewType::VerilogA);
        view.metadata.insert(
            VERILOGA_PARAMETER_CONTRACT_KEY.to_owned(),
            encode_veriloga_parameter_contract(&[gain]).expect("the contract encodes"),
        );
        let mut cell = Cell::new("amp");
        cell.add_view(view);
        let mut library = Library::new("behavioral");
        library.add_cell(cell);
        let mut libraries = LibraryCatalog::default();
        libraries.add_library(library);
        let mut binding = LibraryCellInstance::new("behavioral", "amp", "veriloga");
        binding.parameter_order = vec!["gain".to_owned()];
        let mut instance = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding)
            .with_name_value("X1", "amp");
        instance.params = params.to_owned();
        let mut top = Schematic::default();
        top.document_mut_for_test().components.push(instance);
        (libraries, top)
    }

    fn sweep(parameter: &str) -> PartSweep {
        PartSweep {
            dimension_id: "sweep-gain".to_owned(),
            part: InstancePath::parse("/X1").expect("a path"),
            parameter: parameter.to_owned(),
            deck_name: "rspice_sweep_1".to_owned(),
        }
    }

    fn resolve(
        libraries: &LibraryCatalog,
        top: &Schematic,
        parameter: &str,
    ) -> Result<PartSweepRoutes, PartSweepRefusal> {
        let buffers = std::collections::HashMap::<String, Schematic>::new();
        let hierarchy = HierarchySource::from_workspace(libraries, &buffers);
        PartSweepRoutes::resolve(
            &[sweep(parameter)],
            top.document(),
            &CellViewRef::new("work", "top", "schematic"),
            &hierarchy,
            &TestStimuli::drawn(StimulusLibrary::empty()),
        )
    }

    /// A module parameter the instance leaves at its default is swept from
    /// the default the module declares, and the instance line writes the
    /// deck parameter in its place.
    #[test]
    fn a_module_parameter_left_at_its_default_is_swept_from_that_default() {
        let (libraries, top) = module_instance("");
        let routes = resolve(&libraries, &top, "gain").expect("gain is the module's");
        assert_eq!(routes.parameter_lines(), [".param rspice_sweep_1=5"]);
        let view = CellViewRef::new("work", "top", "schematic");
        let written = routes
            .written(&view, &top.document().components[0])
            .expect("X1 is written with the deck parameter");
        assert_eq!(written.params, "gain={rspice_sweep_1}");
    }

    /// A value the instance writes stays the nominal, and a parameter the
    /// module does not declare is refused as before.
    #[test]
    fn a_written_value_is_the_nominal_and_an_undeclared_one_is_refused() {
        let (libraries, top) = module_instance("gain=12");
        let routes = resolve(&libraries, &top, "gain").expect("gain is written");
        assert_eq!(routes.parameter_lines(), [".param rspice_sweep_1=12"]);
        let refusal = resolve(&libraries, &top, "vos").expect_err("vos is not declared");
        assert_eq!(refusal.message, "X1 has no parameter vos to sweep.");
    }

    #[test]
    fn compiled_value_and_gain_sweeps_do_not_target_the_caption() {
        let mut root = SchematicDocument::default();
        let mut part = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_name_value("X1", "77");
        part.params = "value=2000 gain=2".to_owned();
        root.components.push(part);
        let view = CellViewRef::new("work", "top", "schematic");
        let buffers = std::collections::HashMap::<String, SchematicDocument>::new();
        let hierarchy = HierarchySource::from_buffers(&buffers);
        let resolve = |root: &SchematicDocument| {
            PartSweepRoutes::resolve(
                &[PartSweep {
                    dimension_id: "amplifier".to_owned(),
                    part: InstancePath::parse("/X1").unwrap(),
                    parameter: "value".to_owned(),
                    deck_name: "rspice_sweep_1".to_owned(),
                }],
                root,
                &view,
                &hierarchy,
                &TestStimuli::drawn(StimulusLibrary::empty()),
            )
        };
        let routes = resolve(&root).unwrap();
        assert_eq!(routes.parameter_lines(), [".param rspice_sweep_1=2000"]);
        let swept = routes.written(&view, &root.components[0]).unwrap();
        assert_eq!(swept.value, "77");
        let params = rspice_design::parameters::parse_params_string(&swept.params);
        assert_eq!(params["gain"], "2");
        assert_eq!(params["value"], "{rspice_sweep_1}");
        root.components[0].params.clear();
        assert!(resolve(&root).is_err());
    }
}
