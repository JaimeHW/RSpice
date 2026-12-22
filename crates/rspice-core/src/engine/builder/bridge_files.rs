//! The files a circuit's automatic bridges may be written in, named without
//! reading them.

use super::*;
use crate::netlist::include::parse_include_directive;

/// A file an automatic bridge may be written in, for a host that reads a
/// circuit's files before it solves. A host that registers the file's text
/// under `path` gives the bridge that text; empty text says there is no such
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeFile {
    /// The path as the bridge's card spells it.
    pub path: String,
    pub source: BridgeFileSource,
}

/// What names a [`BridgeFile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeFileSource {
    /// A bridge template of this name includes the file, which must exist.
    Template(String),
    /// A part family of this name may keep its bridge in the file.
    Family(String),
}

/// The file a part family keeps the bridge of one node type and direction in
/// (xspice/evt/evtcheck_nodes.c:538).
pub(super) fn family_bridge_file(family: &str, kind: XspiceAutoBridgeKind) -> String {
    format!(
        "bridge_{family}_{}_{}.subcir",
        xspice_auto_bridge_template_type_name(kind),
        xspice_auto_bridge_template_direction(kind)
    )
}

impl Engine {
    /// Every file `netlist`'s automatic bridges may be written in, once each
    /// and sorted by path: those its bridge templates include, and those its
    /// part families are looked up in. Nothing is read.
    pub fn bridge_files_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<BridgeFile>, SimulationError> {
        let options = &netlist.options;
        if options.auto_bridge == Some(false) {
            return Ok(Vec::new());
        }
        let mut files: BTreeMap<String, BridgeFileSource> = options
            .auto_bridge_templates
            .iter()
            .filter_map(|template| {
                Some((
                    parse_include_directive(&template.setup_card)?,
                    BridgeFileSource::Template(template.key.clone()),
                ))
            })
            .collect();
        if options.auto_bridge_family != Some(false) {
            let engine = self.resolved_for_netlist(netlist);
            let mut isolated = netlist.clone();
            isolated.params = netlist.params.isolated_random_clone();
            let flattened = flatten_netlist_with_models_config_with_abort(
                &isolated,
                FlattenerConfig {
                    max_depth: engine.config.resource_limits.max_hierarchy_depth,
                    max_elements: engine.config.resource_limits.max_flattened_elements,
                    ..FlattenerConfig::default()
                },
                abort,
            )
            .map_err(|error| map_build_parse_error("bridge-file discovery", error))?;
            let placed = flattened
                .xspice_auto_bridge_node_hints
                .iter()
                .filter_map(|hint| hint.family.as_deref());
            let modelled = netlist
                .models
                .iter()
                .chain(&flattened.scoped_models)
                .flat_map(|model| &model.string_params)
                .filter(|(name, _)| name.eq_ignore_ascii_case("family"))
                .map(|(_, family)| family.as_str());
            for family in placed.chain(modelled) {
                let family = family.trim();
                // A family named with a star is looked up in the variables alone.
                if family.is_empty() || family.starts_with('*') {
                    continue;
                }
                for kind in [
                    XspiceAutoBridgeKind::Adc,
                    XspiceAutoBridgeKind::Dac,
                    XspiceAutoBridgeKind::Bidi,
                    XspiceAutoBridgeKind::VToReal,
                    XspiceAutoBridgeKind::RealToV,
                ] {
                    files
                        .entry(family_bridge_file(family, kind))
                        .or_insert_with(|| BridgeFileSource::Family(family.to_owned()));
                }
            }
        }
        Ok(files
            .into_iter()
            .map(|(path, source)| BridgeFile { path, source })
            .collect())
    }
}

/// One line for each part family's bridge that a file could hold, in a
/// circuit with no folder to look for the file in.
pub(super) fn bridges_without_a_folder(
    bridges: &[PlannedXspiceAutoBridge],
    source_path: Option<&Path>,
) -> Vec<String> {
    if source_path.is_some() {
        return Vec::new();
    }
    bridges
        .iter()
        .filter_map(|bridge| {
            let family = bridge.family.as_deref()?.trim();
            let file = family_bridge_file(family, bridge.kind);
            (!family.is_empty()
                && !family.starts_with('*')
                && crate::xspice::registered_data_file(&file).is_none())
            .then_some((file, family))
        })
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .map(|(file, family)| {
            format!(
                "part family '{family}' can have its own bridge in '{file}', but this circuit has \
                 no folder to look for the file in, so the bridge comes from the circuit's own \
                 settings or is the default one"
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A circuit with no folder names each part family's file once, and says
    /// nothing of a starred family, which has none.
    #[test]
    fn a_circuit_without_a_folder_names_the_files_it_cannot_look_for() {
        let bridge = |node, family: Option<&str>| PlannedXspiceAutoBridge {
            node,
            event_node: None,
            kind: XspiceAutoBridgeKind::Dac,
            vcc: 5.0,
            supply: None,
            family: family.map(str::to_owned),
            port: None,
            #[cfg(feature = "veriloga")]
            connect_module: None,
        };
        let bridges = [
            bridge(1, Some("no_folder")),
            bridge(2, Some("no_folder")),
            bridge(3, Some("*no_folder")),
            bridge(4, None),
        ];
        let named = bridges_without_a_folder(&bridges, None);
        assert_eq!(named.len(), 1, "{named:?}");
        assert!(
            named[0].contains("'bridge_no_folder_d_out.subcir'"),
            "{named:?}"
        );
        assert!(bridges_without_a_folder(&bridges, Some(Path::new("deck.cir"))).is_empty());
    }
}
