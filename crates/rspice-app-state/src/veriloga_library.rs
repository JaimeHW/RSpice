//! The built-in Verilog-A model library: which models ship, by device class
//! and revision, and the source text each is compiled from.
//!
//! The Library page shows this as a read-only library. The sources themselves
//! are embedded by this crate's build script from `models/veriloga`.
//!
//! A compact model is an instance of a device compiled into the engine. A
//! behavioral module is a functional part, which the engine compiles from its
//! source when a deck places it.

use std::collections::BTreeMap;

use rspice_core::device::veriloga_builtins::GeneratedVerilogAParameterDescriptor;
pub use rspice_design::schematic::generated_veriloga_catalog::{
    BUILTIN_VERILOGA_MODELS, BuiltinVerilogAClass, BuiltinVerilogAModel, builtin_veriloga_model,
};

use crate::state::workspace::{ImportClosure, resolve_veriloga_import};

mod module_interface;

pub use module_interface::{ModuleInterface, module_interface, module_parameter_range};

include!(concat!(env!("OUT_DIR"), "/veriloga_sources.rs"));

/// The name the Library page gives the built-in library.
pub const BUILTIN_VERILOGA_LIBRARY: &str = "Verilog-A models";

/// The parameter range shown in the Models browser and in instance properties.
/// Point exclusions are stored separately, even for a union of intervals.
pub fn builtin_parameter_range(parameter: &GeneratedVerilogAParameterDescriptor) -> String {
    use crate::workbench::app_state::parts_index::card_number;
    use std::fmt::Write;
    let mut range = if parameter.interval_clauses.is_empty() {
        interval_in_words(
            (parameter.minimum).map(|lower| (card_number(lower.value), lower.exclusive)),
            (parameter.maximum).map(|upper| (card_number(upper.value), upper.exclusive)),
        )
    } else {
        parameter.interval_clauses.to_owned()
    };
    for &value in parameter.excluded_values {
        if !range.is_empty() {
            range.push(' ');
        }
        let _ = write!(range, "exclude {}", card_number(value));
    }
    range
}

/// The values between two bounds in words, each bound its text and whether
/// the bound itself is refused. Empty with no bound at all.
fn interval_in_words(lower: Option<(String, bool)>, upper: Option<(String, bool)>) -> String {
    let mut text = String::new();
    if let Some((bound, exclusive)) = &lower {
        text.push_str(match (exclusive, upper.is_some()) {
            (true, _) => "above ",
            (false, false) => "at least ",
            (false, true) => "",
        });
        text.push_str(bound);
    }
    if let Some((bound, exclusive)) = &upper {
        text.push_str(match (exclusive, lower.is_some()) {
            (true, true) => " to below ",
            (false, true) => " to ",
            (true, false) => "below ",
            (false, false) => "at most ",
        });
        text.push_str(bound);
    }
    text
}

/// The generated EKV device runs the source equations directly. A MOS card
/// with the same spelling of M is routed through the LEVEL=260 wrapper.
pub fn builtin_parameter_meaning(
    model_name: &str,
    parameter: &GeneratedVerilogAParameterDescriptor,
) -> &'static str {
    if parameter.name.eq_ignore_ascii_case("m") && model_name.eq_ignore_ascii_case("ekv_va") {
        "M enters the EKV equations directly. On a LEVEL=260 card M sets the number of identical parallel copies."
    } else {
        parameter.description
    }
}

/// The embedded file at `path` relative to the model tree, as the tree ships
/// it: with the release patch beside a directory above it applied.
#[must_use]
pub fn builtin_veriloga_source(path: &str) -> Option<String> {
    let text = embedded_file(path)?;
    let read = |file: &str| Ok(embedded_file(file).map(str::to_owned));
    let shipped = rspice_veriloga::patch_shipped_source(path, text, read)
        .unwrap_or_else(|error| panic!("the embedded model tree is the shipped one: {error}"));
    Some(shipped.into_owned())
}

fn embedded_file(path: &str) -> Option<&'static str> {
    VERILOGA_SOURCES
        .binary_search_by_key(&path, |(file, _)| *file)
        .ok()
        .map(|index| VERILOGA_SOURCES[index].1)
}

/// A model's source as the files of an import: the root by its own name, and
/// what its includes reach, read from the embedded tree.
#[derive(Debug, Clone)]
pub struct BuiltinVerilogASource {
    /// The root file's name, the key of its text in `files`.
    pub root: String,
    pub files: BTreeMap<String, String>,
    pub closure: ImportClosure,
}

/// Walk `model`'s includes through the embedded tree, the way an import does.
#[must_use]
pub fn read_builtin_veriloga_model(model: &BuiltinVerilogAModel) -> BuiltinVerilogASource {
    let (folder, root) = model.root.rsplit_once('/').unwrap_or(("", model.root));
    let text = builtin_veriloga_source(model.root).unwrap_or_default();
    let mut files = BTreeMap::from([(root.to_owned(), text)]);
    let read = |logical: &str| {
        let path = if folder.is_empty() {
            logical.to_owned()
        } else {
            format!("{folder}/{logical}")
        };
        builtin_veriloga_source(&normalized_path(&path))
    };
    let closure = resolve_veriloga_import(root, &mut files, &read);
    BuiltinVerilogASource {
        root: root.to_owned(),
        files,
        closure,
    }
}

/// `path` with its `.` and `..` segments folded away.
fn normalized_path(path: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                kept.pop();
            }
            other => kept.push(other),
        }
    }
    kept.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository_file(relative: &str) -> String {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(relative),
        )
        .unwrap_or_else(|error| panic!("{relative}: {error}"))
    }

    /// The rows of the compact models, each compiled into the engine.
    fn compact_models() -> impl Iterator<Item = &'static BuiltinVerilogAModel> {
        BUILTIN_VERILOGA_MODELS
            .iter()
            .filter(|model| model.functional_part().is_none())
    }

    /// The generated catalog is the census of the compact models the engine
    /// ships: every model it lists has a row here, and no row names anything
    /// else.
    #[test]
    fn the_library_holds_exactly_the_models_the_engine_ships() {
        let readme = repository_file("crates/rspice-veriloga-models/README.md");
        let shipped = readme
            .lines()
            .filter_map(|line| line.strip_prefix("| `")?.split('`').next())
            .filter(|name| !name.starts_with("veriloga-"))
            .collect::<std::collections::BTreeSet<_>>();
        let listed = compact_models()
            .map(|model| model.registry_name)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(shipped, listed);
        assert_eq!(listed.len(), compact_models().count());
    }

    /// Every module the engine compiles for a deck that names it has a row,
    /// which reads the same source and is called what its part is.
    #[test]
    fn every_library_module_has_a_row() {
        for shipped in rspice_core::builtin_lib::LIBRARY_MODULES {
            let model = builtin_veriloga_model(shipped.name)
                .unwrap_or_else(|| panic!("{} has no row", shipped.name));
            assert_eq!((model.module, model.root), (shipped.module, shipped.path));
            assert_eq!(
                builtin_veriloga_source(model.root).as_deref(),
                Some(shipped.source)
            );
            let part = model.functional_part().expect("a functional part");
            assert_eq!(model.name, part.display_name);
            assert_eq!(model.class, BuiltinVerilogAClass::Behavioral);
        }
    }

    /// Every compact model names a root the profile pairs with its module.
    #[test]
    fn every_model_names_the_root_its_generated_code_came_from() {
        let profile = repository_file("models/veriloga/.rspice-veriloga-profile");
        for model in compact_models() {
            let pair = format!("namespace {}::{}=", model.root, model.module);
            assert!(
                profile.lines().any(|line| line.starts_with(&pair)),
                "{} is not {pair}",
                model.registry_name
            );
        }
    }

    /// A copy needs the whole closure and the module the row says it declares.
    #[test]
    fn a_release_reads_as_its_patch_ships_it() {
        let module = builtin_veriloga_source("cmc/vacode_102.5.0/PSP102_module.include")
            .expect("PSP 102.5.0 is embedded");
        assert!(module.contains("mig        =  1.0e-40;"));
    }

    #[test]
    fn every_model_reaches_all_its_includes_and_declares_its_module() {
        for model in BUILTIN_VERILOGA_MODELS {
            let source = read_builtin_veriloga_model(model);
            let missing = source
                .closure
                .missing()
                .map(|file| file.path.clone())
                .collect::<Vec<_>>();
            assert!(missing.is_empty(), "{}: {missing:?}", model.registry_name);
            let modules = source
                .closure
                .modules
                .as_ref()
                .unwrap_or_else(|error| panic!("{}: {error}", model.registry_name));
            assert!(
                modules.iter().any(|declared| declared.name == model.module),
                "{}: {modules:?}",
                model.registry_name
            );
        }
    }
}
