//! Creating and revising models the project itself owns.
//!
//! Every mutation renders, parses, and checks the candidate completely before
//! the manager is touched, so a rejected edit leaves the library exactly as it
//! was — there is no partially-created model and no half-applied revision.

use super::ModelCatalog;
use crate::{
    DeviceModel, ModelLibrary, ModelSourceAuthority, ModelSourceContent, ModelSourcePin,
    ProcessCorner, ProjectModelDefinition, ProjectModelRevisionDefinition, SourceBytes,
};
use rspice_core_base::source_location::display_source_path;
use rspice_vocabulary::product::{ContentDigest, ModelSourceId, ObjectRevision};
use sha2::{Digest as _, Sha256};
use std::path::{Path, PathBuf};

/// Published result of one atomic project-model definition transaction.
#[derive(Debug, Clone)]
pub struct ProjectModelCommit {
    pub library_name: String,
    pub model_name: String,
    pub before: Option<ModelLibrary>,
    pub after: ModelLibrary,
    /// Whether the commit changes the executable model closure.
    pub affects_execution: bool,
}

/// Exact source revision selected when an edit begins.
#[derive(Debug, Clone, Copy)]
pub struct ProjectModelTarget<'a> {
    pub library_name: &'a str,
    pub source_id: ModelSourceId,
    pub library_revision: ObjectRevision,
    pub model_revision: ObjectRevision,
    pub model_name: &'a str,
    pub model_digest: ContentDigest,
}

impl ModelCatalog {
    /// Create one complete project-owned model revision. The base card,
    /// process sections, typed schema, statistical definition, and temperature
    /// laws are validated and published with one source identity or not at
    /// all.
    pub fn create_project_model_revision(
        &mut self,
        library_name: &str,
        definition: &ProjectModelRevisionDefinition,
    ) -> Result<ProjectModelCommit, String> {
        self.create_project_size_bins(
            library_name,
            &definition.base.name,
            std::slice::from_ref(definition),
        )
    }

    /// Create one project-owned library holding the transistor `model_name`,
    /// each of its size bins a revision of `definitions`: all of them, or
    /// nothing.
    pub fn create_project_size_bins(
        &mut self,
        library_name: &str,
        model_name: &str,
        definitions: &[ProjectModelRevisionDefinition],
    ) -> Result<ProjectModelCommit, String> {
        validate_project_library_name(library_name)?;
        if let Some(existing) = self
            .libraries
            .keys()
            .find(|existing| existing.eq_ignore_ascii_case(library_name))
        {
            return Err(format!(
                "The project already has a model file named '{existing}', so '{library_name}' needs another name"
            ));
        }

        let source_id = ModelSourceId::new();
        let revision = ObjectRevision::INITIAL;
        let root = crate::project_owned_source_path(source_id);
        let after = Self::build_new_project_model_library(
            library_name,
            source_id,
            revision,
            root,
            definitions,
        )?;
        self.add_library(after.clone());
        Ok(ProjectModelCommit {
            library_name: library_name.to_owned(),
            model_name: model_name.to_owned(),
            before: None,
            after,
            affects_execution: true,
        })
    }

    /// Replace one exact canonical model revision inside a project-owned
    /// multi-model/include source closure. Every untouched byte and graph edge
    /// is retained verbatim. The transaction fails unless the selected old
    /// revision occurs exactly once in the source member recorded by its model
    /// projection, so editing one card can never rewrite an adjacent model.
    pub fn replace_project_model_revision_in_library(
        &mut self,
        target: ProjectModelTarget<'_>,
        definition: &ProjectModelRevisionDefinition,
    ) -> Result<ProjectModelCommit, String> {
        let ProjectModelTarget {
            library_name,
            source_id: expected_source_id,
            library_revision: expected_library_revision,
            model_revision: expected_model_revision,
            model_name: expected_model_name,
            model_digest: expected_model_digest,
        } = target;

        let before = self
            .libraries
            .get(library_name)
            .cloned()
            .ok_or_else(|| format!("There is no model file named '{library_name}'"))?;
        let ModelSourceAuthority::ProjectOwned {
            source_id,
            revision,
            digest: root_digest,
        } = before.source_authority
        else {
            return Err(format!(
                "The project does not own '{library_name}'; edit a copy of the model in the project instead"
            ));
        };
        if source_id != expected_source_id || revision != expected_library_revision {
            return Err(format!(
                "'{library_name}' changed after the model was opened; open the model again before saving"
            ));
        }
        before.validate_project_owned_retained_closure()?;
        let old_model = before.models.get(expected_model_name).ok_or_else(|| {
            format!("'{library_name}' no longer holds the model '{expected_model_name}'")
        })?;
        let old_metadata = before
            .model_definition_metadata
            .get(expected_model_name)
            .ok_or_else(|| {
                format!(
                    "The project keeps no details of model '{expected_model_name}', so it cannot be saved"
                )
            })?;
        let old_definition = ProjectModelRevisionDefinition::new(
            ProjectModelDefinition::from_device_model(old_model),
            old_metadata.clone(),
        );
        let old_source = old_definition
            .canonical_source()
            .map_err(|error| format!("The saved text of the model cannot be read: {error}"))?;
        let actual_model_digest =
            ContentDigest::from_bytes(Sha256::digest(old_source.as_bytes()).into());
        let old_identity = old_definition
            .project_source_identity()
            .map_err(|error| format!("The model cannot be matched to its saved text: {error}"))?;
        let actual_model_revision = old_identity
            .as_ref()
            .map_or(revision, |identity| identity.revision);
        if old_identity
            .as_ref()
            .is_some_and(|identity| identity.source_id != source_id)
            || actual_model_revision != expected_model_revision
            || actual_model_digest != expected_model_digest
        {
            return Err(format!(
                "Model '{expected_model_name}' changed after it was opened; open it again before saving"
            ));
        }
        let source_path = old_model.file_path.as_ref().ok_or_else(|| {
            format!(
                "The project does not say which file model '{expected_model_name}' is written in"
            )
        })?;
        let content_index = before
            .source_contents
            .iter()
            .position(|content| content.path == *source_path)
            .ok_or_else(|| {
                format!(
                    "Model '{expected_model_name}' is written in '{}', which the project does not keep",
                    display_source_path(source_path)
                )
            })?;
        let pin_index = before
            .source_closure
            .iter()
            .position(|pin| pin.path == *source_path)
            .ok_or_else(|| {
                format!(
                    "The project's model files do not list '{}'",
                    display_source_path(source_path)
                )
            })?;
        let old_bytes = &before.source_contents[content_index].bytes;
        let offsets = exact_subslice_offsets(old_bytes, old_source.as_bytes());
        let [offset] = offsets.as_slice() else {
            return Err(format!(
                "The text of model '{expected_model_name}' should be in '{}' once, and it is there {} times",
                display_source_path(source_path),
                offsets.len()
            ));
        };

        let next_library_revision = revision
            .next()
            .map_err(|error| format!("'{library_name}' cannot be saved: {error}"))?;
        let next_model_revision = actual_model_revision
            .next()
            .map_err(|error| format!("Model '{expected_model_name}' cannot be saved: {error}"))?;
        let display_name = old_metadata
            .sections
            .first()
            .and_then(|section| section.model_files.first())
            .map(|identity| identity.display_name.clone())
            .or_else(|| {
                source_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| format!("{library_name}.model"));
        let bound = definition
            .clone()
            .bind_project_source_identity(source_id, next_model_revision, display_name)
            .map_err(|error| format!("The model cannot be saved: {error}"))?;
        let new_source = bound
            .canonical_source()
            .map_err(|error| format!("The model cannot be written as text: {error}"))?;
        bound
            .verify_source_round_trip(&new_source)
            .map_err(|error| format!("The model cannot be written as text: {error}"))?;
        bound
            .project_source_identity()
            .map_err(|error| format!("The model cannot be matched to its saved text: {error}"))?
            .ok_or_else(|| "The model cannot be matched to its saved text".to_owned())?;
        if bound.base.name != expected_model_name && before.models.contains_key(&bound.base.name) {
            return Err(format!(
                "'{library_name}' already holds a model named '{}'",
                bound.base.name
            ));
        }

        let mut parser = rspice_core_netlist::library::LibParser::new(
            source_path.parent().unwrap_or_else(|| Path::new("/")),
        );
        let parsed = parser.parse_string(&new_source);
        if !parsed.is_ok() || parsed.top_level_models.len() != 1 {
            return Err(format!(
                "The model's text cannot be read back: {}",
                parsed
                    .errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        let mut device_model =
            DeviceModel::from_parsed(&parsed.top_level_models[0], source_path, None);
        device_model.spice_type = Some(bound.base.spice_type.to_ascii_uppercase());
        device_model.description = bound.base.description.clone();
        device_model.file_path = Some(source_path.clone());
        device_model.source_line = parsed.top_level_models[0].source_line.map(|relative_line| {
            old_bytes[..*offset]
                .iter()
                .filter(|byte| **byte == b'\n')
                .count()
                + relative_line
        });

        let mut after = before.clone();
        let content = &mut after.source_contents[content_index].bytes;
        let mut written = content.to_vec();
        written.splice(*offset..(*offset + old_source.len()), new_source.bytes());
        *content = written.into();
        let changed_member_digest = content.digest();
        after.source_closure[pin_index].digest = changed_member_digest;
        let next_root_digest = if after.root_path.as_ref() == Some(source_path) {
            changed_member_digest
        } else {
            root_digest
        };
        after.source_authority = ModelSourceAuthority::ProjectOwned {
            source_id,
            revision: next_library_revision,
            digest: next_root_digest,
        };
        after.top_level_models.remove(expected_model_name);
        after
            .top_level_models
            .insert(bound.base.name.clone(), device_model);
        after.refresh_effective_model_projection();
        after.model_definition_metadata.remove(expected_model_name);
        after
            .model_definition_metadata
            .insert(bound.base.name.clone(), bound.metadata.clone());
        after.version = next_library_revision.get().to_string();
        self.libraries
            .insert(library_name.to_owned(), after.clone());
        Ok(ProjectModelCommit {
            library_name: library_name.to_owned(),
            model_name: bound.base.name,
            before: Some(before),
            after,
            affects_execution: true,
        })
    }

    fn build_new_project_model_library(
        library_name: &str,
        source_id: ModelSourceId,
        revision: ObjectRevision,
        root: PathBuf,
        definitions: &[ProjectModelRevisionDefinition],
    ) -> Result<ModelLibrary, String> {
        let mut library = ModelLibrary::new(library_name);
        let mut bytes = Vec::new();
        let mut lines = 0;
        for definition in definitions {
            let bound = definition
                .clone()
                .bind_project_source_identity(source_id, revision, format!("{library_name}.model"))
                .map_err(|error| format!("The model cannot be saved: {error}"))?;
            let source = bound
                .canonical_source()
                .map_err(|error| format!("The model cannot be written as text: {error}"))?;
            bound
                .verify_source_round_trip(&source)
                .map_err(|error| format!("The model cannot be written as text: {error}"))?;
            bound
                .project_source_identity()
                .map_err(|error| format!("The model cannot be matched to its saved text: {error}"))?
                .ok_or_else(|| "The model cannot be matched to its saved text".to_owned())?;

            let mut parser = rspice_core_netlist::library::LibParser::new(
                root.parent().unwrap_or_else(|| Path::new("/")),
            );
            let parsed = parser.parse_string(&source);
            if !parsed.is_ok() || parsed.top_level_models.len() != 1 {
                let details = parsed
                    .errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(if details.is_empty() {
                    "The model's text does not read back as one model".to_owned()
                } else {
                    format!("The model's text cannot be read back: {details}")
                });
            }
            let mut device_model =
                DeviceModel::from_parsed(&parsed.top_level_models[0], &root, None);
            device_model.spice_type = Some(bound.base.spice_type.to_ascii_uppercase());
            device_model.description = bound.base.description.clone();
            device_model.source_line = parsed.top_level_models[0]
                .source_line
                .map(|line| lines + line);
            if library.models.contains_key(&bound.base.name) {
                return Err(format!(
                    "'{library_name}' would hold two models named '{}'",
                    bound.base.name
                ));
            }
            library.add_model(device_model);
            lines += source.matches('\n').count();
            bytes.extend_from_slice(source.as_bytes());
            for section in &bound.metadata.sections {
                if library.declared_sections.contains(&section.name) {
                    continue;
                }
                let mut corner = ProcessCorner::new(&section.name);
                corner.file_path = Some(root.clone());
                corner.is_default = library.declared_sections.is_empty();
                library.corners.insert(section.name.clone(), corner);
                library.declared_sections.push(section.name.clone());
            }
            library
                .model_definition_metadata
                .insert(bound.base.name.clone(), bound.metadata);
        }

        let bytes = SourceBytes::from(bytes);
        let digest = bytes.digest();
        library.root_path = Some(root.clone());
        library.source_authority = ModelSourceAuthority::ProjectOwned {
            source_id,
            revision,
            digest,
        };
        library.source_closure = vec![ModelSourcePin {
            path: root.clone(),
            digest,
        }];
        library.source_contents = vec![ModelSourceContent { path: root, bytes }];
        library.refresh_effective_model_projection();
        library.version = revision.get().to_string();
        Ok(library)
    }
}

pub(crate) fn validate_project_library_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.trim() != name || name.len() > 128 {
        return Err(
            "A model file's name needs 1 to 128 characters and no space at either end".to_owned(),
        );
    }
    if name
        .chars()
        .any(|character| character.is_control() || matches!(character, '/' | '\\'))
    {
        return Err(format!(
            "The name '{name}' has a character a file name cannot hold"
        ));
    }
    Ok(())
}

fn exact_subslice_offsets(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    haystack
        .windows(needle.len())
        .enumerate()
        .filter_map(|(offset, candidate)| (candidate == needle).then_some(offset))
        .collect()
}
