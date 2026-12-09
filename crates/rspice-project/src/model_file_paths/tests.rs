use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rspice_model_library::{DeviceModel, ModelLibrary, ModelSourceAuthority, ModelType};
use rspice_simulation_contract::setup_state::SimulationSetup;

use crate::{
    PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION, ProjectExecutionContext, ProjectModelLibrary,
};

/// A folder of its own under the temporary folder, gone when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let folder = std::env::temp_dir().join(format!(
            "rspice-model-file-paths-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time after the epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&folder).expect("the folder");
        Self(std::fs::canonicalize(&folder).expect("the folder's path"))
    }

    fn write(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        std::fs::write(&path, ".model dkit D (IS=1e-14)\n").expect("the file");
        std::fs::canonicalize(path).expect("the file's path")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A library that reads `root`, whose one model is defined in `root`.
fn library(root: &Path, authority: ModelSourceAuthority) -> ProjectModelLibrary {
    let mut library = ModelLibrary::new("kit");
    library.root_path = Some(root.to_path_buf());
    library.source_authority = authority;
    let mut model = DeviceModel::new("dkit", ModelType::Diode);
    model.file_path = Some(root.to_path_buf());
    library.add_model(model);
    ProjectModelLibrary::from(&library)
}

fn context(libraries: Vec<ProjectModelLibrary>) -> ProjectExecutionContext {
    ProjectExecutionContext {
        schema_version: PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION,
        simulation_plan: SimulationSetup::default(),
        model_libraries: libraries,
        model_validation_receipt: None,
    }
}

fn root(context: &ProjectExecutionContext) -> &Path {
    context.model_libraries[0]
        .root_path
        .as_deref()
        .expect("a root")
}

fn model_file(context: &ProjectExecutionContext) -> &Path {
    context.model_libraries[0].models["dkit"]
        .file_path
        .as_deref()
        .expect("a file")
}

/// A linked file in the project's folder is written by its path from that
/// folder, and read from the folder the project is read from: moved with
/// the project, it is found in its new place.
#[test]
fn a_linked_file_is_written_from_the_project_folder_and_found_where_the_project_moved() {
    let first = Folder::new("first");
    let file = first.write("models/kit.lib");
    let mut saved = context(vec![library(&file, ModelSourceAuthority::External)]);

    saved.write_linked_files(Some(&first.0), &BTreeMap::new());
    assert_eq!(root(&saved), Path::new("models/kit.lib"));
    assert_eq!(model_file(&saved), Path::new("models/kit.lib"));

    let second = Folder::new("second");
    let moved = second.write("models/kit.lib");
    saved.place_linked_files(Some(&second.0));
    assert_eq!(root(&saved), moved);
    assert_eq!(model_file(&saved), moved);
}

/// A linked file under a path variable Preferences defines is written as
/// `$NAME/...`, and read through the variable as this computer defines it.
/// Where the variable names no folder, the file is said to be unreadable
/// and a save writes it by its variable again.
#[test]
fn a_linked_file_under_a_path_variable_is_written_by_its_variable() {
    let kits = Folder::new("kits");
    let project = Folder::new("project");
    let file = kits.write("gf180/sm141064.ngspice");
    let variables = BTreeMap::from([(
        "RSPICE_TEST_KITS".to_owned(),
        kits.0.to_str().expect("a UTF-8 path").to_owned(),
    )]);
    let mut saved = context(vec![library(&file, ModelSourceAuthority::External)]);

    saved.write_linked_files(Some(&project.0), &variables);
    assert_eq!(
        root(&saved),
        Path::new("$RSPICE_TEST_KITS/gf180/sm141064.ngspice")
    );

    let mut read = saved.clone();
    read.place_linked_files(Some(&project.0));
    assert!(read.read_path_variables(&variables).is_empty());
    assert_eq!(root(&read), file);
    assert_eq!(model_file(&read), file);

    let mut unset = saved.clone();
    unset.place_linked_files(Some(&project.0));
    let unread = unset.read_path_variables(&BTreeMap::new());
    assert_eq!(
        unread,
        [
            "The model file $RSPICE_TEST_KITS/gf180/sm141064.ngspice cannot be read: \
             $RSPICE_TEST_KITS is not set on this computer. Set it in Preferences > Paths."
        ]
    );
    unset.write_linked_files(Some(&project.0), &BTreeMap::new());
    assert_eq!(
        root(&unset),
        Path::new("$RSPICE_TEST_KITS/gf180/sm141064.ngspice")
    );
}

/// A copied file is kept as its bytes: its paths are written as they are.
#[test]
fn a_copied_file_is_written_as_it_is() {
    let folder = Folder::new("copied");
    let file = folder.write("kit.lib");
    let digest = rspice_vocabulary::product::ContentDigest::from_bytes([7; 32]);
    let mut saved = context(vec![library(
        &file,
        ModelSourceAuthority::RetainedImport {
            source_id: rspice_vocabulary::product::ModelSourceId::new(),
            digest,
        },
    )]);

    saved.write_linked_files(Some(&folder.0), &BTreeMap::new());
    assert_eq!(root(&saved), file);
}
