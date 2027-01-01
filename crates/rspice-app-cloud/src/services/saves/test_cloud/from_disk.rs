//! A version that another computer saved, made from the files it has on its
//! disk.

use std::path::Path;

use rspice_cloud_client::contract::ProjectFileRole;
use rspice_cloud_live::Uuid;

use super::{TestCloud, TestFile};

impl TestCloud {
    /// Save the project in `file` with the files `linked` of its folder, and
    /// with its results when `with_results` is set. Returns the number of the
    /// version.
    #[expect(clippy::too_many_arguments, reason = "a version consists of them")]
    pub fn save_from(
        &self,
        project: Uuid,
        name: &str,
        computer: &str,
        saved_at: &str,
        file: &Path,
        linked: &[&str],
        with_results: bool,
    ) -> u32 {
        let folder = file.parent().expect("the project is in a folder");
        let read = |path: &Path| std::fs::read(path).expect("the file is read");
        let name_of = |path: &Path| {
            let name = path.file_name().expect("the file has a name");
            name.to_string_lossy().into_owned()
        };
        let mut files: Vec<TestFile> = vec![(ProjectFileRole::Project, name_of(file), read(file))];
        for name in linked {
            files.push((
                ProjectFileRole::Linked,
                (*name).to_owned(),
                read(&folder.join(name)),
            ));
        }
        if with_results {
            let results = rspice_formats::project_results::segment_folder(file);
            for entry in results.read_dir().expect("the project has results") {
                let path = entry.expect("the folder is read").path();
                files.push((ProjectFileRole::Results, name_of(&path), read(&path)));
            }
        }
        self.save(project, name, computer, saved_at, &files)
    }

    /// Save a version of `project` that RSpice cannot open.
    pub fn save_unreadable(
        &self,
        project: Uuid,
        name: &str,
        computer: &str,
        saved_at: &str,
    ) -> u32 {
        let file = (
            ProjectFileRole::Project,
            format!("{name}.rspiceproj"),
            b"not a project".to_vec(),
        );
        self.save(project, name, computer, saved_at, &[file])
    }
}
