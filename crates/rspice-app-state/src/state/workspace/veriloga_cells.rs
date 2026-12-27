//! Every Verilog-A source is a cell view.
//!
//! A module becomes a cell named after it, with a `veriloga` view that owns
//! the bundle and states the module and its ports. File > Import makes one
//! cell per top module of the file it reads.

use std::path::{Path, PathBuf};

use rspice_design::schematic::interface_repair::same_terminal_contract;

use crate::state::{Cell, CellViewRef, Library, LibraryManager, View, ViewType};

/// The view a Verilog-A module is placed under.
pub const VERILOGA_VIEW: &str = "veriloga";

use rspice_simulation::project_veriloga::source_profile::declared_modules;
pub use rspice_simulation::project_veriloga::source_profile::{
    DeclaredModule, survey_veriloga_bundle,
};
/// Where one include of a source being imported resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportedInclude {
    /// A file of the import holds it.
    Found,
    /// The compiler supplies it as a standard header.
    BuiltIn,
    /// No file of the import holds it yet; `included_by` writes the directive.
    Missing { included_by: String },
}

/// One file a root's includes reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportClosureFile {
    /// Where the file sits among the import's files: beside the file that
    /// includes it. A standard header is named as the directive names it.
    pub path: String,
    pub include: ImportedInclude,
}

/// A root file and every file its includes reach, read the way a compile
/// reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportClosure {
    /// Each file the includes reach, once, in the order the preprocessor
    /// reaches them. The root is not among them.
    pub files: Vec<ImportClosureFile>,
    /// For each found file, the file whose include first reached it, as
    /// `(importer, imported)`.
    pub edges: Vec<(String, String)>,
    /// The top modules the closure declares, or the front end's refusal.
    pub modules: Result<Vec<DeclaredModule>, String>,
}

impl ImportClosure {
    /// The files no file of the import holds yet.
    pub fn missing(&self) -> impl Iterator<Item = &ImportClosureFile> {
        self.files
            .iter()
            .filter(|file| matches!(file.include, ImportedInclude::Missing { .. }))
    }
}

/// Resolve the include closure of `root` over `files`.
///
/// An include resolves beside the file that writes it, then from the root's
/// folder, as a compile of the bundle resolves it. A file `files` does not
/// hold is asked of `read`, the root's folder on disk say, and kept in
/// `files` when it answers. A name neither holds and the compiler does not
/// supply is missing, and stands in as an empty file so the walk goes on and
/// every missing file is listed, not only the first.
pub fn resolve_veriloga_import(
    root: &str,
    files: &mut std::collections::BTreeMap<String, String>,
    read: &dyn Fn(&str) -> Option<String>,
) -> ImportClosure {
    resolve_veriloga_import_with_profile(root, files, read, &Default::default(), &[], false)
}

/// Walk the same conditional branches and ordered search roots as the
/// eventual compile. A disk source always searches beside its file first.
/// A virtual bundle tries the bundle root only after its search paths.
pub fn resolve_veriloga_import_with_profile(
    root: &str,
    files: &mut std::collections::BTreeMap<String, String>,
    read: &dyn Fn(&str) -> Option<String>,
    symbols: &rspice_simulation::project_veriloga::build_profile::VerilogAPreprocessorProfile,
    search: &[String],
    disk: bool,
) -> ImportClosure {
    let provider = ImportFiles {
        files: std::cell::RefCell::new(files),
        read,
        disk,
        reached: std::cell::RefCell::new(Vec::new()),
    };
    let mut preprocessor = rspice_veriloga::Preprocessor::new();
    for path in search {
        preprocessor.add_include_path(path);
    }
    for (name, value) in &symbols.defines {
        preprocessor.define(
            name.clone(),
            rspice_veriloga::preprocessor::MacroDef::simple(value.clone()),
        );
    }
    for name in &symbols.undefines {
        preprocessor.undefine(name);
    }
    let preprocessed = preprocessor.preprocess_provider_root(&provider, Path::new(root));
    let reached = provider.reached.into_inner();
    let files = provider.files.into_inner();
    let mut closure = ImportClosure {
        files: Vec::new(),
        edges: Vec::new(),
        modules: Err(String::new()),
    };
    for (including, file) in reached {
        let same = |known: &ImportClosureFile| fold(&known.path) == fold(&file.path);
        if fold(&file.path) == fold(root) || closure.files.iter().any(same) {
            continue;
        }
        if file.include == ImportedInclude::Found {
            closure.edges.push((including, file.path.clone()));
        }
        closure.files.push(file);
    }
    closure.modules = match (preprocessed, files.get(root)) {
        (Ok(preprocessed), Some(root_source)) => {
            declared_modules(root, root_source, &preprocessed).map(|survey| survey.tops)
        }
        (Err(error), _) => Err(error.to_string()),
        (_, None) => Err(format!("{root} is not in the source")),
    };
    closure
}

/// The import's files as the preprocessor's include provider, recording
/// where each include resolved.
struct ImportFiles<'a, 'f> {
    files: std::cell::RefCell<&'f mut std::collections::BTreeMap<String, String>>,
    read: &'a dyn Fn(&str) -> Option<String>,
    disk: bool,
    /// `(including file, include)` for each include, in the order reached.
    reached: std::cell::RefCell<Vec<(String, ImportClosureFile)>>,
}

impl ImportFiles<'_, '_> {
    /// The file at `path`, compared without case as the compile compares
    /// it, under the name it is kept by.
    fn file(&self, path: &str) -> Option<(String, String)> {
        let folded = fold(path);
        if let Some((name, source)) = self
            .files
            .borrow()
            .iter()
            .find(|(name, _)| fold(name) == folded)
        {
            return Some((name.clone(), source.clone()));
        }
        let source = (self.read)(path)?;
        self.files
            .borrow_mut()
            .insert(path.to_owned(), source.clone());
        Some((path.to_owned(), source))
    }

    fn reach(&self, including: &str, path: String, include: ImportedInclude) {
        self.reached
            .borrow_mut()
            .push((including.to_owned(), ImportClosureFile { path, include }));
    }
}

impl rspice_veriloga::SourceProvider for ImportFiles<'_, '_> {
    fn load_root(
        &self,
        requested: &Path,
    ) -> Result<rspice_veriloga::SourceDocument, rspice_veriloga::PreprocessorError> {
        let logical = logical_path(requested);
        self.file(&logical)
            .map(|(name, source)| rspice_veriloga::SourceDocument::provided(name, source))
            .ok_or_else(|| {
                rspice_veriloga::PreprocessorError::new(
                    format!("{logical} is not in the source"),
                    Some(requested.to_path_buf()),
                    0,
                )
            })
    }

    fn resolve_include(
        &self,
        including_file: Option<&Path>,
        include_paths: &[PathBuf],
        requested: &str,
    ) -> Result<Option<rspice_veriloga::SourceDocument>, rspice_veriloga::PreprocessorError> {
        let including = including_file.map(logical_path).unwrap_or_default();
        let parent = including.rsplit_once('/').map(|(parent, _)| parent);
        let beside = if self.disk || parent.is_some() {
            joined_path(parent, requested)
        } else {
            None
        };
        let from_root = if self.disk {
            None
        } else {
            joined_path(None, requested)
        };
        let search = include_paths.iter().filter_map(|folder| {
            let folder = folder.to_str()?;
            joined_path((!folder.is_empty()).then_some(folder), requested)
        });
        for candidate in beside
            .iter()
            .cloned()
            .chain(search)
            .chain(from_root.iter().cloned())
        {
            if let Some((name, source)) = self.file(&candidate) {
                self.reach(&including, name.clone(), ImportedInclude::Found);
                return Ok(Some(rspice_veriloga::SourceDocument::provided(
                    name, source,
                )));
            }
        }
        // Declining hands the name to the standard headers.
        if rspice_veriloga::stdlib::builtin_include_document(requested).is_some() {
            self.reach(&including, requested.to_owned(), ImportedInclude::BuiltIn);
            return Ok(None);
        }
        let path = beside.or(from_root).unwrap_or_else(|| requested.to_owned());
        let stand_in = format!("\0missing/{}", self.reached.borrow().len());
        self.reach(
            &including,
            path,
            ImportedInclude::Missing {
                included_by: including.clone(),
            },
        );
        Ok(Some(rspice_veriloga::SourceDocument::provided(
            stand_in,
            String::new(),
        )))
    }
}

/// `requested` joined to the folder `parent`, `.` and `..` resolved, or
/// `None` for a name a bundle cannot hold: absolute, or above its root.
fn joined_path(parent: Option<&str>, requested: &str) -> Option<String> {
    let requested = requested.replace('\\', "/");
    if requested.is_empty()
        || requested.contains('\0')
        || requested.starts_with('/')
        || requested.as_bytes().get(1) == Some(&b':')
    {
        return None;
    }
    let mut components = parent
        .map(|parent| parent.split('/').collect::<Vec<_>>())
        .unwrap_or_default();
    for component in requested.split('/') {
        match component {
            "" => return None,
            "." => {}
            ".." => {
                components.pop()?;
            }
            component => components.push(component),
        }
    }
    (!components.is_empty()).then(|| components.join("/"))
}

fn fold(path: &str) -> String {
    path.chars().flat_map(char::to_lowercase).collect()
}

fn logical_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The cell view of `view_type` a module is placed in, and whether that cell
/// is new. The view is named for its type, as New View names it: `verilog`,
/// `veriloga` or `verilogams`.
///
/// `<module>` when no cell has that name. An existing cell of that name takes
/// the view when it has no view of that name and declares the module's
/// interface; otherwise the module goes to the first free `<module>_<ext>`,
/// `<module>_<ext>2`, and so on, `<ext>` being the type's root extension
/// (`_v`, `_va`, `_vams`). `reserved` holds names an enclosing transaction
/// has already claimed.
///
/// Names are compared by the canonical cell-view identity New Cell and the
/// source registry use, so a module never lands in a cell that differs from
/// one already there only by Unicode case or composition.
pub fn hdl_cell_for_module(
    libraries: &LibraryManager,
    interface_of: &dyn Fn(&Cell, &CellViewRef) -> Vec<String>,
    library: &str,
    module: &DeclaredModule,
    reserved: &[String],
    view_type: ViewType,
) -> (CellViewRef, bool) {
    let view_name = view_type.display_name();
    let suffix = view_type
        .hdl_root_extension()
        .unwrap_or(".va")
        .trim_start_matches('.');
    let same = |left: &str, right: &str| {
        crate::state::canonical_cell_view_owner_key("", left, "")
            == crate::state::canonical_cell_view_owner_key("", right, "")
    };
    let existing = |name: &str| {
        libraries
            .get_library(library)
            .and_then(|library| library.cells.values().find(|cell| same(&cell.name, name)))
    };
    let claimed =
        |name: &str| existing(name).is_some() || reserved.iter().any(|taken| same(taken, name));
    let base = cell_name_for_module(&module.name);
    if let Some(cell) = existing(&base)
        && !reserved.iter().any(|taken| same(taken, &base))
        && !cell.views.values().any(|view| same(&view.name, view_name))
    {
        let reference = CellViewRef::new(library, &cell.name, view_name);
        if same_terminal_contract(&interface_of(cell, &reference), &module.ports) {
            return (reference, false);
        }
    }
    if !claimed(&base) {
        return (CellViewRef::new(library, &base, view_name), true);
    }
    let name = (1_u32..)
        .map(|index| {
            if index == 1 {
                format!("{base}_{suffix}")
            } else {
                format!("{base}_{suffix}{index}")
            }
        })
        .find(|candidate| !claimed(candidate))
        .expect("an unbounded sequence has a free name");
    (CellViewRef::new(library, &name, view_name), true)
}

/// A module name as a cell name: every character a cell name cannot hold
/// becomes `_`.
fn cell_name_for_module(module: &str) -> String {
    let name = module
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.is_empty() {
        "module".to_owned()
    } else {
        name
    }
}

/// The interface a cell already declares: its schematic's ports when one of
/// its schematic views has a buffer here, else its symbol's pins.
pub fn declared_cell_interface(
    schematic_ports: &dyn Fn(&CellViewRef) -> Option<Vec<String>>,
    cell: &Cell,
    library: &str,
) -> Vec<String> {
    let mut views = cell.views.values().collect::<Vec<_>>();
    views.sort_by(|left, right| left.name.cmp(&right.name));
    views
        .iter()
        .filter(|view| matches!(view.view_type, ViewType::Schematic | ViewType::Testbench))
        .find_map(|view| {
            schematic_ports(&CellViewRef::new(library, &cell.name, &view.name))
                .filter(|ports| !ports.is_empty())
        })
        .or_else(|| {
            views
                .iter()
                .filter(|view| view.view_type == ViewType::Symbol)
                .find_map(|view| {
                    crate::state::SymbolDocument::load_from_view(view)
                        .ok()
                        .map(|symbol| symbol.pins.into_iter().map(|pin| pin.name).collect())
                        .filter(|pins: &Vec<String>| !pins.is_empty())
                })
        })
        .unwrap_or_default()
}

/// The `veriloga` view stating `module` and its ports, the way New View
/// writes them. A module the source could not be read for states neither.
pub fn veriloga_view(module: Option<&DeclaredModule>) -> Result<View, String> {
    hdl_view(VERILOGA_VIEW, ViewType::VerilogA, module)
}

/// The source view `name` of `view_type` stating `module` and its ports, the
/// way New View writes them. A module the source could not be read for
/// states neither.
pub fn hdl_view(
    name: &str,
    view_type: ViewType,
    module: Option<&DeclaredModule>,
) -> Result<View, String> {
    let mut view = View::new(name, view_type);
    if let Some(module) = module {
        view.metadata
            .insert("veriloga.module".to_owned(), module.name.clone());
        if let Some(declaration) = &module.declaration {
            view.metadata
                .insert("veriloga.source".to_owned(), declaration.path.clone());
        }
        view.metadata.insert(
            "veriloga.ports".to_owned(),
            serde_json::to_string(&module.ports).map_err(|error| error.to_string())?,
        );
    }
    Ok(view)
}

/// Put `view` at `reference`: in a new cell, or beside the views of the cell
/// that already holds that name. The library is created if it is missing.
pub fn place_veriloga_view(
    libraries: &mut LibraryManager,
    reference: &CellViewRef,
    view: View,
) -> Result<(), String> {
    if libraries.get_library(&reference.library).is_none() {
        libraries.add_library(Library::new(&reference.library));
    }
    let mut library = libraries
        .edit_library(&reference.library)
        .ok_or_else(|| format!("Library '{}' not found", reference.library))?;
    if library.library().get_cell(&reference.cell).is_none() {
        library.add_cell(Cell::new(&reference.cell));
    }
    library
        .add_view(&reference.cell, view)
        .ok_or_else(|| format!("Cell '{}' not found", reference.cell))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    const ROOT: &str = "`include \"disciplines.vams\"\n`include \"macros.inc\"\n`include \"sub/body.inc\"\n`include \"absent.inc\"\nmodule dut(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ `GAIN * V(p, n);\nendmodule\n";

    /// Every include is listed once, where it resolved: a file the import
    /// holds, one read from the root's folder beside the file that includes
    /// it, a standard header, or missing; and the walk goes on past a missing
    /// file, so the modules are still read.
    #[test]
    fn an_import_lists_every_include_where_it_resolved() {
        let mut files = BTreeMap::from([
            ("dut.va".to_owned(), ROOT.to_owned()),
            ("macros.inc".to_owned(), "`define GAIN 2.0\n".to_owned()),
        ]);
        let folder = BTreeMap::from([
            (
                "sub/body.inc",
                "`include \"leaf.inc\"\n`include \"macros.inc\"\n",
            ),
            ("sub/leaf.inc", "// leaf\n"),
        ]);
        let read = |path: &str| folder.get(path).map(|source| (*source).to_owned());

        let closure = resolve_veriloga_import("dut.va", &mut files, &read);

        let listed = closure
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.include.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            listed,
            [
                ("disciplines.vams", ImportedInclude::BuiltIn),
                ("macros.inc", ImportedInclude::Found),
                ("sub/body.inc", ImportedInclude::Found),
                ("sub/leaf.inc", ImportedInclude::Found),
                (
                    "absent.inc",
                    ImportedInclude::Missing {
                        included_by: "dut.va".to_owned()
                    }
                ),
            ]
        );
        assert_eq!(
            closure.edges,
            [
                ("dut.va".to_owned(), "macros.inc".to_owned()),
                ("dut.va".to_owned(), "sub/body.inc".to_owned()),
                ("sub/body.inc".to_owned(), "sub/leaf.inc".to_owned()),
            ],
            "one edge reaches each file; a second include of it adds none"
        );
        assert!(files.contains_key("sub/leaf.inc"), "a read file is kept");
        assert_eq!(closure.missing().count(), 1);
        assert_eq!(
            closure
                .modules
                .map(|modules| modules.into_iter().map(|module| module.name).collect()),
            Ok(vec!["dut".to_owned()])
        );
    }
}
