//! Provider-backed files used by noise operators. Resolve after conditional
//! expansion (and across the complete unit), before sealing the dependencies.
//! A retained parameter source is re-parsed without a provider on the worker.
//! Carry the exact bytes there, once per file, as data rather than HDL text.
use super::*;
use crate::ast::{Expression, Item, Module, ParamType};
use crate::lexer::{Lexer, TokenKind};
use crate::noise_spectrum::MARKER;

/// Candidate file overrides for one compilation, shared by all source keys.
/// An absent profile allocates nothing. Lookup is indexed by module, so a
/// table never scans the instances of unrelated models.
#[derive(Debug, Clone, Default)]
pub struct SpectrumParameters(Option<std::sync::Arc<Parameters>>);

#[derive(Debug)]
struct Parameters {
    entries: Vec<(String, String, String)>,
    digest: [u8; 32],
}

impl From<Vec<(String, String, String)>> for SpectrumParameters {
    fn from(mut entries: Vec<(String, String, String)>) -> Self {
        if entries.is_empty() {
            return Self::default();
        }
        for (module, name, _) in &mut entries {
            module.make_ascii_lowercase();
            name.make_ascii_lowercase();
        }
        entries.sort_unstable();
        entries.dedup();
        let mut hash = blake3::Hasher::new();
        hash.update(b"rspice.spectrum-parameters/v1\0");
        for (module, name, value) in &entries {
            for field in [module, name, value] {
                hash.update(&(field.len() as u64).to_le_bytes());
                hash.update(field.as_bytes());
            }
        }
        Self(Some(std::sync::Arc::new(Parameters {
            entries,
            digest: *hash.finalize().as_bytes(),
        })))
    }
}

impl SpectrumParameters {
    pub fn identity(&self) -> Option<&[u8; 32]> {
        self.0.as_deref().map(|p| &p.digest)
    }

    fn for_module(&self, module: &str) -> &[(String, String, String)] {
        let Some(parameters) = &self.0 else {
            return &[];
        };
        let module = module.to_ascii_lowercase();
        let first = parameters
            .entries
            .partition_point(|(name, _, _)| *name < module);
        let end = parameters
            .entries
            .partition_point(|(name, _, _)| *name <= module);
        &parameters.entries[first..end]
    }
}

impl PartialEq for SpectrumParameters {
    fn eq(&self, other: &Self) -> bool {
        self.identity() == other.identity()
    }
}
impl Eq for SpectrumParameters {}
impl std::hash::Hash for SpectrumParameters {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.identity().hash(state)
    }
}

impl Preprocessor {
    /// String parameters passed by a host instance. Only references actually
    /// used as the first argument of a noise table trigger provider reads.
    pub fn set_string_overrides(&mut self, overrides: &SpectrumParameters) {
        self.string_overrides.clone_from(overrides);
    }

    /// Parameters that actually selected a source in the last expansion.
    pub fn selected_spectrum_parameters(&self) -> SpectrumParameters {
        self.selected_spectra.clone()
    }

    pub(super) fn capture_spectra(
        &mut self,
        input: &mut PreprocessedSource,
        provider: &dyn SourceProvider,
    ) -> Result<(), PreprocessorError> {
        if !input.source.contains("noise_table") || self.recorder.is_some() {
            return Ok(());
        }
        let source = input.source.as_str();
        let overrides = &self.string_overrides;
        let requests = crate::compile_stack::run(source, || requests(source, overrides));
        // An invalid input belongs to the normal front end and its diagnostics.
        let Ok((requests, selected)) = requests else {
            return Ok(());
        };
        self.selected_spectra = selected;
        let mut seen = HashMap::new();
        let mut files: Vec<(String, PathBuf, Vec<u32>)> = Vec::new();
        for (offset, name) in requests {
            let Some(site) = input.segment_at(offset as usize) else {
                continue;
            };
            let key = (site.logical_path.parent().map(Path::to_owned), name.clone());
            if let Some(&index) = seen.get(&key) {
                let file: &mut (String, PathBuf, Vec<u32>) = &mut files[index];
                file.2.push(offset);
                continue;
            }
            provider.checkpoint()?;
            // An occurrence may replace a missing or empty default. Report
            // the actual file selected by each occurrence at elaboration.
            if name.is_empty() {
                continue;
            }
            let Some(document) =
                provider.resolve_include(Some(&site.logical_path), &self.include_paths, &name)?
            else {
                continue;
            };
            self.record_dependency(provider, &document)?;
            seen.insert(key, files.len());
            files.push((name, document.logical_path, vec![offset]));
        }
        for (name, path, offsets) in files {
            provider.checkpoint()?;
            let mut binding = format!("\n{MARKER}(");
            quote(&mut binding, &name);
            binding.push(',');
            quote(&mut binding, &self.dependency_content[&path]);
            for offset in offsets {
                use std::fmt::Write;
                write!(binding, ",{offset}").expect("write to a string");
            }
            binding.push_str(");\n");
            let limit = provider.limits().max_expanded_bytes;
            let total = input.source.len().saturating_add(binding.len());
            if total > limit {
                return Err(PreprocessorError::resource_limit(
                    SourceResource::ExpandedBytes,
                    total,
                    limit,
                    Some(path),
                    0,
                ));
            }
            input.push_source(&binding, &path, 1);
        }
        Ok(())
    }
}

fn quote(output: &mut String, text: &str) {
    output.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            _ => output.push(ch),
        }
    }
    output.push('"');
}

fn requests(
    source: &str,
    overrides: &SpectrumParameters,
) -> crate::CompileResult<(Vec<(u32, String)>, SpectrumParameters)> {
    let tokens = Lexer::new(source, crate::SourceId::new(0)).collect_tokens()?;
    let mut result = Vec::new();
    let mut syntax = None;
    let mut selected = Vec::new();
    for call in tokens.windows(4) {
        if !matches!(
            call[0].kind,
            TokenKind::Identifier | TokenKind::SystemIdentifier
        ) || !matches!(
            call[0].text.as_deref(),
            Some("noise_table" | "noise_table_log" | "$noise_table" | "$noise_table_log")
        ) || call[1].kind != TokenKind::LParen
            || !matches!(call[3].kind, TokenKind::Comma | TokenKind::RParen)
        {
            continue;
        }
        let Some(value) = call[2].text.as_deref() else {
            continue;
        };
        let offset = call[0].span.start;
        match call[2].kind {
            TokenKind::StringLiteral => result.push((offset, value.to_owned())),
            TokenKind::Identifier => {
                // A declaration, alias or child override can be in another
                // root. Read syntax only, without elaborating any constant code.
                if syntax.is_none() {
                    syntax = Some(
                        crate::parser::Parser::new(&tokens)
                            .reading_syntax_only()
                            .parse()?,
                    );
                }
                let modules: Vec<_> = syntax
                    .as_ref()
                    .unwrap()
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        Item::Module(module) | Item::ConnectModule(module) => Some(module),
                        _ => None,
                    })
                    .collect();
                if let Some(module) = modules
                    .iter()
                    .find(|module| module.span.start <= offset && offset < module.span.end)
                {
                    for file in filenames(module, value, &modules, overrides, &mut selected) {
                        result.push((offset, file));
                    }
                }
            }
            _ => {}
        }
    }
    Ok((result, selected.into()))
}

/// Follow only scalar string parameters that feed this call. Never probe
/// unrelated strings (labels, format arguments, output paths) as files.
fn filenames<'a>(
    owner: &'a Module,
    name: &'a str,
    modules: &[&'a Module],
    overrides: &SpectrumParameters,
    selected: &mut Vec<(String, String, String)>,
) -> BTreeSet<String> {
    let mut pending = vec![(owner, name)];
    let mut seen = HashSet::new();
    let mut result = BTreeSet::new();
    while let Some((module, name)) = pending.pop() {
        if !seen.insert((module.span.start, name)) {
            continue;
        }
        let Some((index, parameter)) = module
            .parameters
            .iter()
            .chain(&module.localparams)
            .enumerate()
            .find(|(_, p)| {
                p.name == name && p.param_type == ParamType::String && p.dimensions.is_empty()
            })
        else {
            continue;
        };
        let mut follow = |owner: &'a Module, expression: &'a Expression| match expression {
            Expression::StringLit(value) => {
                result.insert(value.value.to_string());
            }
            Expression::Identifier(id) => pending.push((owner, id.name.as_str())),
            _ => {}
        };
        if let Some(default) = &parameter.default {
            follow(module, default);
        }
        if index >= module.parameters.len() {
            continue;
        }
        for parent in modules {
            for child in parent
                .instances
                .iter()
                .filter(|child| child.module == module.name)
            {
                for (position, argument) in child.parameters.iter().enumerate() {
                    if argument
                        .name
                        .as_deref()
                        .map_or(position == index, |target| target == name)
                    {
                        follow(parent, &argument.value);
                    }
                }
            }
        }
        for entry @ (_, target, value) in overrides.for_module(&module.name) {
            if target.eq_ignore_ascii_case(name)
                || module
                    .aliasparams
                    .iter()
                    .any(|alias| alias.target == name && target.eq_ignore_ascii_case(&alias.alias))
            {
                selected.push(entry.clone());
                result.insert(value.clone());
            }
        }
    }
    result
}
