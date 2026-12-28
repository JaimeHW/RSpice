//! Source discovery for hosts that must reserve model inputs before publishing.
use super::*;

impl Engine {
    /// Discover active Verilog-A/AMS source files, including nested headers,
    /// using the same compiler options as circuit construction. This performs
    /// bounded preprocessing, without selecting, compiling, or executing a
    /// module. Paths are sorted and deduplicated; built-in headers and registered
    /// virtual sources have no filesystem dependency and are excluded. Macros
    /// flow between the design's ordered roots. Sources with line-specific
    /// options and connection libraries retain their independent scopes.
    ///
    /// The result describes this read of the source tree, not an immutable
    /// snapshot of a later circuit build. Callers must keep their inputs stable.
    pub fn veriloga_source_dependencies_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<PathBuf>, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        engine.ensure_valid_configuration()?;
        check_build_abort(abort)?;
        #[cfg(target_arch = "wasm32")]
        {
            for include in &netlist.veriloga_includes {
                check_build_abort(abort)?;
                if include.generated_source.is_none()
                    && !veriloga_cache::is_sealed_veriloga_virtual_path(&include.file_path)
                {
                    return Err(crate::ElaborationError::new(
                        crate::ElaborationErrorKind::MissingSource,
                        "filesystem source discovery is unavailable in the browser; register virtual sources",
                    )
                    .in_source(&include.file_path)
                    .into());
                }
            }
            Ok(Vec::new())
        }
        #[cfg(not(target_arch = "wasm32"))]
        engine.discover_hdl_files(netlist, abort)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn discover_hdl_files(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<PathBuf>, SimulationError> {
        use rspice_veriloga::preprocessor::BoundedFileSystemSourceProvider;
        use veriloga_cache::{deck_include_compiler_options, source_admission_error};

        let includes = &netlist.veriloga_includes;
        if includes.is_empty() {
            return Ok(Vec::new());
        }
        let mut paths = BTreeSet::new();
        let map = if let Some(path) = self.hdl_library_map_path(netlist) {
            let (map, inputs) = hdl_library_map::LibraryMap::read_with_inputs(&path)?;
            paths.extend(inputs);
            Some(map)
        } else {
            None
        };
        let limits = self.config.resource_limits;
        let groups = veriloga_sources::group_sources(includes, map.is_some(), limits, abort)?;
        let deck = veriloga_cache::DeckHdl {
            discipline_resolution: netlist.options.discipline_resolution,
            limexp: netlist.options.external_limexp(),
            string_overrides: hdl_spice_leaves::hdl_string_overrides(netlist),
            include_paths: netlist.ast_overlay().veriloga_include_paths.clone(),
            ..Default::default()
        };
        let control = veriloga_cache::VerilogACompileControl { abort };
        let provider = || {
            BoundedFileSystemSourceProvider::new(
                rspice_veriloga::SourceProviderLimits {
                    max_dependencies: usize::MAX,
                    max_total_source_bytes: limits.max_dependency_source_bytes,
                    max_include_depth: limits.max_include_depth,
                    max_expanded_bytes: limits.max_expanded_source_bytes,
                },
                limits.max_dependency_source_bytes,
                usize::MAX,
                &control,
            )
        };
        for group in groups.separate {
            check_build_abort(abort)?;
            let include = &includes[group[0]];
            let path = &include.file_path;
            if veriloga_cache::is_sealed_veriloga_virtual_path(path) {
                continue;
            }
            let compiler = rspice_veriloga::VerilogACompiler::new(deck_include_compiler_options(
                &deck.with_source(include),
            ));
            paths.extend(
                compiler
                    .provider_source_dependencies(&provider(), path)
                    .map_err(|error| {
                        source_admission_error(path, "source dependency discovery failed", error)
                    })?,
            );
        }
        if !groups.shared.is_empty() {
            check_build_abort(abort)?;
            let (files, libraries) =
                veriloga_sources::unit_inputs(includes, &groups.shared, map.as_ref())?;
            let roots: Vec<_> = files.iter().map(PathBuf::as_path).collect();
            let compiler =
                rspice_veriloga::VerilogACompiler::new(deck_include_compiler_options(&deck));
            paths.extend(
                compiler
                    .provider_unit_dependencies(&provider(), &roots, libraries.as_ref())
                    .map_err(|error| {
                        source_admission_error(
                            roots[0],
                            "source dependency discovery failed",
                            error,
                        )
                    })?,
            );
        }
        check_build_abort(abort)?;
        Ok(paths.into_iter().collect())
    }
}
