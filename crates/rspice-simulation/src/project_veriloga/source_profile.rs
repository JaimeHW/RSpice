//! Source selection, syntax-only survey and portable project source cards.
//! These all read the sealed graph under the build profile used by the worker.
use super::{
    build_profile::{
        VerilogABuildProfile, project_bundle_as_virtual_with_profile,
        resolve_veriloga_build_profile,
    },
    project_virtual_compile_limits,
};
use rspice_design::project_sources::{ProjectSourceBundle, project_veriloga_bundle_source_key};
use rspice_veriloga::{VerilogACompiler, VirtualSourceBundle, VirtualSourceFile};
use rspice_vocabulary::product::ProjectId;

/// One module a source declares, with its ports in declaration order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredModule {
    pub name: String,
    pub ports: Vec<String>,
    /// The declaration that supplies this view in an ordered compilation.
    pub declaration: Option<DeclaringFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaringFile {
    pub path: String,
    pub view: rspice_design::library::ViewType,
}

/// What a Verilog-A source declares: its top modules, the ones no other
/// module in the same source instantiates, first-in-the-root-file first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSurvey {
    pub tops: Vec<DeclaredModule>,
}

/// Survey a proposed root under the chosen profile before creating the
/// project. All paths are relative to the selected source tree, so a source
/// at `models/dut.va` can include `../common/gain.vh` inside that tree.
pub fn survey_veriloga_import(
    root: &str,
    files: impl IntoIterator<Item = VirtualSourceFile>,
    profile: &VerilogABuildProfile,
) -> Result<ModuleSurvey, String> {
    survey_import_closure(root, files, profile).map(|(survey, _)| survey)
}

/// The exact files reached while surveying the selected compilation.
pub fn survey_import_closure(
    root: &str,
    files: impl IntoIterator<Item = VirtualSourceFile>,
    profile: &VerilogABuildProfile,
) -> Result<(ModuleSurvey, rspice_veriloga::VirtualSourceClosure), String> {
    profile.validate()?;
    let bundle = profile.virtual_sources(root, files, profile.include_paths.iter().cloned())?;
    survey(&bundle, profile)
}

/// Survey a saved bundle without consulting any host file.
pub fn survey_veriloga_bundle(bundle: &ProjectSourceBundle) -> Result<ModuleSurvey, String> {
    let profile = resolve_veriloga_build_profile(bundle)?.profile;
    survey(
        &project_bundle_as_virtual_with_profile(bundle, &profile)?,
        &profile,
    )
    .map(|(survey, _)| survey)
}

fn survey(
    bundle: &VirtualSourceBundle,
    profile: &VerilogABuildProfile,
) -> Result<(ModuleSurvey, rspice_veriloga::VirtualSourceClosure), String> {
    use rspice_design::library::ViewType;
    use rspice_veriloga::ast::SourceLanguage;

    let (text, closure) = VerilogACompiler::new(profile.compiler_options())
        .preprocess_virtual_source_mapped(bundle, project_virtual_compile_limits())
        .map_err(|error| error.to_string())?;
    let root = closure
        .dependency_closure
        .first()
        .ok_or("No root in the source closure")?;
    let survey = if profile.unit_roots.is_empty() {
        declared_modules(&root.logical_path, &root.source, text.source())?
    } else {
        // Survey the ordered source once. The preprocessor owns the
        // mapping, including declarations expanded from a header.
        survey_modules(
            &root.logical_path,
            "",
            text.source(),
            &profile.entry_modules,
            |module| {
                let path = text.physical_path(module.span.start as usize)?;
                let view = match module.language {
                    SourceLanguage::SystemVerilog => ViewType::SystemVerilog,
                    SourceLanguage::Verilog2005 => ViewType::Verilog,
                    SourceLanguage::VerilogAms
                        if ViewType::of_hdl_root(path) == Some(ViewType::VerilogA) =>
                    {
                        ViewType::VerilogA
                    }
                    SourceLanguage::VerilogAms => ViewType::VerilogAms,
                };
                Some(DeclaringFile {
                    path: path.to_owned(),
                    view,
                })
            },
        )?
    };
    Ok((survey, closure))
}

fn parse_syntax(
    root: &str,
    preprocessed: &str,
) -> Result<rspice_veriloga::ast::SourceFile, String> {
    let mut sources = rspice_veriloga::SourceMap::new();
    let source_id = sources.add_source_mut(root, preprocessed);
    let tokens = rspice_veriloga::Lexer::new(preprocessed, source_id)
        .collect_tokens()
        .map_err(|error| error.to_string())?;
    // Names, ports and instances are all a survey reads, and it runs on the
    // editor's thread: the source is read as written, so no constant
    // function runs (see `Parser::reading_syntax_only`).
    rspice_veriloga::Parser::new(&tokens)
        .reading_syntax_only()
        .parse()
        .map_err(|error| error.to_string())
}

/// The modules `preprocessed`, the expanded text of `root`, declares: its top
/// modules, first-in-the-root-file first.
pub fn declared_modules(
    root: &str,
    root_source: &str,
    preprocessed: &str,
) -> Result<ModuleSurvey, String> {
    survey_modules(root, root_source, preprocessed, &[], |_| None)
}

fn survey_modules(
    root: &str,
    root_source: &str,
    preprocessed: &str,
    entries: &[String],
    declaration: impl Fn(&rspice_veriloga::ast::Module) -> Option<DeclaringFile>,
) -> Result<ModuleSurvey, String> {
    let file = parse_syntax(root, preprocessed)?;
    let modules = file
        .items
        .iter()
        .filter_map(|item| match item {
            rspice_veriloga::ast::Item::Module(module) => Some(module),
            _ => None,
        })
        .collect::<Vec<_>>();
    if modules.is_empty() {
        return Err(format!("{root} declares no module"));
    }
    for entry in entries {
        if !modules.iter().any(|module| module.name == entry.as_str()) {
            return Err(format!("The source unit declares no module '{entry}'."));
        }
    }
    let instantiated = modules
        .iter()
        .copied()
        .flat_map(|module| {
            // An instance a generate block writes instantiates its module
            // whichever branch or count the block elaborates to.
            let blocks = module
                .generates
                .iter()
                .flat_map(|construct| construct.written_blocks());
            module
                .instances
                .iter()
                .chain(blocks.flat_map(|block| block.items.instances.iter()))
        })
        .map(|instance| instance.module.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let root_order = root_file_module_order(root_source);
    let mut declared = modules
        .iter()
        .enumerate()
        .map(|(position, module)| {
            let in_root = root_order
                .iter()
                .position(|name| name.as_str() == module.name.as_str())
                .unwrap_or(usize::MAX);
            let top = !instantiated.contains(module.name.as_str());
            let module = DeclaredModule {
                name: module.name.to_string(),
                declaration: declaration(module),
                ports: module
                    .ports
                    .iter()
                    .map(|port| port.name.to_string())
                    .collect(),
            };
            ((in_root, position), top, module)
        })
        .collect::<Vec<_>>();
    declared.sort_by_key(|(order, _, _)| *order);
    // A source whose modules all instantiate one another has no top, and then
    // every module is a candidate.
    let any_top = declared.iter().any(|(_, top, _)| *top);
    Ok(ModuleSurvey {
        tops: declared
            .into_iter()
            .filter(|(_, top, module)| {
                if entries.is_empty() {
                    *top || !any_top
                } else {
                    entries.contains(&module.name)
                }
            })
            .map(|(_, _, module)| module)
            .collect(),
    })
}

/// The modules the root file itself declares, in the order it declares them.
///
/// The preprocessed text interleaves included files with the root, so it
/// cannot say which module the author wrote first in the root; the root's own
/// tokens can.
fn root_file_module_order(root: &str) -> Vec<String> {
    let mut sources = rspice_veriloga::SourceMap::new();
    let source_id = sources.add_source_mut("root", root);
    let Ok(tokens) = rspice_veriloga::Lexer::new(root, source_id).collect_tokens() else {
        return Vec::new();
    };
    tokens
        .windows(2)
        .filter(|pair| {
            matches!(
                pair[0].kind,
                rspice_veriloga::TokenKind::Module | rspice_veriloga::TokenKind::Macromodule
            ) && pair[1].kind == rspice_veriloga::TokenKind::Identifier
        })
        .filter_map(|pair| pair[1].text.clone())
        .collect()
}

/// An exported project directive and its exact active files, all named
/// relative to the deck. No build profile, host file or project is needed
/// to read the result.
#[derive(Debug)]
pub struct ProjectSourceExport {
    pub directive: String,
    pub files: Vec<VirtualSourceFile>,
}

/// Project preprocessing records include edges, but a table or noise spectrum
/// contributes only its selected document. Replay those lookups through the
/// same preprocessor before shortening a file-backed bundle's paths.
struct ExportPaths<'a> {
    prefix: &'a str,
    roots: &'a [String],
    files: std::collections::HashMap<String, &'a rspice_veriloga::VirtualSourceDependency>,
    limits: rspice_veriloga::SourceProviderLimits,
}

impl<'a> ExportPaths<'a> {
    fn lookup(
        &self,
        including: &str,
        requested: &str,
        prefix: &str,
    ) -> Result<Option<&'a rspice_veriloga::VirtualSourceDependency>, String> {
        fn relative<'p>(path: &'p str, prefix: &str) -> &'p str {
            if path == prefix.trim_end_matches('/') {
                ""
            } else {
                path.strip_prefix(prefix).unwrap_or(path)
            }
        }
        let source = relative(including, prefix);
        let refusal = |detail: &str| {
            format!("Cannot export '{requested}' from '{source}' losslessly. {detail}")
        };
        if requested.starts_with('/') || requested.contains(['\\', ':']) {
            return Err(refusal("Use a relative path with forward slashes."));
        }
        let parent = source.rsplit_once('/').map_or("", |(parent, _)| parent);
        let directories = std::iter::once(parent)
            .chain(self.roots.iter().map(|root| relative(root, prefix)))
            .chain(std::iter::once(""));
        for directory in directories {
            let mut parts: Vec<_> = directory
                .split('/')
                .filter(|part| !part.is_empty())
                .collect();
            for part in requested.split('/') {
                match part {
                    "." => {}
                    ".." => {
                        parts
                            .pop()
                            .ok_or_else(|| refusal("A search would leave the source tree."))?;
                    }
                    _ => parts.push(part),
                }
            }
            let candidate = format!("{prefix}{}", parts.join("/"));
            if let Some(&actual) = self.files.get(&candidate.to_lowercase()) {
                if candidate != actual.logical_path {
                    return Err(refusal(&format!(
                        "The spelling differs in case from '{}'.",
                        actual.logical_path
                    )));
                }
                return Ok(Some(actual));
            }
        }
        Ok(None)
    }
}

impl rspice_veriloga::SourceProvider for ExportPaths<'_> {
    fn limits(&self) -> rspice_veriloga::SourceProviderLimits {
        self.limits
    }

    fn load_root(
        &self,
        root: &std::path::Path,
    ) -> Result<rspice_veriloga::SourceDocument, rspice_veriloga::PreprocessorError> {
        let file = self
            .files
            .get(&root.to_string_lossy().to_lowercase())
            .ok_or_else(|| {
                rspice_veriloga::PreprocessorError::new(
                    "Missing export root",
                    Some(root.to_path_buf()),
                    0,
                )
            })?;
        Ok(rspice_veriloga::SourceDocument::provided(
            &file.logical_path,
            &file.source,
        ))
    }

    fn resolve_include(
        &self,
        including: Option<&std::path::Path>,
        _paths: &[std::path::PathBuf],
        requested: &str,
    ) -> Result<Option<rspice_veriloga::SourceDocument>, rspice_veriloga::PreprocessorError> {
        let source = including
            .and_then(std::path::Path::to_str)
            .unwrap_or_default();
        let error = |message: String| {
            rspice_veriloga::PreprocessorError::new(
                message,
                including.map(std::path::Path::to_path_buf),
                0,
            )
        };
        let original = self.lookup(source, requested, "").map_err(&error)?;
        if !self.prefix.is_empty() {
            let relocated = self
                .lookup(source, requested, self.prefix)
                .map_err(&error)?;
            if original.map(|f| &f.logical_path) != relocated.map(|f| &f.logical_path) {
                return Err(error(format!(
                    "Cannot export '{requested}' from '{source}' without changing the selected file."
                )));
            }
        }
        Ok(original
            .map(|doc| rspice_veriloga::SourceDocument::provided(&doc.logical_path, &doc.source)))
    }
}

/// Check every edge against the actual exported names. An include must name
/// the same file both on a case-sensitive filesystem and on Windows. The
/// chosen directory must stay within the export even for a failed lookup.
fn verify_export_paths(
    prefix: &str,
    roots: &[String],
    closure: &rspice_veriloga::VirtualSourceClosure,
    resources: Option<&VerilogACompiler>,
) -> Result<(), String> {
    use rspice_veriloga::SourceDocumentOrigin;
    let limits = project_virtual_compile_limits();
    let paths = ExportPaths {
        prefix,
        roots,
        files: closure
            .dependency_closure
            .iter()
            .filter(|doc| doc.origin == SourceDocumentOrigin::Provider)
            .map(|doc| (doc.logical_path.to_lowercase(), doc))
            .collect(),
        limits: rspice_veriloga::SourceProviderLimits {
            max_dependencies: closure.dependency_closure.len(),
            max_total_source_bytes: closure
                .dependency_closure
                .iter()
                .map(|file| file.source.len())
                .sum(),
            max_include_depth: limits.max_include_depth,
            max_expanded_bytes: limits.max_expanded_bytes,
        },
    };
    for path in paths.files.keys() {
        for (at, _) in path.match_indices('/') {
            if paths.files.contains_key(&path[..at]) {
                return Err(format!(
                    "Cannot export '{path}' because a directory name collides with a file."
                ));
            }
        }
    }
    for edge in &closure.include_graph {
        let winner = paths.lookup(&edge.including_path, &edge.requested_path, prefix)?;
        // A built-in is selected only when no exported file wins.
        let expected = paths.files.get(&edge.included_path.to_lowercase()).copied();
        if winner.map(|f| &f.logical_path) != expected.map(|f| &f.logical_path) {
            return Err(format!(
                "Cannot export the include '{}' from '{}' losslessly. The exported search would no longer select '{}'.",
                edge.requested_path, edge.including_path, edge.included_path
            ));
        }
    }
    if let Some(compiler) = resources {
        let root = closure
            .dependency_closure
            .first()
            .ok_or("Missing export root")?;
        compiler
            .provider_source_dependencies(&paths, std::path::Path::new(&root.logical_path))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Relocate one project card, keeping the deck's instance alias and the
/// exact module selected by its source key. An alias alone cannot recover
/// that name, e.g. after escaping or disambiguating two cells named alike.
pub fn export_project_veriloga_source(
    project: ProjectId,
    bundle: &ProjectSourceBundle,
    line: &str,
    folder: &str,
) -> Result<ProjectSourceExport, String> {
    use rspice_core::netlist::{lexer::quote_deck_path, parse_veriloga_source_directive};
    use rspice_veriloga::{SourceDocumentOrigin, ast::Item};

    let field = |value: &str| {
        quote_deck_path(value).ok_or_else(|| {
            format!("Cannot export {value:?} losslessly on a Verilog-A source card.")
        })
    };
    if folder.contains(['\\', ':'])
        || folder
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(format!(
            "Invalid relative Verilog-A export folder {folder:?}."
        ));
    }
    let card = parse_veriloga_source_directive(line).ok_or("Invalid project source card")?;
    let alias = card
        .model_name
        .as_deref()
        .ok_or("Missing project source alias")?;
    let key = card
        .file_path
        .to_str()
        .ok_or("Invalid project source key")?;
    if card.standalone() || card.selected_module.is_some() {
        return Err("A sealed project directive cannot override its build settings.".into());
    }
    let profile = resolve_veriloga_build_profile(bundle)?.profile;
    let sealed = project_bundle_as_virtual_with_profile(bundle, &profile)?;
    if sealed.unit_roots().len() > 1 || !sealed.root_languages().is_empty() {
        return Err(
            "A standalone HDL card cannot preserve this project's root order or language overrides."
                .to_owned(),
        );
    }
    let compiler = VerilogACompiler::new(profile.compiler_options());
    let (text, closure) = compiler
        .preprocess_virtual_source(&sealed, project_virtual_compile_limits())
        .map_err(|error| error.to_string())?;
    let syntax = parse_syntax(sealed.root_path(), &text)?;
    let selected = syntax.items.iter().filter_map(|item| match item {
        Item::Module(module) | Item::ConnectModule(module) => Some(module.name.as_str()),
        _ => None,
    }).find(|name| project_veriloga_bundle_source_key(project, bundle, name).is_ok_and(|candidate| candidate == key))
        .ok_or_else(|| format!("The selected module or source of '{alias}' has changed since the deck was generated."))?;
    profile.validate_selected_module(selected)?;

    // File-backed bundles encode each absolute path as logical components.
    // Strip the directory shared by every active file and search root.
    let mut prefix = if bundle.file().is_some() {
        sealed
            .root_path()
            .rfind('/')
            .map_or("", |at| &sealed.root_path()[..=at])
    } else {
        ""
    };
    while !prefix.is_empty()
        && (closure
            .dependency_closure
            .iter()
            .filter(|file| file.origin == SourceDocumentOrigin::Provider)
            .any(|file| !file.logical_path.starts_with(prefix))
            || sealed
                .include_paths()
                .iter()
                .any(|dir| !dir.starts_with(prefix) && dir != prefix.trim_end_matches('/')))
    {
        prefix = prefix[..prefix.len() - 1]
            .rfind('/')
            .map_or("", |at| &prefix[..=at]);
    }
    // Some requests rely on the entire logical path from the bundle root,
    // even when every reached file sits under one common directory.
    // Only file-dependent operators need the extra pass. The compiler
    // chooses the actual names, including nested macros and string parameters.
    let resources =
        (text.contains("$table_model") || text.contains("noise_table")).then_some(&compiler);
    if let Err(error) = verify_export_paths(prefix, sealed.include_paths(), &closure, resources) {
        if prefix.is_empty() {
            return Err(error);
        }
        prefix = "";
        verify_export_paths(prefix, sealed.include_paths(), &closure, resources)?;
    }
    let relocate = |path: &str| {
        if path == prefix.trim_end_matches('/') {
            folder.to_owned()
        } else {
            format!("{folder}/{}", path.strip_prefix(prefix).unwrap_or(path))
        }
    };
    let mut directive = format!(
        ".veriloga {} {alias} module={}",
        field(&relocate(sealed.root_path()))?,
        field(selected)?
    );
    if let Some(mode) = profile.discipline_resolution {
        directive.push_str(" discipline_resolution=");
        directive.push_str(mode.keyword());
    }
    // The sealed resolver tries the bundle root last. Even an otherwise
    // empty profile has that final root, which also gives each independent
    // bundle its own compilation unit in the exported deck.
    for root in sealed
        .include_paths()
        .iter()
        .map(|dir| relocate(dir))
        .chain(std::iter::once(folder.to_owned()))
    {
        directive.push_str(&format!(" incdir={}", field(&root)?));
    }
    for name in &profile.preprocessor.undefines {
        directive.push_str(&format!(" undef={name}"));
    }
    for (name, value) in &profile.preprocessor.defines {
        directive.push_str(&format!(" define={}", field(&format!("{name}={value}"))?));
    }
    let files = closure
        .dependency_closure
        .into_iter()
        .filter(|file| file.origin == SourceDocumentOrigin::Provider)
        .map(|document| VirtualSourceFile::new(relocate(&document.logical_path), document.source))
        .collect();
    Ok(ProjectSourceExport { directive, files })
}
