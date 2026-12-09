use super::*;

#[test]
fn project_identity_is_stable_and_rename_is_atomic() {
    let mut project = ProjectDescriptor::default();
    let id = project.id();
    let initial_revision = project.revision();

    let renamed_revision = project
        .rename("Precision ΔΣ ADC")
        .expect("valid Unicode name");

    assert_eq!(project.id(), id);
    assert_eq!(project.name(), "Precision ΔΣ ADC");
    assert_eq!(renamed_revision.get(), initial_revision.get() + 1);
    assert_eq!(
        project.rename("Precision ΔΣ ADC").expect("no-op rename"),
        renamed_revision
    );

    let rejected = project.rename("bad/name");
    assert!(matches!(
        rejected,
        Err(ProjectDescriptorError::PathSeparator('/'))
    ));
    assert_eq!(project.name(), "Precision ΔΣ ADC");
    assert_eq!(project.revision(), renamed_revision);
    assert_eq!(project.id(), id);
}

#[test]
fn missing_null_or_unknown_project_identity_and_schema_are_rejected() {
    let project = ProjectDescriptor::default();
    let current = serde_json::to_value(&project).expect("descriptor serializes");
    for field in ["id", "schema_version"] {
        let mut missing = current.clone();
        missing
            .as_object_mut()
            .expect("descriptor object")
            .remove(field);
        let error = serde_json::from_value::<ProjectDescriptor>(missing)
            .expect_err("a descriptor names its identity and schema");
        assert!(
            error
                .to_string()
                .contains(&format!("missing field `{field}`"))
        );

        let mut null = current.clone();
        null[field] = serde_json::Value::Null;
        assert!(serde_json::from_value::<ProjectDescriptor>(null).is_err());
    }

    let mut unknown = current;
    unknown["schema_version"] = (PROJECT_DESCRIPTOR_SCHEMA_VERSION + 1).into();
    let error = serde_json::from_value::<ProjectDescriptor>(unknown)
        .expect_err("another descriptor schema is refused");
    assert!(
        error
            .to_string()
            .contains("unsupported project descriptor schema")
    );
}

#[test]
fn project_name_contract_counts_graphemes_and_rejects_unsafe_text() {
    let family = "👨‍👩‍👧‍👦";
    assert!(ProjectDescriptor::validate_name(&family.repeat(120)).is_ok());
    assert!(matches!(
        ProjectDescriptor::validate_name(&family.repeat(121)),
        Err(ProjectDescriptorError::NameTooLong {
            grapheme_count: 121
        })
    ));
    assert!(matches!(
        ProjectDescriptor::validate_name(" leading"),
        Err(ProjectDescriptorError::SurroundingWhitespace)
    ));
    assert!(matches!(
        ProjectDescriptor::validate_name("line\nfeed"),
        Err(ProjectDescriptorError::ControlCharacter('\n'))
    ));
    assert!(matches!(
        ProjectDescriptor::validate_name("path\\name"),
        Err(ProjectDescriptorError::PathSeparator('\\'))
    ));
}

#[test]
fn changing_source_path_does_not_rename_an_existing_project() {
    let mut project = ProjectDescriptor::default();
    project.set_path(PathBuf::from("first-save.rspiceproj"));
    let revision = project.revision();

    assert_eq!(project.name(), "first-save");
    project.set_path(PathBuf::from("moved-copy.rspiceproj"));

    assert_eq!(project.name(), "first-save");
    assert_eq!(project.revision(), revision);
    assert_eq!(
        project.path.as_deref(),
        Some(Path::new("moved-copy.rspiceproj"))
    );
}

#[test]
fn project_copy_has_independent_identity_without_rebinding_source() {
    let mut source = ProjectDescriptor::default();
    source
        .rename("Precision reference")
        .expect("source name is valid");
    source.set_path(PathBuf::from("source.rspiceproj"));
    let source_id = source.id();
    let source_revision = source.revision();
    let source_path = source.path.clone();

    let copy = source.fork_copy_at(PathBuf::from("copy.rspiceproj"));

    assert_ne!(copy.id(), source_id);
    assert_eq!(copy.revision(), ObjectRevision::INITIAL);
    assert_eq!(copy.name(), source.name());
    assert_eq!(copy.path.as_deref(), Some(Path::new("copy.rspiceproj")));
    assert_eq!(source.id(), source_id);
    assert_eq!(source.revision(), source_revision);
    assert_eq!(source.path, source_path);
}

#[test]
fn cloud_publication_binding_is_revisioned_idempotent_and_validated() {
    let mut project = ProjectDescriptor::default();
    let initial_revision = project.revision();
    let binding = ProjectCloudPublicationBinding::new(
        "0198c1c2-aaaa-7000-8000-000000000001".to_owned(),
        "0198c1c2-bbbb-7000-8000-000000000002".to_owned(),
    )
    .expect("service identifiers validate");

    let committed = project
        .bind_cloud_publication(binding.clone())
        .expect("binding commits");
    assert_eq!(committed.get(), initial_revision.get() + 1);
    assert_eq!(project.cloud_publication(), Some(&binding));
    project.validate().expect("bound project validates");
    assert_eq!(
        project
            .bind_cloud_publication(binding.clone())
            .expect("identical binding is a no-op"),
        committed
    );

    let mut value = serde_json::to_value(&project).expect("descriptor serializes");
    let restored: ProjectDescriptor =
        serde_json::from_value(value.clone()).expect("descriptor round trips");
    assert_eq!(restored.cloud_publication(), Some(&binding));
    // A descriptor without the field restores to an unbound project.
    value
        .as_object_mut()
        .expect("descriptor object")
        .remove("cloud_publication");
    let unbound: ProjectDescriptor =
        serde_json::from_value(value).expect("unbound descriptor deserializes");
    assert_eq!(unbound.cloud_publication(), None);

    assert!(matches!(
        ProjectCloudPublicationBinding::new(String::new(), "circuit".to_owned()),
        Err(ProjectDescriptorError::InvalidCloudPublicationBinding(
            "workspace_id"
        ))
    ));
    assert!(matches!(
        ProjectCloudPublicationBinding::new("workspace".to_owned(), "has space".to_owned()),
        Err(ProjectDescriptorError::InvalidCloudPublicationBinding(
            "circuit_id"
        ))
    ));
}

#[test]
fn library_mutation_preflight_rejects_noops_and_revision_exhaustion_atomically() {
    let project = ProjectDescriptor::default();
    let revision = project.revision();

    assert!(matches!(
        project.prepare_library_mutation(
            &ProjectLibraryMutation::RenameCell {
                library: "work".to_owned(),
                from_cell: "amp".to_owned(),
                to_cell: "AMP".to_owned(),
            },
            4,
        ),
        Err(ProjectDescriptorError::InvalidLibraryMutation(_))
    ));
    assert!(matches!(
        project.prepare_library_mutation(
            &ProjectLibraryMutation::DeleteCell {
                library: "work".to_owned(),
                cell: "amp".to_owned(),
            },
            u64::MAX,
        ),
        Err(ProjectDescriptorError::LibraryRevisionExhausted)
    ));
    assert_eq!(project.revision(), revision);
}

#[test]
fn include_search_paths_round_trip_and_default_to_empty() {
    let mut project = ProjectDescriptor::default();
    assert!(project.include_search_paths().is_empty());

    // Absent from a stored descriptor is the empty chain, not a failure.
    let stored = serde_json::to_value(&project).expect("descriptor serializes");
    assert!(
        stored.get("include_search_paths").is_none(),
        "an empty chain must not be written into the project file"
    );
    let restored: ProjectDescriptor =
        serde_json::from_value(stored).expect("descriptor without a chain restores");
    assert!(restored.include_search_paths().is_empty());

    project
        .set_include_search_paths(vec![PathBuf::from("models"), PathBuf::from("/opt/pdk/lib")])
        .expect("an ordered chain of distinct directories is accepted");
    let wire = serde_json::to_value(&project).expect("descriptor serializes");
    let restored: ProjectDescriptor =
        serde_json::from_value(wire).expect("descriptor with a chain restores");
    assert_eq!(
        restored.include_search_paths(),
        [PathBuf::from("models"), PathBuf::from("/opt/pdk/lib")],
        "order is the setting and must survive the round trip"
    );
    restored.validate().expect("a persisted chain validates");
}

#[test]
fn a_chain_rejects_an_empty_or_repeated_entry() {
    let mut project = ProjectDescriptor::default();
    assert!(matches!(
        project.set_include_search_paths(vec![PathBuf::from("  ")]),
        Err(ProjectDescriptorError::EmptyIncludeSearchPath)
    ));
    assert!(matches!(
        project.set_include_search_paths(vec![PathBuf::from("models"), PathBuf::from("models")]),
        Err(ProjectDescriptorError::DuplicateIncludeSearchPath(_))
    ));
    assert!(project.include_search_paths().is_empty());
}

/// The properties are written whole or not at all, with one revision, and a
/// change that changes nothing is refused rather than spending a revision.
#[test]
fn properties_are_replaced_whole_with_one_revision() {
    let mut project = ProjectDescriptor::new("amp", "user", "top");
    let revision = project.revision();
    let mut edited = project.properties();
    edited.name = "amp_v2".to_owned();
    edited.description = "Two-stage amplifier".to_owned();
    edited.top_cell = "bias".to_owned();
    edited.include_search_paths = vec![PathBuf::from("models")];

    let published = project
        .replace_properties(edited.clone())
        .expect("valid properties are accepted");
    assert_eq!(published, revision.next().unwrap());
    assert_eq!(project.revision(), published);
    assert_eq!(project.properties(), edited);
    assert!(project.has_properties(&edited));
    assert_eq!(project.name(), "amp_v2");
    assert_eq!(project.top_cell, "bias");

    assert!(matches!(
        project.replace_properties(edited.clone()),
        Err(ProjectDescriptorError::NoOpPropertiesChange)
    ));
    let mut invalid = edited.clone();
    invalid.description = "kept only with a valid name".to_owned();
    invalid.name = " amp".to_owned();
    assert!(matches!(
        project.replace_properties(invalid),
        Err(ProjectDescriptorError::SurroundingWhitespace)
    ));
    let mut no_top = edited.clone();
    no_top.top_cell = " ".to_owned();
    assert!(matches!(
        project.replace_properties(no_top),
        Err(ProjectDescriptorError::RequiredField("top_cell"))
    ));
    let mut no_top_view = edited.clone();
    no_top_view.top_view = " ".to_owned();
    assert!(matches!(
        project.replace_properties(no_top_view),
        Err(ProjectDescriptorError::RequiredField("top_view"))
    ));
    assert_eq!(project.properties(), edited, "a refusal writes nothing");
    assert_eq!(project.revision(), published);
    let mut moved = edited;
    moved.include_search_paths.clear();
    assert!(
        !project.has_properties(&moved),
        "one field apart is not the same properties"
    );
}
