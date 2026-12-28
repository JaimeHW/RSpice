//! Immutable front-end preparation shared by module and connection elaboration.

use crate::{
    CompileResult, CompiledRuntimeFile, CompilerOptions, ConnectSpecification, NoPipelineControl,
    PipelineControl, PipelineMetrics, VerilogACompiler,
};
use std::path::PathBuf;

/// Identity of the exact provider document consumed during preprocessing.
/// Built-in headers are covered by compiler/source identity and have no disk
/// dependency. A later filesystem read must not redefine this identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSourceDependency {
    pub path: PathBuf,
    pub byte_len: usize,
    pub content_identity: [u8; 32],
}

/// A sealed source closure with reusable parsing and declaration analysis.
///
/// This can describe a standalone connect library with no ordinary module.
/// Preparation freezes the source, macros, physical definitions and compiler
/// options. Compiling further modules does not consult the filesystem again.
/// Bodies needing occurrence context are analyzed after module selection.
/// Keep preparation scoped to elaboration; it retains the parsed syntax tree.
#[derive(Debug)]
pub struct PreparedRuntimeSource {
    pub(crate) source_package: String,
    pub(crate) replay_module: Option<smol_str::SmolStr>,
    pub(crate) replay_configuration: Option<Box<crate::ConnectionConfiguration>>,
    pub(crate) source: String,
    pub(crate) analyzed: crate::semantic::AnalyzedFile,
    pub(crate) dependencies: Vec<PreparedSourceDependency>,
    pub(crate) missing_headers: std::sync::Arc<[PathBuf]>,
    pub(crate) compiler_options: CompilerOptions,
    pub(crate) metrics: PipelineMetrics,
    pub(crate) diagnostics: Vec<crate::SourceCompileDiagnostic>,
    pub(crate) source_map: crate::prepared_diagnostics::PreparedSourceMap,
    /// The files of a unit of more than one, in reading order; empty for one.
    pub(crate) unit_files: Vec<UnitFile>,
    /// Where a replayed artifact's plan placed its processes and system
    /// calls, which `source_map` cannot recover from the retained text; empty
    /// for a preparation from source.
    pub(crate) replay_origins: crate::canonical_ir::digital::DigitalSourceOrigins,
}

/// One file of a compilation unit of several files, and what it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitFile {
    /// The path the preparation was given.
    pub path: PathBuf,
    /// Ordinary modules declared in this file or in a file it includes, in
    /// declaration order.
    pub modules: Vec<smol_str::SmolStr>,
}

/// How a library map arranged a compilation unit (IEEE 1364-2005 clause 13).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitLibraries {
    /// The library of each file of the unit, in the files' order.
    pub files: Vec<String>,
    /// The libraries the map declares, in declaration order: the search order
    /// of an instance no configuration rule selects (section 13.5.1).
    pub declared: Vec<String>,
    /// The `config` blocks the map holds, in map order.
    pub configs: Vec<MapConfig>,
}

impl UnitLibraries {
    /// A library is named by a simple identifier (IEEE 1364-2005 section
    /// 13.2.1, `library_identifier`).
    pub fn is_library_name(name: &str) -> bool {
        let mut characters = name.chars();
        characters
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && characters
                .all(|character| character.is_ascii_alphanumeric() || "_$".contains(character))
    }
}

/// One `config` block of a library map, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapConfig {
    /// The map file that holds it.
    pub path: PathBuf,
    /// The line of that file it starts on.
    pub line: usize,
    /// `config` through `endconfig`.
    pub text: String,
}

/// Ranges follow the expanded byte stream. Empty roots between nonempty
/// ones contribute no declarations and may share an end offset.
fn unit_file_at(ranges: &[std::ops::Range<usize>], offset: usize) -> Option<usize> {
    let index = ranges.partition_point(|range| range.end <= offset);
    ranges.get(index)?.contains(&offset).then_some(index)
}

/// A module name two files of one library both declare, refused before
/// analysis so the refusal can name both files: a library declares a module
/// name once. Without a library map the unit is the one library `work`; with
/// one, each file's library marker says which library it is in. Returns the
/// message and a diagnostic at the second declaration; `None` when every name
/// is unique in its library (a source that does not lex is left to the
/// analysis to report).
pub(crate) fn unit_duplicate_module(
    paths: &[&std::path::Path],
    ranges: &[std::ops::Range<usize>],
    preprocessed: &crate::preprocessor::PreprocessedSource,
) -> Option<(String, crate::SourceCompileDiagnostic)> {
    use crate::lexer::{Lexer, TokenKind};
    let tokens = Lexer::new(&preprocessed.source, crate::SourceId::new(0))
        .collect_tokens()
        .ok()?;
    let mut declared: std::collections::HashMap<(Option<&str>, &str), usize> =
        std::collections::HashMap::new();
    let mut packages: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut library = None;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind == TokenKind::Identifier
            && token.text.as_deref() == Some(crate::preprocessor::LIBRARY_MARKER)
        {
            library = tokens.get(index + 2).and_then(|name| name.text.as_deref());
            continue;
        }
        // IEEE 1800-2017 section 26.2: a package name is declared once in
        // the compilation unit, which every file of a run shares.
        if token.kind == TokenKind::Package
            && let Some(declaration) = tokens.get(index + 1)
            && let Some(name) = declaration.text.as_deref()
            && let Some(file) = unit_file_at(ranges, declaration.span.start as usize)
        {
            let first = *packages.entry(name).or_insert(file);
            if first != file {
                let message = format!(
                    "package '{name}' is declared in both '{}' and '{}'; the HDL sources of a \
                     run form one compilation unit, in which a package name is declared once \
                     (IEEE 1800-2017 section 26.2)",
                    paths[first].display(),
                    paths[file].display()
                );
                let location = preprocessed.segment_at(declaration.span.start as usize);
                let diagnostic = crate::SourceCompileDiagnostic {
                    severity: crate::CompileDiagnosticSeverity::Error,
                    phase: crate::CompileDiagnosticPhase::ModuleSelection,
                    code: "VA-UNIT-DUPLICATE-PACKAGE".to_owned(),
                    message: message.clone(),
                    path: Some(location.map_or_else(
                        || paths[file].display().to_string(),
                        |segment| segment.logical_path.display().to_string(),
                    )),
                    byte_start: None,
                    byte_end: None,
                    line: location.map(|segment| segment.source_line),
                    column: None,
                };
                return Some((message, diagnostic));
            }
            continue;
        }
        if !matches!(token.kind, TokenKind::Module | TokenKind::Macromodule) {
            continue;
        }
        let Some(declaration) = tokens.get(index + 1) else {
            continue;
        };
        let Some(name) = declaration.text.as_deref() else {
            continue;
        };
        let offset = declaration.span.start as usize;
        let Some(file) = unit_file_at(ranges, offset) else {
            continue;
        };
        let first = *declared.entry((library, name)).or_insert(file);
        if first == file {
            continue;
        }
        let message = match library {
            None => format!(
                "module '{name}' is declared in both '{}' and '{}'; the HDL sources of a run form \
                 one library, in which a module name is declared once",
                paths[first].display(),
                paths[file].display()
            ),
            Some(library) => format!(
                "module '{name}' is declared in both '{}' and '{}', which the library map puts in \
                 one library '{library}'; a library declares a module name once",
                paths[first].display(),
                paths[file].display()
            ),
        };
        let location = preprocessed.segment_at(offset);
        let diagnostic = crate::SourceCompileDiagnostic {
            severity: crate::CompileDiagnosticSeverity::Error,
            phase: crate::CompileDiagnosticPhase::ModuleSelection,
            code: "VA-UNIT-DUPLICATE-MODULE".to_owned(),
            message: message.clone(),
            path: Some(location.map_or_else(
                || paths[file].display().to_string(),
                |segment| segment.logical_path.display().to_string(),
            )),
            byte_start: None,
            byte_end: None,
            line: location.map(|segment| segment.source_line),
            column: None,
        };
        return Some((message, diagnostic));
    }
    None
}

/// Which file of a unit declared what, and the warning for each later file
/// that inherits a `timescale` (IEEE 1364-2005 section 19.8).
pub(crate) fn unit_layout(
    paths: &[&std::path::Path],
    ranges: &[std::ops::Range<usize>],
    source: &str,
    analyzed: &crate::semantic::AnalyzedFile,
) -> (Vec<UnitFile>, Vec<crate::semantic::SemanticWarning>) {
    const DIRECTIVE: &str = "__rspice_timescale (";
    let mut files: Vec<UnitFile> = paths
        .iter()
        .zip(ranges)
        .map(|(path, _)| UnitFile {
            path: path.to_path_buf(),
            modules: Vec::new(),
        })
        .collect();
    let file_at = |offset: u32| unit_file_at(ranges, offset as usize);
    // The first module each file declares, for the inheritance warning.
    let mut first_module: Vec<Option<(&str, crate::Span)>> = vec![None; files.len()];
    for item in &analyzed.source.items {
        let crate::ast::Item::Module(module) = item else {
            continue;
        };
        // A configuration's copy is no module the file declares.
        if module.is_binding_copy() || module.is_interface {
            continue;
        }
        let Some(index) = file_at(module.span.start) else {
            continue;
        };
        files[index].modules.push(module.name.clone());
        if !module.local_time_scale {
            first_module[index].get_or_insert((module.name.as_str(), module.span));
        }
    }
    let mut warnings = Vec::new();
    for (index, range) in ranges.iter().enumerate().skip(1) {
        let Some((module, span)) = first_module[index] else {
            continue;
        };
        // A directive of the file's own, ahead of its first module, means it
        // inherits nothing.
        if source[range.start..span.start as usize].contains(DIRECTIVE) {
            continue;
        }
        let Some(at) = source[..range.start].rfind(DIRECTIVE) else {
            continue;
        };
        let operands = &source[at + DIRECTIVE.len()..];
        let Some((unit, precision)) = operands
            .split_once(')')
            .and_then(|(operands, _)| operands.split_once(','))
            .and_then(|(unit, precision)| {
                Some((
                    unit.trim().parse::<i8>().ok()?,
                    precision.trim().parse::<i8>().ok()?,
                ))
            })
        else {
            continue;
        };
        let inherited = crate::time_scale::ModuleTimeScale::new(unit, precision);
        // A `resetall` leaves the default in force, which is not inherited.
        if inherited.is_err() || inherited == Ok(crate::time_scale::ModuleTimeScale::default()) {
            continue;
        }
        // Cached units move with a project. Diagnostic.path is rebound to
        // the active checkout at load time, while the text is persisted as
        // written. An ordinal also distinguishes same-name roots.
        let label = |i: usize| {
            let name = files[i]
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            format!("unit file {} ('{name}')", i + 1)
        };
        let from =
            file_at(at as u32).map_or_else(String::new, |from| format!(" from {}", label(from)));
        warnings.push(crate::semantic::SemanticWarning {
            code: "VA-UNIT-TIMESCALE-INHERITED",
            message: format!(
                "{} declares module '{module}' without a `timescale; it inherits `timescale \
                 {}/{}{from}, the one in force where the file begins (IEEE 1364-2005 section 19.8)",
                label(index),
                crate::time_scale::ModuleTimeScale::exponent_spelling(unit),
                crate::time_scale::ModuleTimeScale::exponent_spelling(precision),
            ),
            span,
            sites: Vec::new(),
        });
    }
    (files, warnings)
}

impl PreparedRuntimeSource {
    pub fn preprocessed_source(&self) -> &str {
        &self.source
    }

    /// Where one byte of [`Self::preprocessed_source`] was written: the
    /// original document, its one-based line and column. A byte a macro
    /// expansion produced reports the invocation's line at column 1.
    pub fn source_location(&self, offset: usize) -> Option<(String, usize, usize)> {
        self.source_map.locate_byte(&self.source, offset)
    }

    /// The files of a compilation unit of several files, in reading order,
    /// with the modules each declares. Empty when one file was prepared.
    pub fn unit_files(&self) -> &[UnitFile] {
        &self.unit_files
    }

    /// Input identity for a selected runtime, including preserved assignments.
    pub fn runtime_source_identity(&self, module: Option<&str>) -> CompileResult<[u8; 32]> {
        let name = self.resolved_module(module)?;
        Ok(runtime_source_identity(
            &crate::canonical_ir::source_identity(&self.source),
            name,
            &crate::parameter_override::specialization_identity(
                &self.analyzed.source_specialization,
            ),
            self.analyzed.discipline_resolution,
        ))
    }

    // Root assignments were applied during artifact preparation. They cannot be
    // interpreted as overrides for another module in the retained source.
    fn selected_module<'a>(&'a self, module: Option<&'a str>) -> CompileResult<Option<&'a str>> {
        if let (Some(requested), Some(original)) = (module, self.replay_module.as_deref())
            && requested != original
        {
            return Err(crate::CompileError::ModuleSelection(format!(
                "artifact preparation belongs to module '{original}'; cannot select '{requested}'"
            )));
        }
        Ok(module.or(self.replay_module.as_deref()))
    }

    pub(crate) fn resolved_module<'a>(
        &'a self,
        requested: Option<&'a str>,
    ) -> CompileResult<&'a str> {
        let requested = self.selected_module(requested)?;
        let ordinary: Vec<_> = self.module_names().collect();
        if let Some(name) = requested {
            let connect = self.analyzed.source.items.iter().any(|item| matches!(item, crate::ast::Item::ConnectModule(module) if module.name == name));
            if connect && ordinary.contains(&name) {
                return Err(crate::CompileError::ModuleSelection(format!(
                    "'{name}' names both an ordinary module and a connect module"
                )));
            }
            if connect || ordinary.contains(&name) {
                return Ok(name);
            }
            return Err(crate::CompileError::ModuleSelection(format!(
                "module '{name}' not found; the file declares: {}",
                ordinary.join(", ")
            )));
        }
        // A configuration is selected by name: its copies never make an
        // unnamed selection ambiguous.
        let ordinary: Vec<_> = self
            .analyzed
            .source
            .items
            .iter()
            .filter_map(|item| match item {
                crate::ast::Item::Module(module)
                    if !module.is_interface && !module.is_binding_copy() =>
                {
                    Some(module.name.as_str())
                }
                _ => None,
            })
            .collect();
        match ordinary.as_slice() {
            [name] => Ok(*name),
            [] => Err(crate::CompileError::ModuleSelection(
                "the file declares no module".into(),
            )),
            names => Err(crate::CompileError::unselected_module(names)),
        }
    }

    pub(crate) fn analysis_for_module(
        &self,
        name: &str,
        measurements: &mut crate::metrics::MetricsRecorder,
    ) -> CompileResult<std::borrow::Cow<'_, crate::semantic::AnalyzedFile>> {
        let contextual = self.analyzed.source.items.iter().any(|item| {
            matches!(item,
            crate::ast::Item::Module(module) | crate::ast::Item::ConnectModule(module)
            if module.reference_sources.is_some())
        });
        if !self.analyzed.deferred_hierarchy
            && (!contextual || self.analyzed.selected_root.as_deref() == Some(name))
        {
            return Ok(std::borrow::Cow::Borrowed(&self.analyzed));
        }
        measurements.checkpoint(crate::PipelinePhase::Semantic)?;
        let started = web_time::Instant::now();
        let mut analyzed = crate::semantic::SemanticAnalyzer::new()
            .discarding_output_tasks(self.analyzed.discard_output_tasks)
            .with_limexp(self.analyzed.limexp)
            .analyze_selected(&self.analyzed.source, Some(name))?;
        analyzed.discipline_resolution = self.analyzed.discipline_resolution;
        analyzed.terminal_charges = self.analyzed.terminal_charges;
        analyzed.source_specialization = self.analyzed.source_specialization.clone();
        measurements.record(crate::PipelinePhase::Semantic, started.elapsed());
        measurements.metrics_mut().module_count =
            crate::metrics::usize_to_u64(analyzed.modules.len());
        Ok(std::borrow::Cow::Owned(analyzed))
    }

    pub fn is_connect_library(&self) -> bool {
        self.module_names().next().is_none()
            && self.analyzed.source.items.iter().any(|item| {
                matches!(
                    item,
                    crate::ast::Item::ConnectModule(_) | crate::ast::Item::ConnectRules(_)
                )
            })
    }

    /// Ordinary modules in declaration order, excluding connect modules.
    pub fn module_names(&self) -> impl Iterator<Item = &str> {
        self.analyzed
            .source
            .items
            .iter()
            .filter_map(|item| match item {
                crate::ast::Item::Module(module) if !module.is_interface => {
                    Some(module.name.as_str())
                }
                _ => None,
            })
    }

    pub fn dependencies(&self) -> &[PreparedSourceDependency] {
        &self.dependencies
    }

    /// Absent higher-priority header candidates for a host compilation.
    pub fn missing_headers(&self) -> std::sync::Arc<[PathBuf]> {
        self.missing_headers.clone()
    }

    pub fn metrics(&self) -> &PipelineMetrics {
        &self.metrics
    }

    /// Nonfatal findings mapped to the exact source closure prepared here.
    pub fn diagnostics(&self) -> &[crate::SourceCompileDiagnostic] {
        &self.diagnostics
    }

    pub fn connect_specification(&self) -> ConnectSpecification {
        ConnectSpecification {
            source_identity: crate::canonical_ir::source_identity(&self.source),
            source: self
                .analyzed
                .connect_rules
                .has_declarations()
                .then(|| std::sync::Arc::from(self.source.as_str())),
            builtin_delegations: crate::connect::library::equivalent_declarations(
                &self.source,
                &self.analyzed.source,
                &self.analyzed.connect_rules,
            ),
            rules: self.analyzed.connect_rules.clone(),
            disciplines: self.analyzed.disciplines.clone(),
            declares_module: self.module_names().next().is_some(),
        }
    }

    /// Retain active connection declarations and authored bodies without
    /// requiring an ordinary device module or generating executable code.
    pub fn connection_artifact(&self) -> Option<crate::ConnectionLibraryArtifact> {
        self.analyzed.connect_rules.has_declarations().then(|| {
            crate::ConnectionLibraryArtifact::from_prepared(&self.source_package, &self.source)
        })
    }

    /// Select from this already analyzed closure without parsing it again.
    pub fn connection_configuration(
        &self,
        block: &str,
    ) -> Result<crate::ConnectionConfiguration, String> {
        self.analyzed
            .connect_rules
            .select_block(block)
            .map_err(|error| error.to_string())?;
        Ok(crate::ConnectionConfiguration::selected(
            crate::ConnectionLibraryArtifact::from_prepared(&self.source_package, &self.source),
            block,
        ))
    }

    /// Elaborate with an explicit design configuration. The immutable original
    /// preparation remains reusable for a different selection.
    pub fn compile_runtime_with_connections(
        &self,
        module: Option<&str>,
        configuration: &crate::ConnectionConfiguration,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledRuntimeFile> {
        VerilogACompiler::new(self.compiler_options.clone()).compile_prepared_runtime_with_control(
            self,
            self.selected_module(module)?,
            Some(configuration),
            control,
        )
    }

    pub fn compile_runtime(&self, module: Option<&str>) -> CompileResult<CompiledRuntimeFile> {
        self.compile_runtime_with_control(module, &NoPipelineControl)
    }

    /// Resolve an error returned by this preparation's compilation methods
    /// against its original source documents. Do not pass an error from a
    /// different source snapshot. Mapping never rereads the filesystem and
    /// leaves locations absent when the compiler did not supply a span.
    pub fn diagnostics_for_error(
        &self,
        error: &crate::CompileError,
    ) -> Vec<crate::SourceCompileDiagnostic> {
        match self.replay_configuration.as_deref() {
            Some(configuration) => {
                self.diagnostics_for_error_with_connections(configuration, error)
            }
            None => self.source_map.diagnostics(&self.source, error),
        }
    }

    /// Map configured-compilation errors against the frozen device or library.
    /// External library locations refer to its retained preprocessed document;
    /// original include/macro coordinates are not part of library transport.
    pub fn diagnostics_for_error_with_connections(
        &self,
        configuration: &crate::ConnectionConfiguration,
        error: &crate::CompileError,
    ) -> Vec<crate::SourceCompileDiagnostic> {
        let original = self.source_map.diagnostics(&self.source, error);
        let external =
            crate::compile_diagnostics(configuration.library().preprocessed_source(), error);
        original
            .into_iter()
            .zip(external)
            .map(|(original, external)| {
                if external
                    .span
                    .as_ref()
                    .is_some_and(|span| span.source_id == 1)
                {
                    crate::connection_configuration::library_diagnostic(configuration, external)
                } else {
                    original
                }
            })
            .collect()
    }

    /// Compile one selected module with the options frozen at preparation.
    /// The returned metrics include the shared preparation prefix as provenance;
    /// progress callbacks only announce work actually performed by this call.
    pub fn compile_runtime_with_control(
        &self,
        module: Option<&str>,
        control: &dyn PipelineControl,
    ) -> CompileResult<CompiledRuntimeFile> {
        VerilogACompiler::new(self.compiler_options.clone()).compile_prepared_runtime_with_control(
            self,
            self.selected_module(module)?,
            self.replay_configuration.as_deref(),
            control,
        )
    }
}

pub(crate) fn runtime_source_identity(
    source: &str,
    module: &str,
    assignments: &[u8; 32],
    mode: crate::connect::ResolutionMode,
) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(b"rspice.runtime-source\0");
    hash.update(&(source.len() as u64).to_le_bytes());
    hash.update(source.as_bytes());
    hash.update(&(module.len() as u64).to_le_bytes());
    hash.update(module.as_bytes());
    hash.update(assignments);
    if mode == crate::connect::ResolutionMode::Detail {
        hash.update(crate::connect::ResolutionMode::DETAIL_FLAG.as_bytes());
    }
    *hash.finalize().as_bytes()
}

impl VerilogACompiler {
    /// Recover the exact retained input of an already validated runtime. This
    /// never opens a source path; its containing registration owns provenance.
    /// The preparation is bound to the artifact's root module and assignments.
    /// Default compilation reuses its captured connection configuration; an
    /// explicit configuration replaces that selection.
    pub fn prepare_artifact_runtime_source(
        &self,
        artifact: &crate::canonical_ir::CanonicalIrArtifact,
        control: &dyn PipelineControl,
    ) -> CompileResult<PreparedRuntimeSource> {
        artifact.validate().map_err(Self::canonical_ir_error)?;
        let source = artifact
            .connections
            .source()
            .or(artifact.parameter_source.as_deref())
            .ok_or_else(|| {
                crate::CompileError::ModuleSelection(
                    "runtime has no retained hierarchy source; recompile it".into(),
                )
            })?;
        let mut measurements = crate::metrics::MetricsRecorder::with_control(source.len(), control);
        let parameters: Vec<_> = artifact
            .source_specialization
            .iter()
            .map(|(name, value)| (name.as_str(), value.clone()))
            .collect();
        let analyzed = self.analyze_preprocessed_with_parameters(
            &artifact.metadata.source_package,
            source,
            Some(&artifact.hir.module_name),
            &parameters,
            Some(&artifact.metadata),
            &mut measurements,
        )?;
        let source_map = crate::prepared_diagnostics::PreparedSourceMap::from_preprocessed(
            &artifact.metadata.source_package,
            source,
        );
        let diagnostics = source_map.warnings(source, &analyzed.warnings);
        Ok(PreparedRuntimeSource {
            source_package: artifact.metadata.source_package.to_string(),
            replay_module: Some(artifact.hir.module_name.clone()),
            replay_configuration: artifact.connections.configuration().cloned().map(Box::new),
            source: source.to_owned(),
            analyzed,
            dependencies: Vec::new(),
            missing_headers: Default::default(),
            compiler_options: CompilerOptions {
                limexp: artifact.metadata.limexp_mode(),
                discipline_resolution: artifact.metadata.discipline_resolution(),
                ..self.options.clone()
            },
            metrics: measurements.finish(),
            diagnostics,
            source_map,
            unit_files: Vec::new(),
            replay_origins: crate::canonical_ir::digital::DigitalSourceOrigins::of(
                &artifact.digital,
            )
            .with_reads(&artifact.hir.discrete_reads),
        })
    }
}
