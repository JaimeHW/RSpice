//! Resistor, capacitor and inductor cards.
//!
//! A part with a tolerance writes its value as a deck parameter with a
//! `.TOLERANCE` card, which every analysis reads at nominal and a Monte Carlo
//! draws from the part's own band. A resistor's or capacitor's `lser` becomes
//! an inductor in series with its `+` terminal, outside the part and the
//! `rser`, `rpar` and `cpar` the engine expands around it, which it does not
//! read on a resistor or capacitor card itself.

use super::*;
use rspice_design::schematic::tolerance::{
    DISTRIBUTION_KEY, PartTolerance, TOLERANCE_KEY, ToleranceDistribution, part_tolerance,
};
use std::fmt::Write;

/// One multiplier for each physical placement below a master, in its X
/// argument order. The nominal expression stays in the leaf, where its
/// instance overrides, sweeps and local parameters are in scope.
#[derive(Debug)]
struct Route {
    formal: usize,
    path: String,
    part: u64,
    tolerance: PartTolerance,
    /// Available only for a literal in the leaf. A dynamic value must be
    /// resolved at the placement and has no single physical nominal.
    literal: Option<f64>,
}

#[derive(Debug, Default)]
pub(super) struct ToleranceRoutes {
    completed: BTreeMap<String, std::rc::Rc<[Route]>>,
    local: Vec<Route>,
    next_formal: usize,
}

impl ToleranceRoutes {
    fn formal(
        &mut self,
        path: String,
        part: u64,
        tolerance: PartTolerance,
        literal: Option<f64>,
    ) -> String {
        // Distinct names across levels are essential. A statistical
        // expression survives flattening, so p={p} would refer to itself.
        self.next_formal += 1;
        let formal = self.next_formal;
        self.local.push(Route {
            formal,
            path,
            part,
            tolerance,
            literal,
        });
        format!("__rspice_scale_{formal}")
    }

    /// Definitions are emitted leaves first. Reuse their relative routes
    /// each time a parent places a child, including configuration variants.
    pub(super) fn finish_master(&mut self, name: &str, parameters: &mut String) {
        if self.local.is_empty() {
            return;
        }
        if parameters.is_empty() {
            parameters.push_str(" params:");
        }
        for route in &self.local {
            write!(parameters, " __rspice_scale_{}=1", route.formal).unwrap();
        }
        self.completed
            .insert(name.to_owned(), std::mem::take(&mut self.local).into());
    }
}

impl NetlistGenerator<'_> {
    fn tolerance_cards(
        &mut self,
        parameter: &str,
        nominal: &str,
        tolerance: PartTolerance,
        recording: &str,
    ) {
        let distribution = match tolerance.distribution {
            ToleranceDistribution::Gaussian => "GAUSS SIGMA=3",
            ToleranceDistribution::Uniform => "UNIFORM",
        };
        self.lines.push(format!(".param {parameter}={nominal}"));
        self.lines.push(format!(
            ".TOLERANCE {parameter} {} {distribution}{recording}",
            tolerance.percent / 100.0
        ));
    }

    pub(super) fn tolerance_arguments(&mut self, master: &str, instance: &Component) -> String {
        let Some(routes) = self.tolerances.completed.get(master).cloned() else {
            return String::new();
        };
        let mut arguments = String::new();
        for child in routes.iter() {
            let path = format!("{}/{}", instance.name, child.path);
            let parameter = if self.hierarchy_path.is_root() {
                let name =
                    rspice_core::statistical_draws::part_tolerance_parameter(&path, child.part);
                self.lines.push(format!("* {path} tolerance multiplier"));
                let recording = child
                    .literal
                    .map_or_else(String::new, |v| format!(" RSPICE_SCALE={v:e}"));
                self.tolerance_cards(&name, "1", child.tolerance, &recording);
                name
            } else {
                self.tolerances
                    .formal(path, child.part, child.tolerance, child.literal)
            };
            write!(
                arguments,
                " __rspice_scale_{}={{{parameter}}}",
                child.formal
            )
            .unwrap();
        }
        arguments
    }

    pub(super) fn passive_line(
        &mut self,
        component: &Component,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        let mut params = rspice_design::parameters::parse_params_string(&component.params);
        if component.kind == ComponentType::Inductor {
            params.remove("coupled_to");
            params.remove("coupling_factor");
        }
        let tolerance = part_tolerance(&params).unwrap_or_else(|error| {
            self.refuse(
                component,
                format!(
                    "{} '{}': {error}",
                    component.kind.display_name(),
                    component.name
                ),
            );
            None
        });
        params.remove(TOLERANCE_KEY);
        params.remove(DISTRIBUTION_KEY);
        params.remove("lser");

        // A winding on a core is written with its turns on the core, which
        // the core's card reads in place of an inductance; a tolerance on the
        // inductance has nothing to scale.
        let turns = (component.kind == ComponentType::Inductor)
            .then(|| {
                self.core_windings
                    .get(&component.written_element_name().to_ascii_uppercase())
            })
            .flatten()
            .cloned();
        let (mut value, tolerance) = match turns {
            Some(turns) => (turns, None),
            None => (self.stated_value(component)?, tolerance),
        };
        // Only the root makes a draw. Each copy of a master receives a
        // different argument, even when its nominal is a shared variable.
        if let Some(tolerance) = tolerance.filter(|tolerance| tolerance.percent > 0.0) {
            if self.hierarchy_path.is_root() {
                let parameter = format!("__rspice_tol_{}", component.id);
                let owner = rspice_core::statistical_draws::part_tolerance_parameter(
                    &component.name,
                    component.id,
                );
                self.tolerance_cards(
                    &parameter,
                    &value,
                    tolerance,
                    &format!(" RSPICE_PART={owner}"),
                );
                value = format!("{{{parameter}}}");
            } else {
                let nominal = value
                    .strip_prefix('{')
                    .and_then(|v| v.strip_suffix('}'))
                    .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                    .unwrap_or(&value);
                let literal = rspice_results::spice_value::parse_spice_value_checked(nominal).ok();
                let scale = self.tolerances.formal(
                    component.name.clone(),
                    component.id,
                    tolerance,
                    literal,
                );
                value = format!("{{({nominal})*{scale}}}");
            }
        }

        // Parameters the deck card takes are written as authored; only a
        // part whose editor-side keys were peeled off is rewritten.
        let peeled = [
            TOLERANCE_KEY,
            DISTRIBUTION_KEY,
            "lser",
            "coupled_to",
            "coupling_factor",
        ];
        let authored = rspice_design::parameters::parse_params_string(&component.params);
        let params_text = if peeled.iter().any(|key| authored.contains_key(*key)) {
            self.format_params(&rspice_design::parameters::format_params_string(&params))
        } else {
            self.format_params(&component.params)
        };
        let nodes = self.format_nodes(node_names, 2);
        // A model that gives the value has the line to itself.
        if !value.is_empty() {
            value.insert(0, ' ');
        }
        Some(match component.series_inductance() {
            Some(inductor) => {
                let internal = format!("__rspice_part_{}_lser", component.id);
                let negative = nodes.split_once(' ').map_or("0", |(_, negative)| negative);
                let positive = nodes.split_once(' ').map_or(nodes.as_str(), |(p, _)| p);
                self.lines.push(format!(
                    "{} {positive} {internal} {}",
                    inductor.name, inductor.value
                ));
                format!("{instance_name} {internal} {negative}{value}{params_text}")
            }
            None => format!("{instance_name} {nodes}{value}{params_text}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deck(parts: &[(ComponentType, &str, &str, &str)]) -> String {
        let mut state = Schematic::default();
        for (index, (kind, name, value, params)) in parts.iter().enumerate() {
            let mut component =
                Component::new(index as u64 + 1, *kind, Point::new(0, index as i32 * 200));
            component.name = (*name).to_owned();
            component.value = (*value).to_owned();
            component.params = (*params).to_owned();
            state.document_mut_for_test().components.push(component);
        }
        NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture()).generate()
    }

    fn card<'a>(deck: &'a str, head: &str) -> &'a str {
        deck.lines()
            .find(|line| line.starts_with(head))
            .unwrap_or_else(|| panic!("no {head} card in\n{deck}"))
    }

    #[test]
    fn nested_tolerances_reach_each_copy_and_the_run_set_trial_record() {
        use rspice_core::statistical_draws::{DrawKind, DrawOwner, DrawRecorder};
        use rspice_design::library::{Cell, Library, LibraryCatalog, View, ViewType};
        use rspice_design::schematic::component::LibraryCellInstance;
        use rspice_design::schematic::net_label::NetLabel;
        use rspice_simulation_contract::run_set::{
            MonteCarloSetup, SamplingMethod, StatisticalParameter, Variation,
        };

        let mut libraries = LibraryCatalog::default();
        let mut library = Library::new("work");
        for name in ["rc", "stage"] {
            let mut cell = Cell::new(name);
            cell.add_view(View::new("schematic", ViewType::Schematic));
            library.add_cell(cell);
        }
        libraries.add_library(library);
        let mut rc = Schematic::default();
        let doc = rc.document_mut_for_test();
        for (id, kind, name, value, params, nets) in [
            (1, ComponentType::VoltageSource, "V1", "1", "", ["in", "0"]),
            (
                2,
                ComponentType::Resistor,
                "R1",
                "{1k*shared}",
                "tol=5%",
                ["in", "out"],
            ),
            (
                3,
                ComponentType::Capacitor,
                "C1",
                "1u",
                "tol=10% tol_dist=uniform",
                ["out", "0"],
            ),
            (
                4,
                ComponentType::Resistor,
                "R2",
                "1k",
                "tol=0",
                ["out", "0"],
            ),
        ] {
            let mut part = Component::new(id, kind, Point::new(0, id as i32 * 400))
                .with_name_value(name, value);
            part.params = params.to_owned();
            for ((_, point), net) in part.terminal_positions().into_iter().zip(nets) {
                doc.net_labels
                    .push(NetLabel::new(10 + doc.net_labels.len() as u64, point, net));
            }
            doc.components.push(part);
        }
        let cell = |id: u64, name: &str, master: &str| {
            let mut binding = LibraryCellInstance::new("work", master, "schematic");
            binding.bind_interface(&[]);
            Component::new(
                id,
                ComponentType::CellInstance,
                Point::new(0, id as i32 * 400),
            )
            .with_library_cell(binding)
            .with_name_value(name, master)
        };
        let mut stage = Schematic::default();
        stage
            .document_mut_for_test()
            .components
            .push(cell(1, "Xrc", "rc"));
        let mut top = Schematic::default();
        top.document_mut_for_test()
            .components
            .extend([cell(1, "XA", "stage"), cell(2, "XB", "stage")]);
        let buffers = HashMap::from([
            (CellViewRef::new("work", "rc", "schematic").key(), rc),
            (CellViewRef::new("work", "stage", "schematic").key(), stage),
            ("user/top/schematic".to_owned(), top.clone()),
        ]);
        let hierarchy = HierarchySource::from_workspace(&libraries, &buffers);
        let generated =
            generate_netlist_hierarchical(&top, &[], &hierarchy, &NetlistSourceData::fixture());
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        let deck = generated.netlist;
        assert_eq!(deck.matches(".TOLERANCE ").count(), 4, "{deck}");
        assert_eq!(deck.matches(".subckt ").count(), 2, "{deck}");
        let sample = |trial, variation, method, shared: bool| {
            let mut setup = MonteCarloSetup {
                variation,
                method,
                ..Default::default()
            };
            if shared {
                setup.parameters.push(StatisticalParameter {
                    id: "factor".to_owned(),
                    parameter: "shared".to_owned(),
                    model: None,
                    file: String::new(),
                    distribution: Default::default(),
                    sigma: 5.0,
                    percent: true,
                    varies_in: Default::default(),
                });
            }
            let lines = if trial == 0 {
                String::new()
            } else {
                crate::monte_carlo::trial_lines(&setup, trial).unwrap()
            };
            let mut source = deck
                .lines()
                .filter(|line| !line.eq_ignore_ascii_case(".end"))
                .collect::<Vec<_>>()
                .join("\n");
            source.push_str(&format!("\n.param shared=1\n{lines}\n.end\n"));
            let draws = DrawRecorder::new();
            let _guard = draws.install();
            let circuit = rspice_core::Netlist::parse(&source)
                .unwrap_or_else(|error| panic!("{error}\n{source}"));
            let dc = rspice_core::Engine::default()
                .run_dc_op(&circuit)
                .unwrap_or_else(|error| panic!("{error}\n{source}"));
            let outputs = ["XA", "XB"].map(|instance| {
                let i = dc
                    .node_names
                    .iter()
                    .position(|name| {
                        let name = name.to_ascii_uppercase();
                        name.contains(instance) && name.contains("OUT")
                    })
                    .unwrap_or_else(|| panic!("{:?}\n{source}", dc.node_names));
                dc.node_voltages[i]
            });
            (outputs, draws.take())
        };
        // A low discrepancy design pads mismatch dimensions with a Latin
        // hypercube. Placing a passive in a master does not change this.
        assert_eq!(
            sample(3, Variation::Both, SamplingMethod::LowDiscrepancy, false),
            sample(3, Variation::Both, SamplingMethod::LatinHypercube, false)
        );
        let solve = |trial, variation| sample(trial, variation, SamplingMethod::Random, false);
        let (nominal, empty) = solve(0, Variation::Both);
        assert!(empty.draws.is_empty());
        assert!((nominal[0] - 0.5).abs() < 1e-8);
        assert_eq!(solve(3, Variation::Process).0, nominal);
        let (values, draws) = solve(3, Variation::Both);
        assert_eq!(solve(3, Variation::Mismatch), (values, draws.clone()));
        assert_eq!(draws.draws.len(), 4);
        assert_ne!(values[0], values[1]);
        assert_ne!(values, solve(4, Variation::Both).0);
        // A shared process variable varies once and multiplies each
        // placement's nominal without perturbing its independent draw.
        let (combined, all) = sample(3, Variation::Both, SamplingMethod::Random, true);
        assert_eq!(all.draws.len(), 5);
        let process = all
            .draws
            .iter()
            .find(|draw| draw.quantity.kind == DrawKind::Process)
            .unwrap();
        assert_ne!(process.value, 1.0);
        for ((instance, out), varied) in ["XA", "XB"].into_iter().zip(values).zip(combined) {
            let draw = draws
                .draws
                .iter()
                .find(|draw| {
                    draw.quantity.owner == DrawOwner::Instance(format!("{instance}/Xrc/R1"))
                })
                .unwrap();
            assert_eq!(draw.quantity.kind, DrawKind::Tolerance);
            assert_eq!(draw.quantity.parameter, "multiplier");
            let capacitor = draws
                .draws
                .iter()
                .find(|draw| {
                    draw.quantity.owner == DrawOwner::Instance(format!("{instance}/Xrc/C1"))
                })
                .unwrap();
            assert_eq!(capacitor.quantity.parameter, "value");
            assert_eq!(capacitor.quantity.nominal, 1e-6);
            assert!((0.9e-6..=1.1e-6).contains(&capacitor.value));
            assert!(all.draws.contains(draw));
            assert!((varied - 1.0 / (1.0 + process.value * draw.value)).abs() < 1e-8);
            assert!(
                (out - 1.0 / (1.0 + draw.value)).abs() < 1e-8,
                "{instance} {out} {draw:?}\n{deck}"
            );
        }
    }

    #[test]
    fn a_toleranced_part_writes_a_nominal_parameter_and_its_tolerance_card() {
        let deck = deck(&[
            (ComponentType::Resistor, "R1", "1k", "tol=5% tc1=0.001"),
            (
                ComponentType::Capacitor,
                "C1",
                "159n",
                "tol=10 tol_dist=uniform",
            ),
            (ComponentType::Inductor, "L1", "1u", "tol=0"),
        ]);
        assert!(deck.contains("\n.param __rspice_tol_1=1k\n"), "{deck}");
        assert!(deck.contains("\n.TOLERANCE __rspice_tol_1 0.05 GAUSS SIGMA=3 RSPICE_PART="));
        assert!(card(&deck, "R1 ").ends_with(" {__rspice_tol_1} tc1=0.001"));
        assert!(deck.contains("\n.TOLERANCE __rspice_tol_2 0.1 UNIFORM RSPICE_PART="));
        assert!(card(&deck, "C1 ").ends_with(" {__rspice_tol_2}"));
        // A zero tolerance is a nominal part and writes no statistic.
        assert!(card(&deck, "L1 ").ends_with(" 1u"));
        assert!(!deck.contains("__rspice_tol_3"));
        let parsed = rspice_core::Netlist::parse(&deck).unwrap();
        assert_eq!(
            parsed.options.part_tolerances[0].physical,
            Some(("R1".to_owned(), 1.0))
        );
        assert_eq!(
            parsed.options.part_tolerances[1].physical,
            Some(("C1".to_owned(), 1.0))
        );
        let stated = parsed
            .options
            .part_tolerances
            .iter()
            .map(|tolerance| (tolerance.parameter.as_str(), tolerance.relative))
            .collect::<Vec<_>>();
        assert_eq!(stated, [("__RSPICE_TOL_1", 0.05), ("__RSPICE_TOL_2", 0.1)]);
    }

    #[test]
    fn a_resistor_series_inductance_sits_outside_its_parallel_capacitance() {
        let deck = deck(&[(ComponentType::Resistor, "R1", "50", "cpar=0.2p lser=1.5n")]);
        let inductor = card(&deck, "L__RSPICE_PART_1_LSER ");
        let resistor = card(&deck, "R1 ");
        let fields = |line: &str| {
            line.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let (inductor, resistor) = (fields(inductor), fields(resistor));
        assert_eq!(inductor[2], "__rspice_part_1_lser");
        assert_eq!(inductor[3], "1.5n");
        assert_eq!(resistor[1], "__rspice_part_1_lser");
        assert_eq!(resistor[3..], ["50", "cpar=0.2p"]);
        // The engine writes the capacitance across the resistor alone.
        let parsed = rspice_core::Netlist::parse(&deck).unwrap();
        let cpar = parsed
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("CR1#PAR"))
            .expect("the engine expands cpar");
        assert!(cpar.nodes[0].eq_ignore_ascii_case("__rspice_part_1_lser"));
    }

    /// A deck of parts, each terminal tied to its net by a label.
    fn wired_deck(parts: &[(ComponentType, &str, &str, &str, [&str; 2])]) -> String {
        use rspice_design::schematic::net_label::NetLabel;

        let mut state = Schematic::default();
        let document = state.document_mut_for_test();
        for (index, (kind, name, value, params, nets)) in parts.iter().enumerate() {
            let mut component =
                Component::new(index as u64 + 1, *kind, Point::new(0, index as i32 * 400));
            component.name = (*name).to_owned();
            component.value = (*value).to_owned();
            component.params = (*params).to_owned();
            for (terminal, ((_, point), net)) in component
                .terminal_positions()
                .into_iter()
                .zip(nets)
                .enumerate()
            {
                let id = 100 + 10 * index as u64 + terminal as u64;
                document.net_labels.push(NetLabel::new(id, point, *net));
            }
            document.components.push(component);
        }
        NetlistGenerator::new(&state, crate::netlist_gen::NetlistSourceData::fixture()).generate()
    }

    /// A capacitor's series inductance is written in series with it, and
    /// the run sees it: above the series resonance a 1 uF capacitor with
    /// 100 nH of ESL behind 50 Ohm is an inductor, where without it it is a
    /// short.
    #[test]
    fn a_capacitor_series_inductance_reaches_the_deck_and_the_run() {
        let rc = |capacitor_params: &str| {
            wired_deck(&[
                (ComponentType::VoltageSource, "V1", "AC 1", "", ["in", "0"]),
                (ComponentType::Resistor, "R1", "50", "", ["in", "out"]),
                (
                    ComponentType::Capacitor,
                    "C1",
                    "1u",
                    capacitor_params,
                    ["out", "0"],
                ),
            ])
        };
        let with_esl = rc("rser=10m lser=100n");
        let inductor = card(&with_esl, "L__RSPICE_PART_3_LSER ")
            .split_whitespace()
            .collect::<Vec<_>>();
        let capacitor = card(&with_esl, "C1 ")
            .split_whitespace()
            .collect::<Vec<_>>();
        assert!(inductor[1].eq_ignore_ascii_case("out"), "{with_esl}");
        assert_eq!(inductor[2], "__rspice_part_3_lser");
        assert_eq!(inductor[3], "100n");
        assert_eq!(capacitor[1], "__rspice_part_3_lser");
        assert_eq!(capacitor[3..], ["1u", "rser=10m"], "{with_esl}");

        let frequency = 10e6;
        let magnitude = |deck: &str| {
            let parsed =
                rspice_core::Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
            let ac = rspice_core::engine::Engine::default()
                .run_ac(&parsed, &[frequency])
                .expect("AC solves");
            let index = ac[0]
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .expect("node out");
            ac[0].voltages[index].norm()
        };
        let omega = 2.0 * std::f64::consts::PI * frequency;
        let reactance = omega * 100e-9 - 1.0 / (omega * 1e-6);
        let expected = 0.01f64.hypot(reactance) / 50.01f64.hypot(reactance);
        let measured = magnitude(&with_esl);
        assert!(
            (measured - expected).abs() < 1e-3 * expected,
            "{measured} against {expected}"
        );
        assert!(
            magnitude(&rc("rser=10m")) < 1e-3,
            "without its ESL the capacitor shorts the output"
        );
    }
}
