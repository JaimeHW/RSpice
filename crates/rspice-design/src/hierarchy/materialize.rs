//! Authoritative schematic and retained-source binding materialization.

use super::*;
use crate::schematic::interface_repair::{same_terminal_contract, stale_instance_refusal};

pub(super) fn is_project_virtual_source_path(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|value| value.starts_with("__rspice_project__/"))
}

pub(super) fn materialize_schematic_binding(
    instance: &str,
    placed: &LibraryCellInstance,
    (library, cell, view): (&Library, &Cell, &View),
    reference: &CellViewRef,
    schematic: &SchematicDocument,
) -> Result<LibraryCellInstance, String> {
    let ports = schematic.interface_ports();
    let authoritative = ports
        .iter()
        .map(|port| port.name.as_str())
        .collect::<Vec<_>>();
    if !placed.terminal_order.is_empty()
        && !same_terminal_contract(&placed.terminal_order, &authoritative)
    {
        return Err(stale_instance_refusal(
            instance,
            &reference.cell,
            &placed.terminal_order,
            &authoritative,
        ));
    }
    let mut materialized =
        LibraryCellInstance::new(&reference.library, &reference.cell, &reference.view);
    // The master's parameter contract, by the rule a source view binds:
    // without it every override passed through unchecked, under a warning
    // that the master declared none.
    materialized.declare_parameters(current_parameter_order(library, cell, view)?);
    materialized.bind_interface(&ports);
    Ok(materialized)
}

/// What a source view runs: where the deck reads its master from, and the
/// project bundle it is, when it is one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceViewSource {
    /// The file, or the project source key, the master is read from.
    pub path: PathBuf,
    /// The project bundle a Verilog-A view runs. A Verilog-A view has no
    /// other source.
    pub project_veriloga: Option<ConfigurationVerilogABinding>,
}

/// The source a source view runs, by the one rule netlisting binds it with.
///
/// A Verilog, Verilog-A or Verilog-AMS view runs the project bundle it owns,
/// and nothing else: a view without one has nothing to run, whatever path it
/// names. Any other source view runs the file it or its cell names. The
/// component shelf asks this same question before it calls a view ready to
/// place, so a cell it offers is one the netlister can bind.
pub fn source_view_source(
    library: &Library,
    cell: &Cell,
    view: &View,
    project_id: ProjectId,
    project_sources: &ProjectSourceRegistry,
    libraries: &LibraryCatalog,
) -> Result<SourceViewSource, String> {
    if view.view_type.is_hdl_source() {
        let reference = CellViewRef::new(&library.name, &cell.name, &view.name);
        let binding =
            project_veriloga_binding_for_view(project_id, project_sources, libraries, &reference)?;
        return Ok(SourceViewSource {
            path: PathBuf::from(binding.source_key()),
            project_veriloga: Some(binding),
        });
    }
    let path = view
        .file_path
        .clone()
        .or_else(|| metadata_source_path(&view.metadata).map(Path::to_path_buf))
        .or_else(|| metadata_source_path(&cell.metadata).map(Path::to_path_buf))
        .ok_or_else(|| {
            format!(
                "authoritative source view {}/{}/{} has no source identity",
                library.name, cell.name, view.name
            )
        })?;
    Ok(SourceViewSource {
        path,
        project_veriloga: None,
    })
}

/// `instance` is the name the refusal of a placement that no longer
/// matches the view calls it by.
pub fn materialize_authoritative_source_binding(
    instance: &str,
    placed: &LibraryCellInstance,
    (library, cell, view): (&Library, &Cell, &View),
    project_id: ProjectId,
    project_sources: &ProjectSourceRegistry,
    libraries: &LibraryCatalog,
) -> Result<LibraryCellInstance, String> {
    let SourceViewSource {
        path: source_path,
        project_veriloga,
    } = source_view_source(library, cell, view, project_id, project_sources, libraries)?;
    let ports = source_view_ports(cell, view).ok_or_else(|| {
        format!(
            "authoritative source view {}/{}/{} has no terminal contract",
            library.name, cell.name, view.name
        )
    })?;
    let terminal_order = ports
        .iter()
        .map(|port| port.name.as_str())
        .collect::<Vec<_>>();
    if !placed.terminal_order.is_empty()
        && !same_terminal_contract(&placed.terminal_order, &terminal_order)
    {
        let mut refusal = stale_instance_refusal(
            instance,
            &cell.name,
            &placed.terminal_order,
            &terminal_order,
        );
        // A drawn symbol follows its module only through Update symbol, so
        // an HDL view's refusal names that step too.
        if view.view_type.is_hdl_source() {
            refusal.push_str(&format!(
                " If {}'s symbol does not show the change yet, run Update symbol on it first.",
                cell.name
            ));
        }
        return Err(refusal);
    }
    let mut materialized = LibraryCellInstance::new(&library.name, &cell.name, &view.name);
    materialized.source_path = Some(source_path);
    materialized.module_name = project_veriloga
        .as_ref()
        .map(|binding| binding.netlist_alias().to_owned())
        .or_else(|| {
            metadata_value(
                [&view.metadata, &cell.metadata],
                &[
                    "veriloga.module",
                    "netlist.model",
                    "netlist.master",
                    "netlist.module",
                    "model.family",
                ],
            )
        });
    if let Some(binding) = project_veriloga.as_ref() {
        materialized.set_source_module(binding.selected_module());
    }
    materialized.netlist_template = metadata_value(
        [&view.metadata, &cell.metadata],
        &["netlist.template", "netlist_template"],
    );
    materialized.model_card = placed.model_card.clone();
    materialized.model_section = metadata_value(
        [&view.metadata, &cell.metadata],
        &["netlist.section", "model.section"],
    );
    materialized.reference_prefix = metadata_value(
        [&view.metadata, &cell.metadata],
        &["reference.prefix", "reference_prefix"],
    );
    materialized.declare_parameters(current_parameter_order(library, cell, view)?);
    materialized.bind_interface(&ports);
    Ok(materialized)
}

/// The allowlist an instance of `view` binds now, by the rule placement used:
/// the master's current contract, never the copy the placement took, so a
/// parameter its module gained after the instance was placed is accepted.
fn current_parameter_order(
    library: &Library,
    cell: &Cell,
    view: &View,
) -> Result<Option<Vec<String>>, String> {
    crate::library::metadata::instance_parameter_order(cell, view).map_err(|error| {
        format!(
            "{}/{}/{} has an invalid parameter contract: {error}",
            library.name, cell.name, view.name
        )
    })
}

pub fn project_veriloga_binding_for_view(
    project_id: ProjectId,
    project_sources: &ProjectSourceRegistry,
    libraries: &LibraryCatalog,
    reference: &CellViewRef,
) -> Result<ConfigurationVerilogABinding, String> {
    let library = find_library(libraries, &reference.library).ok_or_else(|| {
        format!(
            "project Verilog-A source owner {} has no authoritative library",
            reference.display_path()
        )
    })?;
    let cell = find_cell(library, &reference.cell).ok_or_else(|| {
        format!(
            "project Verilog-A source owner {} has no authoritative cell",
            reference.display_path()
        )
    })?;
    let view = find_view(cell, &reference.view).ok_or_else(|| {
        format!(
            "project Verilog-A source owner {} has no authoritative view",
            reference.display_path()
        )
    })?;
    if !view.view_type.is_hdl_source() {
        return Err(format!(
            "project source owner {} is not a Verilog, Verilog-A or Verilog-AMS view",
            reference.display_path()
        ));
    }
    let owner = ProjectSourceOwner::cell_view(reference.clone());
    let bundle = project_sources.bundle_for_owner(&owner).ok_or_else(|| {
        format!(
            "Verilog-A view {} has no project-owned source bundle",
            reference.display_path()
        )
    })?;
    let selected_module = view
        .metadata
        .get("veriloga.module")
        .or_else(|| view.metadata.get("netlist.module"))
        .or_else(|| cell.metadata.get("veriloga.module"))
        .or_else(|| cell.metadata.get("netlist.module"))
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!(
                "Verilog-A view {} has no explicit module binding",
                reference.display_path()
            )
        })?
        .to_owned();
    let source_key = crate::project_sources::project_veriloga_bundle_source_key(
        project_id,
        bundle,
        &selected_module,
    )
    .map_err(|error| error.to_string())?;
    let netlist_alias =
        crate::project_sources::project_veriloga_bundle_alias(bundle, &selected_module)
            .map_err(|error| error.to_string())?;
    Ok(ConfigurationVerilogABinding {
        source_bundle_id: bundle.id(),
        source_closure_digest: bundle.closure_digest(),
        selected_module,
        source_key,
        netlist_alias,
    })
}

/// The pins one source view declares, as resolution binds them: the view's
/// own terminal contract, else its cell's. `None` when neither states one.
pub fn source_view_ports(cell: &Cell, view: &View) -> Option<Vec<PortSpec>> {
    metadata_terminal_ports(&view.metadata).or_else(|| metadata_terminal_ports(&cell.metadata))
}

/// The pins a placement connects, in the order it places them, with the
/// direction each was placed with where the placement kept one; a pin whose
/// direction it did not keep states none.
pub(super) fn placed_ports(binding: Option<&LibraryCellInstance>) -> Vec<PortSpec> {
    let Some(binding) = binding else {
        return Vec::new();
    };
    binding.interface().unwrap_or_else(|| {
        binding
            .terminal_order
            .iter()
            .map(|name| PortSpec {
                name: name.clone(),
                direction: crate::schematic::port::PortDirection::InOut,
            })
            .collect()
    })
}

/// The terminal contract a source view or its cell states, in order, with
/// each port's direction where the contract states one.
pub(super) fn metadata_terminal_ports(metadata: &HashMap<String, String>) -> Option<Vec<PortSpec>> {
    let ports = crate::library::metadata::decode_port_list(
        crate::library::metadata::metadata_port_list(metadata)?,
    );
    (!ports.is_empty()).then_some(ports)
}

/// The first value any of these metadata maps states for any of these keys.
///
/// Maps are read in order and, within a map, keys in order, so a caller
/// spells precedence by argument order: the view's own metadata before the
/// cell it instantiates, the canonical key before the legacy spelling it
/// replaced.
///
/// A key present with a blank value is not a value. This metadata arrives
/// from imported libraries and hand-edited cells, where clearing a field is
/// how an author removes it, so a blank `netlist.template` falls through to
/// `netlist_template` rather than shadowing it. The result is trimmed for the
/// same reason: surrounding whitespace was never part of what was written.
///
/// The Models & PDKs symbol-contract table used to carry its own copy of
/// this, which read the keys in the same order but kept the untrimmed text.
pub fn metadata_value<const N: usize>(
    maps: [&HashMap<String, String>; N],
    keys: &[&str],
) -> Option<String> {
    maps.into_iter()
        .flat_map(|metadata| keys.iter().filter_map(|key| metadata.get(*key)))
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(super) fn metadata_source_path(metadata: &HashMap<String, String>) -> Option<&Path> {
    metadata
        .get("netlist.source_path")
        .or_else(|| metadata.get("veriloga.source_path"))
        .filter(|path| !path.trim().is_empty())
        .map(Path::new)
}

pub(super) fn hierarchy_identity(reference: &CellViewRef) -> String {
    reference.key().to_ascii_lowercase()
}

pub(super) fn hierarchy_display_path(reference: &CellViewRef) -> String {
    format!("{}/{}", reference.library, reference.cell)
}

/// The views an instance was searched for, as a sentence names them:
/// `spice`, `schematic or spice`, `schematic, extracted or spice`.
pub(super) fn view_alternatives(views: &[String]) -> String {
    match views {
        [] => "executable".to_owned(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

pub(super) fn hierarchy_view_search_order(requested: &str, is_root: bool) -> Vec<String> {
    let requested = if requested.eq_ignore_ascii_case("symbol") {
        DEFAULT_SCHEMATIC_VIEW
    } else {
        requested
    };
    let mut order = vec![requested.to_owned()];
    match ViewType::from_name(requested) {
        ViewType::Schematic | ViewType::Testbench if !is_root => {
            order.push("extracted".to_owned());
            order.push("spice".to_owned());
        }
        ViewType::Schematic | ViewType::Testbench => order.push("spice".to_owned()),
        ViewType::Extracted | ViewType::Verilog | ViewType::VerilogA | ViewType::VerilogAms => {
            order.push("spice".to_owned());
        }
        ViewType::Spice => {}
        _ => order.push("spice".to_owned()),
    }
    order.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    order
}

pub(super) fn deduplicate_view_order(order: &mut Vec<String>) {
    let mut seen = HashSet::with_capacity(order.len());
    order.retain(|view| seen.insert(view.to_ascii_lowercase()));
}

/// The override that governs one instance: the matching scope that pins the
/// most positions by name.
pub(super) fn selected_configuration_override<'a>(
    overrides: &'a [ConfigurationSetOverride],
    instance_path: &str,
) -> Option<&'a ConfigurationSetOverride> {
    let instance = InstancePath::parse(instance_path).ok()?;
    overrides
        .iter()
        .filter_map(|scoped| {
            let pattern = configured_scope(&scoped.instance_path).ok()?;
            pattern
                .matches(&instance)
                .then(|| (scoped, pattern.specificity()))
        })
        .max_by_key(|(_, specificity)| *specificity)
        .map(|(scoped, _)| scoped)
}

pub(super) fn validate_override_pattern_authority(
    configuration: &ConfigurationSet,
) -> Result<(), String> {
    let mut scopes = Vec::with_capacity(configuration.overrides().len());
    for scoped in configuration.overrides() {
        scopes.push(configured_scope(&scoped.instance_path)?);
    }
    for (index, left) in scopes.iter().enumerate() {
        for (offset, right) in scopes.iter().enumerate().skip(index + 1) {
            if left.specificity() == right.specificity() && left.overlaps(right) {
                return Err(format!(
                    "configuration overrides '{}' and '{}' overlap with equal specificity",
                    configuration.overrides()[index].instance_path,
                    configuration.overrides()[offset].instance_path
                ));
            }
        }
    }
    Ok(())
}

fn configured_scope(pattern: &str) -> Result<InstancePathPattern, String> {
    InstancePathPattern::parse(pattern)
        .map_err(|error| format!("configured scope '{pattern}' is not a hierarchy scope: {error}"))
}

/// View types that are terminal implementations: a stop at one of these ends
/// the hierarchy, and the built-in default stops at them; any other view is
/// descended into.
pub const DEFAULT_STOP_VIEW_TYPES: [ViewType; 5] = [
    ViewType::Spice,
    ViewType::Verilog,
    ViewType::VerilogA,
    ViewType::VerilogAms,
    ViewType::Extracted,
];

pub fn hierarchy_stop_view(view_type: ViewType) -> bool {
    DEFAULT_STOP_VIEW_TYPES.contains(&view_type)
}

pub(super) fn hierarchy_model_section(
    libraries: &LibraryCatalog,
    reference: &CellViewRef,
    binding: Option<&LibraryCellInstance>,
) -> String {
    let library = find_library(libraries, &reference.library);
    let cell = library.and_then(|library| find_cell(library, &reference.cell));
    let view = cell.and_then(|cell| find_view(cell, &reference.view));
    for metadata in [
        view.map(|view| &view.metadata),
        cell.map(|cell| &cell.metadata),
        library.map(|library| &library.metadata),
    ]
    .into_iter()
    .flatten()
    {
        for key in ["model_sections", "model_section", "sections", "section"] {
            if let Some(value) = metadata.get(key).filter(|value| !value.trim().is_empty()) {
                return value.clone();
            }
        }
    }
    if binding
        .and_then(|value| value.source_path.as_ref())
        .is_some()
    {
        "source-defined".to_owned()
    } else {
        "inherit PVT".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_override_patterns_use_most_specific_segment_match() {
        let overrides = vec![
            ConfigurationSetOverride {
                instance_path: "/*".to_owned(),
                executable_views: vec!["spice".to_owned()],
                stop_view: Some("spice".to_owned()),
                model_section: None,
                eligible_platforms: ConfigurationPlatform::ALL.to_vec(),
                target: None,
            },
            ConfigurationSetOverride {
                instance_path: "/Xcritical".to_owned(),
                executable_views: vec!["schematic".to_owned()],
                stop_view: None,
                model_section: None,
                eligible_platforms: ConfigurationPlatform::ALL.to_vec(),
                target: None,
            },
        ];
        let selected = selected_configuration_override(&overrides, "/xCRITICAL")
            .expect("specific override matches");
        assert_eq!(selected.instance_path, "/Xcritical");
        let wildcard = selected_configuration_override(&overrides, "/Xother")
            .expect("wildcard override matches");
        assert_eq!(wildcard.instance_path, "/*");
    }

    /// A placement that disagrees with its cell is told which pins, in the
    /// canvas's words, and what to run: a discrete vector placed as the one
    /// pin it used to be is a new bus pin and a dropped scalar, and the same
    /// pins reordered say so.
    #[test]
    fn a_stale_instance_is_told_which_pins_changed_and_what_to_run() {
        let placed = ["p", "n", "mode"];
        let advice = "Select X1 and run Update instance interface, or run Update all instances.";
        assert_eq!(
            stale_instance_refusal("X1", "dac", &placed, &["p", "n", "mode[1:0]"]),
            format!(
                "X1's pins no longer match cell dac: dac now has pin mode[1:0] that X1 does not \
                 show, and dac no longer has pin mode. {advice}"
            )
        );
        assert_eq!(
            stale_instance_refusal("X1", "dac", &placed, &["P", "N"]),
            format!("X1's pins no longer match cell dac: dac no longer has pin mode. {advice}")
        );
        assert_eq!(
            stale_instance_refusal("X1", "dac", &placed, &["n", "p", "mode"]),
            format!(
                "X1's pins no longer match cell dac: dac now orders its pins n, p, mode. {advice}"
            )
        );
    }
}
