//! What one model file holds, as a run reads it: the sheet that adds model
//! files lists it, whether the file was read from a disk or handed over by a
//! browser.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rspice_core_netlist::library::LibParseResult;
use serde::{Deserialize, Serialize};

use crate::ModelType;

/// One definition a file holds that a run passes over, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedDefinition {
    /// The `.model` or `.subckt`, when the file names it.
    pub name: Option<String>,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
    pub reason: String,
}

/// What one model file holds, as a run reads it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelFileContents {
    /// Each model with its type, once, in the order the file first defines
    /// it, in any section.
    pub models: Vec<(String, ModelType)>,
    /// Each subcircuit, once, in the order the file first defines it.
    pub subcircuits: Vec<String>,
    /// The sections a `.lib` card can choose, as the file spells them.
    pub sections: Vec<String>,
    /// The parameters it sets with `.param` outside its subcircuits, or
    /// those of the files it includes, each once: a foundry's switches file
    /// holds nothing else.
    #[serde(default)]
    pub parameters: Vec<String>,
    /// The Verilog-A modules of the file, or of the files it names with
    /// `.hdl`.
    pub veriloga_modules: Vec<String>,
    /// Definitions a run passes over. An encrypted one is named as such and
    /// never read.
    pub skipped: Vec<SkippedDefinition>,
    /// Every other file it reads, depth first from the file itself, each
    /// with its depth below the file: its include tree.
    pub includes: Vec<(usize, PathBuf)>,
    /// What a Touchstone file describes; it holds none of the rest.
    #[serde(default)]
    pub touchstone: Option<crate::TouchstoneFile>,
}

impl ModelFileContents {
    /// Whether the project copies the file rather than linking it, unless
    /// the engineer says otherwise: a file with no sections and no includes
    /// of other files travels with the project; a process library stays
    /// where its other files are.
    #[must_use]
    pub fn copied_by_default(&self) -> bool {
        self.sections.is_empty() && self.includes.is_empty()
    }

    /// What `result`, the reading of `root`, holds.
    #[must_use]
    pub fn of(root: &Path, result: &LibParseResult) -> Self {
        let mut models = Vec::new();
        let mut seen_models = BTreeSet::new();
        let mut subcircuits = Vec::new();
        let mut seen_subcircuits = BTreeSet::new();
        let scopes = std::iter::once((&result.top_level_models, &result.top_level_subcircuits))
            .chain(
                result
                    .sections
                    .iter()
                    .map(|section| (&section.models, &section.subcircuits)),
            );
        for (scope_models, scope_subcircuits) in scopes {
            for model in scope_models {
                if seen_models.insert(model.name.to_ascii_lowercase()) {
                    models.push((model.name.clone(), ModelType::from_name(&model.spice_type)));
                }
            }
            for subcircuit in scope_subcircuits {
                if seen_subcircuits.insert(subcircuit.name.to_ascii_lowercase()) {
                    subcircuits.push(subcircuit.name.clone());
                }
            }
        }
        let mut skipped = result
            .encrypted
            .iter()
            .map(|block| SkippedDefinition {
                name: block.name.clone(),
                file: block.file.clone(),
                line: Some(block.line),
                reason: "it is encrypted, and RSpice does not decrypt vendor models".to_owned(),
            })
            .collect::<Vec<_>>();
        skipped.extend(
            result
                .errors
                .iter()
                .filter(|error| error.definition.is_some())
                .map(|error| SkippedDefinition {
                    name: error.definition.clone(),
                    file: error.file.clone(),
                    line: error.line,
                    reason: error.message.clone(),
                }),
        );
        let veriloga_modules = result
            .resolved_sources
            .iter()
            .filter(|source| is_veriloga(&source.path))
            .flat_map(|source| veriloga_module_names(&source.content))
            .collect();
        let mut seen_parameters = BTreeSet::new();
        let parameters = result
            .resolved_sources
            .iter()
            .filter(|source| !is_veriloga(&source.path))
            .flat_map(|source| {
                rspice_core_netlist::library::parameter_names(&source.path, &source.content)
            })
            .filter(|name| seen_parameters.insert(name.to_ascii_lowercase()))
            .collect();
        Self {
            models,
            subcircuits,
            sections: result
                .section_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            parameters,
            veriloga_modules,
            skipped,
            includes: include_tree(root, result),
            touchstone: result
                .resolved_sources
                .iter()
                .find(|source| source.path == root)
                .and_then(|source| crate::read_touchstone(root, &source.bytes).ok().flatten()),
        }
    }
}

/// The files `root` reads, depth first, each under the first file that
/// names it, with its depth below `root`.
fn include_tree(root: &Path, result: &LibParseResult) -> Vec<(usize, PathBuf)> {
    let mut tree = Vec::new();
    let mut placed = BTreeSet::from([root.to_path_buf()]);
    let mut stack = vec![(0usize, root.to_path_buf())];
    while let Some((depth, owner)) = stack.pop() {
        if depth > 0 {
            tree.push((depth, owner.clone()));
        }
        let mut children = result
            .resolved_dependencies
            .iter()
            .filter(|edge| edge.owner == owner)
            .map(|edge| edge.target.clone())
            .filter(|target| placed.insert(target.clone()))
            .collect::<Vec<_>>();
        children.dedup();
        stack.extend(children.into_iter().rev().map(|child| (depth + 1, child)));
    }
    tree
}

/// Whether `path` is written under a Verilog-A source's extension.
#[must_use]
pub fn is_veriloga(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["va", "vams"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// The modules a Verilog-A source declares, in order: each `module` or
/// `macromodule` keyword outside a comment, with the name after it.
fn veriloga_module_names(text: &str) -> Vec<String> {
    let mut code = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("//") {
            rest = after.find('\n').map_or("", |end| &after[end..]);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.find("*/").map_or("", |end| &after[end + 2..]);
            code.push(' ');
        } else {
            let next = rest.chars().next().unwrap_or(' ');
            code.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    let mut words = code
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '\\'))
        .filter(|word| !word.is_empty());
    let mut names = Vec::new();
    while let Some(word) = words.next() {
        if (word == "module" || word == "macromodule")
            && let Some(name) = words.next()
        {
            names.push(name.to_owned());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn veriloga_modules_are_named_outside_comments() {
        let text = "// module commented\n/* module hidden */\n`include \"disciplines.vams\"\nmodule opamp(inp, inn, out);\nendmodule\nmacromodule buf(a, b);\nendmodule\n";
        assert_eq!(veriloga_module_names(text), ["opamp", "buf"]);
    }

    #[test]
    fn a_process_library_is_linked_and_a_single_file_copied() {
        let single = ModelFileContents {
            models: vec![("d1".to_owned(), ModelType::Diode)],
            ..ModelFileContents::default()
        };
        assert!(single.copied_by_default());
        let sectioned = ModelFileContents {
            sections: vec!["tt".to_owned()],
            ..ModelFileContents::default()
        };
        assert!(!sectioned.copied_by_default());
        let including = ModelFileContents {
            includes: vec![(1, PathBuf::from("devices.inc"))],
            ..ModelFileContents::default()
        };
        assert!(!including.copied_by_default());
    }
}
