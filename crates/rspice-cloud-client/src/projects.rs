use std::collections::HashSet;

use rspice_cloud_contract::{
    Page, Project, ProjectFile, ProjectFileRole, ProjectVersion, ProjectVersionFiles,
    SaveProjectAnswer, SaveProjectRequest, StoredProjectFilePart,
};

use crate::validation::{decode_lower_hex_sha256, parse_timestamp_text};

/// Whether the answer fits the request: a version with these files after the
/// one that the request names, or some of its parts that are missing.
pub(crate) fn valid_save(answer: &SaveProjectAnswer, request: &SaveProjectRequest) -> bool {
    match &answer.saved {
        Some(version) => {
            answer.missing.is_empty()
                && valid_version(version)
                && version.number == request.after_version.unwrap_or(0).saturating_add(1)
                && version.size_bytes == size(&request.files)
                && version.same_as.is_none()
                && version
                    .preview
                    .as_ref()
                    .map(|part| (part.sha256.as_str(), part.size_bytes))
                    == request
                        .files
                        .iter()
                        .filter(|file| file.role == ProjectFileRole::Preview)
                        .flat_map(|file| &file.parts)
                        .map(|part| (part.sha256.as_str(), part.size_bytes))
                        .next()
        }
        None => {
            let wanted = request
                .files
                .iter()
                .flat_map(|file| &file.parts)
                .map(|part| part.sha256.as_str())
                .collect::<HashSet<_>>();
            let mut seen = HashSet::with_capacity(answer.missing.len());
            !answer.missing.is_empty()
                && answer
                    .missing
                    .iter()
                    .all(|digest| wanted.contains(digest.as_str()) && seen.insert(digest))
        }
    }
}

fn size(files: &[ProjectFile]) -> u64 {
    files
        .iter()
        .flat_map(|file| &file.parts)
        .fold(0, |sum, part| sum.saturating_add(part.size_bytes))
}

pub(crate) fn valid_project(project: &Project) -> bool {
    !project.id.is_nil()
        && !project.name.is_empty()
        && parse_timestamp_text(&project.created_at).is_some()
        && valid_version(&project.newest)
        && (1..=project.newest.number).contains(&project.versions)
        && project.frees_bytes <= project.stored_bytes
}

pub(crate) fn valid_project_list(projects: &[Project]) -> bool {
    let mut ids = HashSet::with_capacity(projects.len());
    projects
        .iter()
        .all(|project| valid_project(project) && ids.insert(project.id))
}

pub(crate) fn valid_version(version: &ProjectVersion) -> bool {
    version.number > 0
        && !version.computer.is_empty()
        && version.size_bytes > 0
        && parse_timestamp_text(&version.saved_at).is_some()
        && version
            .same_as
            .as_deref()
            .is_none_or(|time| parse_timestamp_text(time).is_some())
        && version
            .frees_bytes
            .is_none_or(|frees| frees <= version.size_bytes)
        && version
            .preview
            .as_ref()
            .is_none_or(|part| valid_part(part, ProjectFileRole::Preview))
}

fn valid_part(part: &StoredProjectFilePart, role: ProjectFileRole) -> bool {
    !part.artifact_id.is_nil()
        && decode_lower_hex_sha256(&part.sha256).is_some()
        && (1..=role.max_part_bytes()).contains(&part.size_bytes)
}

pub(crate) fn valid_version_list(page: &Page<ProjectVersion>) -> bool {
    page.items.iter().all(valid_version)
        && page
            .items
            .windows(2)
            .all(|pair| pair[0].number > pair[1].number)
}

/// Whether these are all the files of the version `number`. RSpice writes them
/// under their names, so a name must not lead anywhere else.
pub(crate) fn valid_version_files(files: &ProjectVersionFiles, number: u32) -> bool {
    let mut names = HashSet::with_capacity(files.files.len());
    let mut size = 0_u64;
    let valid = files.files.iter().all(|file| {
        file.role.allows_name(&file.name)
            && names.insert((file.role.folder(), file.name.as_str()))
            && file.role.allows_part_count(file.parts.len())
            && file.parts.iter().all(|part| {
                size = size.saturating_add(part.size_bytes);
                valid_part(part, file.role)
            })
    });
    let of_role = |role| files.files.iter().filter(move |file| file.role == role);
    valid
        && of_role(ProjectFileRole::Project).count() == 1
        && of_role(ProjectFileRole::Preview)
            .flat_map(|file| &file.parts)
            .eq(&files.version.preview)
        && files.version.number == number
        && valid_version(&files.version)
        && files.version.size_bytes == size
}

#[cfg(test)]
mod tests {
    use rspice_cloud_contract::{PREVIEW_NAME, ProjectFilePart, StoredProjectFile, Uuid};

    use super::*;

    fn version(number: u32, size_bytes: u64) -> ProjectVersion {
        ProjectVersion {
            number,
            saved_at: "2026-07-19T00:00:00Z".to_owned(),
            computer: "Laptop".to_owned(),
            same_as: None,
            with_results: false,
            size_bytes,
            frees_bytes: None,
            preview: None,
        }
    }

    #[test]
    fn an_answer_to_a_save_is_about_the_files_of_the_request() {
        let digest = |digit: &str| digit.repeat(64);
        let mut request = SaveProjectRequest {
            after_version: Some(3),
            name: None,
            computer: "Laptop".to_owned(),
            files: vec![ProjectFile {
                role: ProjectFileRole::Project,
                name: "buck.rspiceproj".to_owned(),
                parts: [("a", 5), ("b", 7)]
                    .map(|(digit, size_bytes)| ProjectFilePart {
                        sha256: digest(digit),
                        size_bytes,
                    })
                    .to_vec(),
            }],
        };
        let answer = |saved: Option<ProjectVersion>, missing: &[&str]| SaveProjectAnswer {
            saved,
            missing: missing.iter().map(|digit| digest(digit)).collect(),
        };
        let check = |saved, missing: &[&str]| valid_save(&answer(saved, missing), &request);
        assert!(check(Some(version(4, 12)), &[]));
        assert!(!check(Some(version(5, 12)), &[]));
        assert!(!check(Some(version(4, 11)), &[]));
        assert!(!check(Some(version(4, 12)), &["a"]));
        assert!(check(None, &["b"]));
        assert!(check(None, &["b", "a"]));
        for missing in [&[][..], &["c"], &["a", "a"]] {
            assert!(!check(None, missing), "{missing:?}");
        }

        request.files.push(ProjectFile {
            role: ProjectFileRole::Preview,
            name: PREVIEW_NAME.to_owned(),
            parts: vec![ProjectFilePart {
                sha256: digest("c"),
                size_bytes: 2,
            }],
        });
        let mut saved = version(4, 14);
        assert!(!valid_save(&answer(Some(saved.clone()), &[]), &request));
        saved.preview = Some(StoredProjectFilePart {
            artifact_id: Uuid::from_u128(1),
            sha256: digest("c"),
            size_bytes: 2,
        });
        assert!(valid_save(&answer(Some(saved), &[]), &request));
    }

    #[test]
    fn a_version_is_opened_only_with_all_its_files() {
        let part = StoredProjectFilePart {
            artifact_id: Uuid::from_u128(1),
            sha256: "a".repeat(64),
            size_bytes: 6,
        };
        let file = |role, name: &str| StoredProjectFile {
            role,
            name: name.to_owned(),
            parts: vec![part.clone()],
        };
        let valid = ProjectVersionFiles {
            version: version(2, 18),
            files: vec![
                file(ProjectFileRole::Project, "buck.rspiceproj"),
                file(ProjectFileRole::Results, "run.rsr"),
                file(ProjectFileRole::Linked, "models/run.rsr"),
                StoredProjectFile {
                    parts: Vec::new(),
                    ..file(ProjectFileRole::Linked, "preview")
                },
            ],
        };
        assert!(valid_version_files(&valid, 2));
        let mut with_preview = valid.clone();
        with_preview.version.size_bytes += part.size_bytes;
        with_preview
            .files
            .push(file(ProjectFileRole::Preview, PREVIEW_NAME));
        assert!(!valid_version_files(&with_preview, 2));
        with_preview.version.preview = Some(part.clone());
        assert!(valid_version_files(&with_preview, 2));
        assert!(!valid_version_files(&valid, 1));
        let refused = |change: fn(&mut ProjectVersionFiles)| {
            let mut files = valid.clone();
            change(&mut files);
            !valid_version_files(&files, 2)
        };
        assert!(refused(|files| files.files.truncate(1)));
        assert!(refused(|files| {
            files.version.size_bytes -= 6;
            files.files[1].parts.clear();
        }));
        assert!(refused(
            |files| files.files[1].role = ProjectFileRole::Project
        ));
        assert!(refused(|files| files.files[1].parts[0].sha256.truncate(63)));
        for name in ["", "..", "../run.rsr", "a\\run.rsr", "C:run.rsr", "a\nb"] {
            let mut files = valid.clone();
            files.files[1].name = name.to_owned();
            assert!(!valid_version_files(&files, 2), "{name:?}");
        }
        // A linked file has a path, and it stays in the folder of the project.
        for name in [
            "",
            "../nmos.lib",
            "models/../../nmos.lib",
            "/nmos.lib",
            "buck.rspiceproj",
        ] {
            let mut files = valid.clone();
            files.files[2].name = name.to_owned();
            assert!(!valid_version_files(&files, 2), "{name:?}");
        }
    }
}
