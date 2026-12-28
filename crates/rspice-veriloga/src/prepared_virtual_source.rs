//! A sealed source closure shared by virtual modules and connection libraries.

use crate::virtual_source;
use crate::{
    CompileError, ConnectSpecification, NoPipelineControl, PipelineControl, PipelineMetrics,
    PipelinePhase, PreparedRuntimeSource, PreparedSourceDependency, RuntimeQualificationOptions,
    VerilogACompiler, VirtualCompileLimits, VirtualRuntimeCompilation,
    VirtualRuntimeCompileFailure, VirtualSourceBundle, VirtualSourceDependency,
    VirtualSourceInclude,
};

/// An immutable virtual source closure with its exact active dependency graph.
///
/// This supports standalone connection libraries with no ordinary modules.
/// Module emission reuses parsing, compiler options, source identities and the
/// diagnostic map without reprocessing the bundle. Bodies needing occurrence
/// context are analyzed after selecting the executable module.
/// Keep this object scoped to elaboration rather than a global cache.
#[derive(Debug)]
pub struct PreparedVirtualSource {
    prepared: PreparedRuntimeSource,
    source_bundle: VirtualSourceBundle,
    dependency_closure: Vec<VirtualSourceDependency>,
    include_graph: Vec<VirtualSourceInclude>,
    source_bundle_identity: String,
    dependency_closure_identity: String,
    limits: VirtualCompileLimits,
}

impl PreparedVirtualSource {
    pub fn module_names(&self) -> impl Iterator<Item = &str> {
        self.prepared.module_names()
    }

    /// Document declaring an ordinary module and its language at the
    /// declaration. The owner may be an included file in a later root.
    pub fn module_origin(&self, name: &str) -> Option<(&str, crate::ast::SourceLanguage)> {
        self.prepared.analyzed.source.items.iter().find_map(|item| {
            let crate::ast::Item::Module(module) = item else {
                return None;
            };
            if module.is_interface || module.name != name {
                return None;
            }
            let (path, _) = self
                .prepared
                .source_map
                .physical_location(module.span.start as usize)?;
            Some((path.to_str()?, module.language))
        })
    }

    /// Nonfatal findings in the original sealed source documents.
    pub fn diagnostics(&self) -> &[crate::SourceCompileDiagnostic] {
        self.prepared.diagnostics()
    }

    pub fn is_connect_library(&self) -> bool {
        self.prepared.is_connect_library()
    }

    pub fn connect_specification(&self) -> ConnectSpecification {
        self.prepared.connect_specification()
    }

    pub fn connection_artifact(&self) -> Option<crate::ConnectionLibraryArtifact> {
        self.prepared.connection_artifact()
    }

    /// Seal one named rule block from this frozen virtual library.
    pub fn connection_configuration(
        &self,
        block: &str,
    ) -> Result<crate::ConnectionConfiguration, String> {
        self.prepared.connection_configuration(block)
    }

    pub fn dependency_closure(&self) -> &[VirtualSourceDependency] {
        &self.dependency_closure
    }

    pub fn include_graph(&self) -> &[VirtualSourceInclude] {
        &self.include_graph
    }

    /// The modules each root of a compilation unit declares, in root order;
    /// empty for a source prepared from one root.
    pub fn unit_files(&self) -> &[crate::UnitFile] {
        self.prepared.unit_files()
    }

    pub fn metrics(&self) -> &PipelineMetrics {
        self.prepared.metrics()
    }

    pub(crate) fn diagnose(&self, error: CompileError) -> VirtualRuntimeCompileFailure {
        self.diagnose_with_connections(error, None)
    }

    fn diagnose_with_connections(
        &self,
        error: CompileError,
        configuration: Option<&crate::ConnectionConfiguration>,
    ) -> VirtualRuntimeCompileFailure {
        let mapped = match configuration {
            Some(configuration) => self
                .prepared
                .diagnostics_for_error_with_connections(configuration, &error),
            None => self.prepared.diagnostics_for_error(&error),
        };
        let diagnostics = mapped
            .into_iter()
            .zip(crate::compile_diagnostics(&self.prepared.source, &error))
            .map(|(diagnostic, raw)| {
                let logical_path = diagnostic
                    .path
                    .map(|path| virtual_source::path_to_logical(std::path::Path::new(&path)));
                let external = configuration
                    .filter(|_| raw.span.as_ref().is_some_and(|span| span.source_id == 1));
                let source = if let Some(configuration) = external {
                    Some(configuration.library().preprocessed_source().to_owned())
                } else {
                    logical_path.as_deref().and_then(|path| {
                        self.dependency_closure
                            .iter()
                            .find(|document| document.logical_path == path)
                            .map(|document| document.source.clone())
                    })
                };
                crate::VirtualSourceDiagnostic {
                    phase: diagnostic.phase,
                    code: diagnostic.code,
                    message: diagnostic.message,
                    logical_path,
                    source,
                    byte_start: diagnostic.byte_start,
                    byte_end: diagnostic.byte_end,
                    line: diagnostic.line,
                    column: diagnostic.column,
                }
            })
            .collect();
        VirtualRuntimeCompileFailure { error, diagnostics }
    }

    pub fn compile_runtime(
        &self,
        module_name: &str,
    ) -> Result<VirtualRuntimeCompilation, VirtualRuntimeCompileFailure> {
        self.compile_runtime_with_qualifications_and_control(
            module_name,
            RuntimeQualificationOptions::NONE,
            &NoPipelineControl,
        )
    }

    pub fn compile_runtime_with_qualifications_and_control(
        &self,
        module_name: &str,
        qualifications: RuntimeQualificationOptions,
        control: &dyn PipelineControl,
    ) -> Result<VirtualRuntimeCompilation, VirtualRuntimeCompileFailure> {
        self.compile_runtime_selected(module_name, None, qualifications, control)
    }

    /// Compile using an explicit rule block and its sealed library. External
    /// library bytes are retained separately from the original device bundle.
    pub fn compile_runtime_with_connections(
        &self,
        module_name: &str,
        configuration: &crate::ConnectionConfiguration,
        control: &dyn PipelineControl,
    ) -> Result<VirtualRuntimeCompilation, VirtualRuntimeCompileFailure> {
        self.compile_runtime_with_connections_and_qualifications_and_control(
            module_name,
            configuration,
            RuntimeQualificationOptions::NONE,
            control,
        )
    }

    pub fn compile_runtime_with_connections_and_qualifications_and_control(
        &self,
        module_name: &str,
        configuration: &crate::ConnectionConfiguration,
        qualifications: RuntimeQualificationOptions,
        control: &dyn PipelineControl,
    ) -> Result<VirtualRuntimeCompilation, VirtualRuntimeCompileFailure> {
        self.compile_runtime_selected(module_name, Some(configuration), qualifications, control)
    }

    fn compile_runtime_selected(
        &self,
        module_name: &str,
        configuration: Option<&crate::ConnectionConfiguration>,
        qualifications: RuntimeQualificationOptions,
        control: &dyn PipelineControl,
    ) -> Result<VirtualRuntimeCompilation, VirtualRuntimeCompileFailure> {
        virtual_source::validate_compile_request(&self.source_bundle, module_name, self.limits)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        let compiler = VerilogACompiler::new(self.prepared.compiler_options.clone());
        let mut measurements =
            crate::metrics::MetricsRecorder::with_control(self.prepared.source.len(), control);
        *measurements.metrics_mut() = self.prepared.metrics.clone();
        let selected = self
            .prepared
            .analysis_for_module(module_name, &mut measurements)
            .map_err(|error| self.diagnose(error))?;
        let configured;
        let analyzed = if let Some(configuration) = configuration {
            measurements
                .checkpoint(PipelinePhase::Semantic)
                .map_err(CompileError::from)
                .map_err(VirtualRuntimeCompileFailure::unmapped)?;
            let library = configuration.library().preprocessed_source();
            // A transported library is already expanded. Bound the combined
            // retained input before parsing or cloning either syntax tree.
            let expanded_bytes = if library == self.prepared.source {
                self.prepared.source.len()
            } else {
                self.prepared.source.len().saturating_add(library.len())
            };
            if expanded_bytes > self.limits.max_expanded_bytes {
                return Err(VirtualRuntimeCompileFailure::unmapped(
                    crate::VirtualSourceError::ExpandedSourceTooLarge {
                        actual: expanded_bytes,
                        limit: self.limits.max_expanded_bytes,
                    }
                    .into(),
                ));
            }
            measurements.metrics_mut().preprocessed_bytes =
                crate::metrics::usize_to_u64(expanded_bytes);
            configured = configuration
                .apply(&self.prepared.source, &selected, &mut measurements)
                .map_err(|error| self.diagnose_with_connections(error, Some(configuration)))?;
            &configured
        } else {
            &selected
        };
        let runtime = compiler
            .compile_runtime_analyzed_measured(
                &self.prepared.source_package,
                &self.prepared.source,
                &self.prepared.source_map,
                analyzed,
                Some(module_name),
                qualifications,
                &mut measurements,
                Some(&self.prepared.source_map),
                None,
            )
            .map_err(|error| match configuration {
                Some(configuration) => self.diagnose_with_connections(error, Some(configuration)),
                None => self.diagnose(error),
            })?;
        let compiler_contract_identity = virtual_source::compiler_contract_identity(
            &self.prepared.compiler_options,
            self.source_bundle.root_path(),
            module_name,
            &self.dependency_closure_identity,
        );
        let runtime_contract_identity =
            virtual_source::runtime_contract_identity(&compiler_contract_identity, &runtime);
        let compilation = VirtualRuntimeCompilation {
            runtime,
            root_path: self.source_bundle.root_path().to_owned(),
            selected_module: module_name.to_owned(),
            dependency_closure: self.dependency_closure.clone(),
            include_graph: self.include_graph.clone(),
            source_bundle_identity: self.source_bundle_identity.clone(),
            dependency_closure_identity: self.dependency_closure_identity.clone(),
            compiler_contract_identity,
            runtime_contract_identity,
            source_bundle: self.source_bundle.clone(),
            compiler_options: self.prepared.compiler_options.clone(),
        };
        virtual_source::validate_compilation(&compilation)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        Ok(compilation)
    }
}

/// The files a compile of a bundle's root reads and the includes that reach
/// them; see [`VerilogACompiler::virtual_source_closure`].
#[derive(Debug, Clone)]
pub struct VirtualSourceClosure {
    /// Every document the preprocessor read, in its traversal order, the
    /// root first.
    pub dependency_closure: Vec<VirtualSourceDependency>,
    /// Every resolved include, in the compiler's traversal order.
    pub include_graph: Vec<VirtualSourceInclude>,
}

/// Expanded syntax input and the sealed source files it came from.
#[derive(Debug)]
pub struct MappedVirtualSource(crate::preprocessor::PreprocessedSource);

impl MappedVirtualSource {
    pub fn source(&self) -> &str {
        &self.0.source
    }
    pub fn into_source(self) -> String {
        self.0.source
    }

    /// Use an expanded syntax span's byte offset, not its reported line number.
    pub fn physical_path(&self, offset: usize) -> Option<&str> {
        self.0.segment_at(offset)?.logical_path.to_str()
    }
}

impl VerilogACompiler {
    /// The files a compile of `bundle`'s root reads and the includes that
    /// reach them, as [`VirtualRuntimeCompilation::dependency_closure`] and
    /// [`VirtualRuntimeCompilation::include_graph`] would hold them, read by
    /// the preprocessor alone.
    ///
    /// Nothing is parsed or elaborated, so no constant function runs and the
    /// cost is the preprocessor's: a caller that needs a source's provenance
    /// and not its compile (a generated netlist naming the files it read) can
    /// ask on the editor's thread.
    pub fn virtual_source_closure(
        &self,
        bundle: &VirtualSourceBundle,
        limits: VirtualCompileLimits,
    ) -> Result<VirtualSourceClosure, VirtualRuntimeCompileFailure> {
        self.preprocess_virtual_source(bundle, limits)
            .map(|(_, closure)| closure)
    }

    /// Read the same sealed documents as a compile, retaining the expanded
    /// text for a syntax-only survey before selecting a module.
    pub fn preprocess_virtual_source(
        &self,
        bundle: &VirtualSourceBundle,
        limits: VirtualCompileLimits,
    ) -> Result<(String, VirtualSourceClosure), VirtualRuntimeCompileFailure> {
        self.preprocess_virtual_source_mapped(bundle, limits)
            .map(|(source, closure)| (source.into_source(), closure))
    }

    /// The syntax-only path uses the same ordered roots and origin map as
    /// runtime preparation, without analyzing or emitting the modules.
    pub fn preprocess_virtual_source_mapped(
        &self,
        bundle: &VirtualSourceBundle,
        limits: VirtualCompileLimits,
    ) -> Result<(MappedVirtualSource, VirtualSourceClosure), VirtualRuntimeCompileFailure> {
        let limits = virtual_source::validate_bundle_request(bundle, limits)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        let provider = virtual_source::VirtualBundleProvider::new(bundle, limits);
        let mut preprocessor = self.configured_in_memory_preprocessor();
        let expanded = preprocessor
            .preprocess_bundle_mapped(&provider, bundle, &bundle.root_paths())
            .map_err(|error| {
                VirtualRuntimeCompileFailure::from_preprocessor(
                    error,
                    preprocessor.dependency_documents(),
                )
            })?;
        Ok((
            MappedVirtualSource(expanded.0),
            VirtualSourceClosure {
                dependency_closure: virtual_source::dependencies_from_preprocessor(
                    preprocessor.take_dependency_documents(),
                ),
                include_graph: virtual_source::includes_from_preprocessor(
                    preprocessor.take_include_graph(),
                ),
            },
        ))
    }

    pub fn prepare_virtual_runtime_source(
        &self,
        bundle: &VirtualSourceBundle,
        limits: VirtualCompileLimits,
    ) -> Result<PreparedVirtualSource, VirtualRuntimeCompileFailure> {
        self.prepare_virtual_runtime_source_with_control(bundle, limits, &NoPipelineControl)
    }

    /// Prepare the same sealed source authority used for virtual compilation,
    /// while retaining diagnostics, source limits and progress/cancellation.
    pub fn prepare_virtual_runtime_source_with_control(
        &self,
        bundle: &VirtualSourceBundle,
        limits: VirtualCompileLimits,
        control: &dyn PipelineControl,
    ) -> Result<PreparedVirtualSource, VirtualRuntimeCompileFailure> {
        let limits = virtual_source::validate_bundle_request(bundle, limits)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        self.prepare_virtual_roots(bundle.clone(), limits, control)
    }

    /// Prepare several documents of a sealed bundle as one compilation unit,
    /// the library `work` of IEEE 1364-2005 clause 19, as
    /// [`Self::prepare_unit_runtime_source_with_diagnostics`] prepares files
    /// on disk: `roots` are read in the order given, macros and `timescale`
    /// carry from one into the next (sections 19.3 and 19.8), and a module of
    /// any root may instantiate a module of another.
    /// [`PreparedVirtualSource::unit_files`] says which root declared which
    /// module. The first root is the bundle's root; a module two roots
    /// declare is refused, naming both.
    pub fn prepare_virtual_unit_runtime_source(
        &self,
        bundle: &VirtualSourceBundle,
        roots: &[&str],
        limits: VirtualCompileLimits,
    ) -> Result<PreparedVirtualSource, VirtualRuntimeCompileFailure> {
        let Some(first) = roots.first() else {
            return Err(VirtualRuntimeCompileFailure::unmapped(
                CompileError::io_error("a compilation unit needs at least one file"),
            ));
        };
        if virtual_source::path_to_logical(std::path::Path::new(first)) != bundle.root_path() {
            return Err(VirtualRuntimeCompileFailure::unmapped(
                CompileError::io_error(format!(
                    "the first file of a compilation unit, '{first}', is not its bundle's root '{}'",
                    bundle.root_path()
                )),
            ));
        }
        let limits = virtual_source::validate_bundle_request(bundle, limits)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        if roots.len() > limits.max_files {
            return Err(VirtualRuntimeCompileFailure::unmapped(CompileError::from(
                virtual_source::VirtualSourceError::TooManyRoots {
                    actual: roots.len(),
                    limit: limits.max_files,
                },
            )));
        }
        let paths: Vec<_> = roots.iter().map(|root| root.to_string()).collect();
        if !bundle.unit_roots().is_empty() && bundle.unit_roots() != paths {
            return Err(VirtualRuntimeCompileFailure::unmapped(
                CompileError::io_error("explicit roots conflict with the sealed compilation order"),
            ));
        }
        let unit = bundle
            .clone()
            .with_unit_roots(&paths)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        self.prepare_virtual_roots(unit, limits, &NoPipelineControl)
    }

    /// Prepare the validated root occurrences without rereading source files.
    fn prepare_virtual_roots(
        &self,
        bundle: VirtualSourceBundle,
        limits: VirtualCompileLimits,
        control: &dyn PipelineControl,
    ) -> Result<PreparedVirtualSource, VirtualRuntimeCompileFailure> {
        let input_bytes = bundle.files().iter().fold(0usize, |total, file| {
            total.saturating_add(file.source.len())
        });
        let mut measurements = crate::metrics::MetricsRecorder::with_control(input_bytes, control);
        let provider =
            virtual_source::VirtualBundleProvider::new(&bundle, limits).with_control(control);
        let mut preprocessor = self.configured_in_memory_preprocessor();
        measurements
            .checkpoint(PipelinePhase::Preprocess)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        let started = web_time::Instant::now();
        let root_paths = bundle.root_paths();
        let (preprocessed, unit_ranges) = preprocessor
            .preprocess_bundle_mapped(&provider, &bundle, &root_paths)
            .map_err(|error| {
                VirtualRuntimeCompileFailure::from_preprocessor(
                    error,
                    preprocessor.dependency_documents(),
                )
            })?;
        if let Some((message, _)) = (!root_paths.is_empty())
            .then(|| {
                crate::prepared_source::unit_duplicate_module(
                    &root_paths,
                    &unit_ranges,
                    &preprocessed,
                )
            })
            .flatten()
        {
            return Err(VirtualRuntimeCompileFailure::unmapped(
                CompileError::ModuleSelection(message),
            ));
        }
        measurements.record(PipelinePhase::Preprocess, started.elapsed());
        measurements.metrics_mut().preprocessed_bytes =
            crate::metrics::usize_to_u64(preprocessed.source.len());
        let dependency_closure = virtual_source::dependencies_from_preprocessor(
            preprocessor.take_dependency_documents(),
        );
        let include_graph =
            virtual_source::includes_from_preprocessor(preprocessor.take_include_graph());
        measurements.metrics_mut().dependency_count =
            crate::metrics::usize_to_u64(dependency_closure.len());
        let analyzed = self
            .analyze_preprocessed(
                bundle.root_path(),
                &preprocessed.source,
                None,
                &mut measurements,
            )
            .map_err(|error| {
                VirtualRuntimeCompileFailure::from_compiler(
                    error,
                    &preprocessed,
                    &dependency_closure,
                )
            })?;
        measurements
            .checkpoint(PipelinePhase::Semantic)
            .map_err(CompileError::from)
            .map_err(VirtualRuntimeCompileFailure::unmapped)?;
        let dependencies = dependency_closure
            .iter()
            .filter(|document| document.origin == crate::SourceDocumentOrigin::Provider)
            .map(|document| PreparedSourceDependency {
                path: document.logical_path.clone().into(),
                byte_len: document.source.len(),
                content_identity: *blake3::hash(document.source.as_bytes()).as_bytes(),
            })
            .collect();
        let (unit_files, unit_warnings) = if root_paths.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            crate::prepared_source::unit_layout(
                &root_paths,
                &unit_ranges,
                &preprocessed.source,
                &analyzed,
            )
        };
        let diagnostics = crate::source_diagnostics::map_diagnostics_with_sources(
            crate::runtime_report::semantic_warning_diagnostics(
                &preprocessed.source,
                &[unit_warnings.as_slice(), analyzed.warnings.as_slice()].concat(),
                &preprocessed,
            ),
            &preprocessed,
            |path| {
                dependency_closure
                    .iter()
                    .find(|document| std::path::Path::new(&document.logical_path) == path)
                    .map(|document| document.source.as_str())
            },
        );
        Ok(PreparedVirtualSource {
            prepared: PreparedRuntimeSource {
                replay_module: None,
                replay_configuration: None,
                source_map: crate::prepared_diagnostics::PreparedSourceMap::new(
                    &preprocessed,
                    |path| {
                        let logical_path = virtual_source::path_to_logical(path);
                        dependency_closure
                            .iter()
                            .find(|document| document.logical_path == logical_path)
                            .map(|document| document.source.as_str())
                    },
                ),
                diagnostics,
                unit_files,
                source_package: bundle.root_path().to_owned(),
                source: preprocessed.source,
                analyzed,
                dependencies,
                missing_headers: Default::default(),
                compiler_options: self.options.clone(),
                metrics: measurements.finish(),
                replay_origins: Default::default(),
            },
            source_bundle_identity: virtual_source::source_bundle_identity(&bundle),
            dependency_closure_identity: virtual_source::dependency_closure_identity(
                &bundle,
                &dependency_closure,
                &include_graph,
            ),
            source_bundle: bundle,
            dependency_closure,
            include_graph,
            limits,
        })
    }
}
