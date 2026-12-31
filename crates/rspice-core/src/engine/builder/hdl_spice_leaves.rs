//! SPICE leaves inside an HDL hierarchy: Verilog-AMS on top.
//!
//! A design may instantiate a deck `.subckt`, a device a deck model card
//! makes, or Verilog-AMS LRM 2.4 Annex E's `resistor`, `capacitor` and
//! `inductor`. The compiler takes the deck's cells as a table
//! ([`hdl_external_cells`]) and lists each leaf of a compiled design with the
//! nets it connects. Once the deck's HDL is compiled, every leaf becomes a
//! card at deck scope named `<instance>.<path>`: on the X-card's own nodes for
//! the root's ports, and on `<instance>.<net>` for a net inside the design,
//! which is the analog half's internal node of that name when it has one. The
//! deck is then built once more with those cards in it, so the flattener
//! expands them as it expands any card, scoped models included, and every
//! later stage sees ordinary deck elements.
//!
//! A discrete port of the design on such a node, and one an in-design
//! discipline boundary exposes, is an event port of the host on that node
//! ([`hoisted_node`]), which `mixed_boundaries` converts as it converts a
//! deck-level port.

use crate::netlist::{Element, ElementKind, Netlist};
use crate::{ElaborationError, ElaborationErrorKind, SimulationError};
use rspice_veriloga::ExternalCell;
use rspice_veriloga::canonical_ir::{CanonicalIrArtifact, HirExternalLeaf, HirExternalNet};

/// A device a model card makes: its element letter, terminals and the
/// instance parameters a design may override.
struct ModelDevice {
    letter: char,
    ports: &'static [&'static str],
    parameters: &'static [&'static str],
}

fn model_device(model_type: &str) -> Option<ModelDevice> {
    let (letter, ports, parameters): (char, &[&str], &[&str]) =
        match model_type.to_ascii_lowercase().as_str() {
            "d" => ('d', &["a", "c"], &["area", "m"]),
            "npn" | "pnp" => ('q', &["c", "b", "e"], &["area", "m"]),
            "nmos" | "pmos" => (
                'm',
                &["d", "g", "s", "b"],
                &["w", "l", "m", "nf", "ad", "as", "pd", "ps"],
            ),
            "njf" | "pjf" => ('j', &["d", "g", "s"], &["area", "m"]),
            "sw" => ('s', &["p", "n", "cp", "cn"], &["m"]),
            _ => return None,
        };
    Some(ModelDevice {
        letter,
        ports,
        parameters,
    })
}

/// Candidate string parameters for provider-backed inputs. A compile reads a
/// candidate only if the named module actually uses that parameter as a file.
/// Sort and deduplicate so instance order does not affect source identity.
pub fn hdl_string_overrides(netlist: &Netlist) -> rspice_veriloga::SpectrumParameters {
    let mut result = Vec::new();
    // Most decks have no string overrides. Build the lookup tables once,
    // only on the first string. An X card can name a .model whose type is
    // itself a deck alias for an explicitly selected HDL module.
    let maps = std::cell::OnceCell::new();
    let mut add = |master: &str, name: &str, value: &str| {
        let (cards, aliases) = maps.get_or_init(|| {
            let cards: rustc_hash::FxHashMap<_, _> = netlist
                .models
                .iter()
                .map(|model| {
                    (
                        model.name.to_ascii_lowercase(),
                        model.model_type.to_ascii_lowercase(),
                    )
                })
                .collect();
            let aliases: rustc_hash::FxHashMap<_, _> = netlist
                .veriloga_includes
                .iter()
                .filter_map(|include| {
                    Some((
                        include.model_name.as_ref()?.to_ascii_lowercase(),
                        include.selected_module.as_ref()?.to_ascii_lowercase(),
                    ))
                })
                .collect();
            (cards, aliases)
        });
        let master = master.to_ascii_lowercase();
        let module = cards.get(&master).unwrap_or(&master);
        let module = aliases.get(module).unwrap_or(module);
        result.push((module.clone(), name.to_owned(), value.to_owned()));
    };
    let names = netlist.possible_names();
    let mut gather = |element: &Element| {
        if let ElementKind::Subcircuit {
            subckt_name,
            params,
        } = &element.kind
        {
            for (name, value) in params {
                if let crate::netlist::ParametricValue::String(text) = value {
                    for master in names.masters(subckt_name) {
                        add(master, name, text);
                    }
                }
            }
        }
    };
    netlist.elements.iter().for_each(&mut gather);
    let mut pending = netlist.subcircuits.iter().collect::<Vec<_>>();
    while let Some(subckt) = pending.pop() {
        subckt.elements().for_each(&mut gather);
        pending.extend(&subckt.nested_subcircuits);
    }
    for model in &netlist.models {
        for (name, value) in &model.string_params {
            add(&model.model_type, name, value);
        }
    }
    result.into()
}

/// The cells `netlist` offers a design: its `.subckt`s, then the model cards
/// whose devices a design may instantiate. A name both declare is the
/// subcircuit's.
///
/// The builder gives this table to every HDL compile of the deck. A caller
/// that compiles a deck's HDL ahead of the build, as a sealed project runtime
/// is, gives the compiler the same table
/// (`rspice_veriloga::CompilerOptions::external_cells`), so a design that
/// instantiates the deck's cells compiles there too.
pub fn hdl_external_cells(netlist: &Netlist) -> Vec<ExternalCell> {
    let mut cells: Vec<ExternalCell> = netlist
        .subcircuits
        .iter()
        .map(|subckt| ExternalCell {
            name: subckt.name.clone(),
            ports: subckt.ports.clone(),
            parameters: subckt
                .params
                .iter()
                .map(|(name, _)| name)
                .chain(subckt.expr_params.iter().map(|(name, _)| name))
                .cloned()
                .collect(),
        })
        .collect();
    // A deck library may hold thousands of model cards; look names up rather
    // than scanning every cell for each card.
    let mut names: rustc_hash::FxHashSet<String> = cells
        .iter()
        .map(|cell| cell.name.to_ascii_lowercase())
        .collect();
    for model in &netlist.models {
        let Some(device) = model_device(&model.model_type) else {
            continue;
        };
        if !names.insert(model.name.to_ascii_lowercase()) {
            continue;
        }
        cells.push(ExternalCell {
            name: model.name.clone(),
            ports: device.ports.iter().map(|port| (*port).to_owned()).collect(),
            parameters: device
                .parameters
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        });
    }
    cells
}

/// The value of each min:typ:max expression a run configured by `config`
/// keeps in its HDL (`--hdl-delay-select`, else the deck's `.options
/// hdl_delay_select`, as [`crate::resolve_simulation_config`] resolves
/// them), as the compiler spells it.
///
/// The builder compiles every HDL source of the deck under this selection. A
/// caller that compiles a deck's HDL ahead of the build, as a sealed project
/// runtime is, compiles it under the same selection
/// (`rspice_veriloga::CompilerOptions::delay_select`) and registers the
/// runtime under it.
pub fn hdl_delay_select(
    config: &crate::config::SimulationConfig,
) -> rspice_veriloga::canonical_ir::digital::DigitalDelaySelect {
    crate::xspice::verilog::compiler_delay_select(config.hdl.delay_select)
}

/// The resolution a plain `wreal` takes in the HDL of `netlist`, its
/// `.options wreal_resolution`, as the compiler spells it.
///
/// The builder compiles every HDL source of the deck under this resolution. A
/// caller that compiles a deck's HDL ahead of the build, as a sealed runtime
/// is, compiles it under the same one
/// (`rspice_veriloga::CompilerOptions::wreal_resolution`).
pub fn hdl_wreal_resolution(
    netlist: &Netlist,
) -> rspice_veriloga::canonical_ir::digital::DigitalRealResolution {
    super::veriloga_sources::wreal_resolution(netlist.options.wreal_resolution)
}

/// The node name a leaf port or a hoisted port of `element`'s design lands on.
pub(super) fn node_name(
    element: &Element,
    artifact: &CanonicalIrArtifact,
    net: &HirExternalNet,
) -> Option<String> {
    match net {
        HirExternalNet::Ground => Some("0".to_owned()),
        HirExternalNet::Port(port) => {
            let first: usize = super::mixed_modules::port_node_widths(artifact)
                .take(usize::from(*port))
                .sum();
            element.nodes.get(first).cloned()
        }
        HirExternalNet::Net(name) => Some(format!("{}.{name}", element.name)),
    }
}

/// The circuit node a hoisted port of `element`'s design lands on.
pub(super) fn hoisted_node(
    circuit: &mut crate::CircuitData,
    element: &Element,
    artifact: &CanonicalIrArtifact,
    net: &HirExternalNet,
) -> Option<usize> {
    let name = node_name(element, artifact, net)?;
    Some(if name == "0" {
        0
    } else {
        circuit.get_or_create_node(&name)
    })
}

/// The nets inside `element`'s design that its leaves and hoisted ports name,
/// folded as the deck's own nets are. They are the design's, so the analog
/// half's internal node of the same name is the same net, not a collision.
pub(super) fn design_nets(
    element: &Element,
    artifact: &CanonicalIrArtifact,
) -> std::collections::HashSet<String> {
    artifact
        .hir
        .external_leaves
        .iter()
        .flat_map(|leaf| leaf.connections.iter())
        .chain(artifact.hir.hoisted_ports.iter().flat_map(|port| {
            std::iter::once(&port.net)
                .chain(port.supply_sensitivity.as_ref())
                .chain(port.ground_sensitivity.as_ref())
        }))
        .filter_map(|net| match net {
            HirExternalNet::Net(name) => Some(super::canonical_observable_name(&format!(
                "{}.{name}",
                element.name
            ))),
            _ => None,
        })
        .collect()
}

/// `netlist` with every leaf of the designs its HDL X-cards bind as a card
/// at deck scope, or `None` when no design has a leaf. `design` names the
/// compiled design an X-card's master binds, if any.
///
/// A caller may re-enter elaboration while it owns this result. Keep the
/// additional deck off that frame. Even the common no-leaf path otherwise
/// reserves space for several full decks in an unoptimized build.
pub(super) fn deck_with_leaves(
    netlist: &Netlist,
    flat_elements: &[Element],
    design: impl Fn(&str) -> Option<std::sync::Arc<CanonicalIrArtifact>>,
) -> Result<Option<Box<Netlist>>, SimulationError> {
    let mut lines = String::new();
    let mut names = Vec::new();
    for element in flat_elements {
        let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
            continue;
        };
        let Some(artifact) = design(subckt_name) else {
            continue;
        };
        if artifact.hir.external_leaves.is_empty() {
            continue;
        }
        let declared: usize = super::mixed_modules::port_node_widths(&artifact).sum();
        if element.nodes.len() != declared {
            // The instance itself refuses its node count, by name, later.
            continue;
        }
        for leaf in &artifact.hir.external_leaves {
            let name = format!("{}.{}", element.name, leaf.instance);
            let nodes = leaf
                .connections
                .iter()
                .map(|net| node_name(element, &artifact, net))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    refuse(&name, &leaf.cell, "names a port its design does not have")
                })?;
            lines.push_str(&card(netlist, leaf, names.len(), &nodes, &name)?);
            lines.push('\n');
            names.push((name, nodes));
        }
    }
    if names.is_empty() {
        return Ok(None);
    }
    let parsed = crate::netlist::parse_netlist(&format!("* SPICE leaves\n{lines}.end\n")).map_err(
        |error| {
            SimulationError::Netlist(format!(
                "the SPICE leaves of the deck's HDL designs: {error}"
            ))
        },
    )?;
    if parsed.elements.len() != names.len() {
        return Err(SimulationError::Netlist(format!(
            "the SPICE leaves of the deck's HDL designs read as {} cards, not {}",
            parsed.elements.len(),
            names.len()
        )));
    }
    let mut deck = netlist.clone();
    deck.elements
        .extend(
            parsed
                .elements
                .into_iter()
                .zip(names)
                .map(|(mut element, (name, nodes))| {
                    element.name = name;
                    // The parser folds node names, and a net inside the
                    // design is the analog half's internal node, which keeps
                    // the instance's own spelling (`X1.inner`). The leaf
                    // takes that spelling back, so both are one node.
                    for (parsed, spelled) in element.nodes.iter_mut().zip(nodes) {
                        if parsed.eq_ignore_ascii_case(&spelled) {
                            *parsed = spelled;
                        }
                    }
                    element
                }),
        );
    Ok(Some(Box::new(deck)))
}

/// One leaf as a SPICE card, named `<letter>__rspice_leaf<ordinal>` until the
/// caller gives it its hierarchical name.
fn card(
    netlist: &Netlist,
    leaf: &HirExternalLeaf,
    ordinal: usize,
    nodes: &[String],
    name: &str,
) -> Result<String, SimulationError> {
    let nodes = nodes.join(" ");
    let parameters = |leaf: &HirExternalLeaf| {
        leaf.parameters
            .iter()
            .map(|(parameter, value)| format!(" {parameter}={value:e}"))
            .collect::<String>()
    };
    if let Some(subckt) = netlist
        .subcircuits
        .iter()
        .find(|subckt| subckt.name.eq_ignore_ascii_case(&leaf.cell))
    {
        return Ok(format!(
            "x__rspice_leaf{ordinal} {nodes} {}{}",
            subckt.name,
            parameters(leaf)
        ));
    }
    let primitive = match leaf.cell.as_str() {
        "resistor" => Some(('r', "r")),
        "capacitor" => Some(('c', "c")),
        "inductor" => Some(('l', "l")),
        _ => None,
    };
    if let Some((letter, parameter)) = primitive {
        let (_, value) = leaf
            .parameters
            .iter()
            .find(|(name, _)| name == parameter)
            .ok_or_else(|| {
                refuse(
                    name,
                    &leaf.cell,
                    format!("needs its value, `{parameter}`, which the design does not give"),
                )
            })?;
        return Ok(format!("{letter}__rspice_leaf{ordinal} {nodes} {value:e}"));
    }
    let model = netlist
        .models
        .iter()
        .find(|model| model.name.eq_ignore_ascii_case(&leaf.cell))
        .and_then(|model| Some((model, model_device(&model.model_type)?)))
        .ok_or_else(|| refuse(name, &leaf.cell, "names a cell this deck does not declare"))?;
    Ok(format!(
        "{}__rspice_leaf{ordinal} {nodes} {}{}",
        model.1.letter,
        model.0.name,
        parameters(leaf)
    ))
}

fn refuse(instance: &str, cell: &str, detail: impl Into<String>) -> SimulationError {
    ElaborationError::new(ElaborationErrorKind::UnknownModule, detail)
        .instance(instance)
        .module(cell)
        .into()
}
