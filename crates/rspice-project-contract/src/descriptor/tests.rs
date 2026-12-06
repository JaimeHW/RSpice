use super::*;
use sha2::Digest as _;

fn technology_binding_fixture() -> ProjectTechnologyBinding {
    let root = PathBuf::from(r"C:\qualified-pdk\models.lib");
    serde_json::from_value(serde_json::json!({
        "schema_version": PROJECT_TECHNOLOGY_BINDING_SCHEMA_VERSION,
        "package_name": "Qualified analog models",
        "package_version": "2026.07",
        "technology_node": "180 nm",
        "model_library": "qualified_analog",
        "root_source": root,
        "source_closure": [rspice_model_library::ModelSourcePin {
            path: root.clone(),
            digest: rspice_vocabulary::product::ContentDigest::from_bytes([0x4a; 32]),
        }],
        "source_edges": [],
        "model_count": 14,
        "process_sections": ["ff", "ss", "tt"],
        "pdk_package": null,
    }))
    .expect("technology binding fixture deserializes")
}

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
fn pdk_package_pin_is_strictly_validated_and_round_trips_with_the_project_binding() {
    let binding = technology_binding_fixture();
    let mut value = serde_json::to_value(&binding).expect("binding serializes");
    value["pdk_package"] = serde_json::json!({
        "schema_version": PROJECT_PDK_PACKAGE_PIN_SCHEMA_VERSION,
        "package_id": "demo180",
        "revision": "2.3.1",
        "manifest_digest": rspice_vocabulary::product::ContentDigest::from_bytes([0x11; 32]),
        "archive_digest": rspice_vocabulary::product::ContentDigest::from_bytes([0x22; 32]),
        "technology_name": "Demo 180 nm",
        "publisher_id": "rspice-foundry-demo",
        "process_node_nm": 180,
        "stack_name": "1P2M",
        "execution_targets": ["desktop", "web-assembly", "mobile"]
    });
    let restored: ProjectTechnologyBinding =
        serde_json::from_value(value.clone()).expect("strict PDK pin deserializes");
    restored.validate().expect("PDK binding validates");
    assert_eq!(
        serde_json::from_str::<ProjectTechnologyBinding>(
            &serde_json::to_string(&restored).expect("binding serializes")
        )
        .expect("binding round trips"),
        restored
    );

    value["pdk_package"]["execution_targets"] = serde_json::json!(["desktop", "desktop"]);
    let duplicate_targets: ProjectTechnologyBinding =
        serde_json::from_value(value).expect("shape deserializes");
    assert!(matches!(
        duplicate_targets.validate(),
        Err(TechnologyBindingError::InvalidPdkPackage(_))
    ));
}

#[test]
fn technology_attachment_is_atomic_revisioned_and_idempotent() {
    let mut project = ProjectDescriptor::default();
    let initial_revision = project.revision();
    let binding = technology_binding_fixture();

    let committed = project
        .attach_technology(binding.clone(), None)
        .expect("valid binding commits");
    assert_eq!(committed.get(), initial_revision.get() + 1);
    assert_eq!(project.technology_binding(), Some(&binding));
    assert_eq!(
        project.technology.as_deref(),
        Some(binding.display_label().as_str())
    );
    assert_eq!(
        project
            .attach_technology(binding, None)
            .expect("identical binding is a no-op"),
        committed
    );

    let mut rejected =
        serde_json::to_value(technology_binding_fixture()).expect("binding serializes");
    rejected["model_count"] = serde_json::json!(0);
    let rejected = serde_json::from_value(rejected).expect("invalid binding shape deserializes");
    let before = project.clone();
    assert!(matches!(
        project.attach_technology(rejected, None),
        Err(ProjectDescriptorError::Technology(
            TechnologyBindingError::NoModels
        ))
    ));
    assert_eq!(project.revision(), before.revision());
    assert_eq!(project.technology, before.technology);
    assert_eq!(project.technology_binding(), before.technology_binding());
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

/// A technology's name, version and library are recorded at whatever length
/// the PDK gives them: only an empty name, one spaced at either end or one
/// holding a control character is refused.
#[test]
fn a_technology_named_at_any_length_attaches() {
    let long = "Qualified analog models for the 180 nm mixed-signal process ".repeat(20);
    let long = long.trim_end();
    assert!(long.chars().count() > 1_000);
    let mut binding = serde_json::to_value(technology_binding_fixture()).expect("serializes");
    binding["package_name"] = serde_json::Value::String(long.to_owned());
    binding["package_version"] = serde_json::Value::String(long.to_owned());
    let binding: ProjectTechnologyBinding = serde_json::from_value(binding).expect("restores");
    binding.validate().expect("a long name validates");
    let mut project = ProjectDescriptor::default();
    project
        .attach_technology(binding, None)
        .expect("the attachment commits");
    assert_eq!(project.technology_binding().unwrap().package_name(), long);

    let mut spaced = serde_json::to_value(technology_binding_fixture()).expect("serializes");
    spaced["package_name"] = serde_json::Value::String(format!("{long} "));
    let spaced: ProjectTechnologyBinding = serde_json::from_value(spaced).expect("restores");
    assert!(matches!(
        spaced.validate(),
        Err(TechnologyBindingError::SurroundingWhitespace(
            "package_name"
        ))
    ));
}

/// Detaching the technology is one revision like attaching it, and a
/// project can attach again after it. A project with nothing attached has
/// nothing to detach.
#[test]
fn a_technology_detaches_as_one_revision() {
    let mut project = ProjectDescriptor::default();
    let binding = technology_binding_fixture();
    assert_eq!(
        project.detach_technology(),
        Err(ProjectDescriptorError::NoOpTechnologyChange)
    );
    project
        .attach_technology(binding.clone(), None)
        .expect("the attachment commits");
    let attached = project.revision();
    let detached = project.detach_technology().expect("the detach commits");
    assert_eq!(detached.get(), attached.get() + 1);
    assert_eq!(project.technology_binding(), None);
    assert_eq!(project.technology, None);
    project
        .attach_technology(binding, None)
        .expect("a detached project attaches again");
    project.validate().expect("attach after detach validates");
}

#[test]
fn attached_technology_detects_exact_catalog_drift() {
    let root = PathBuf::from(r"C:\qualified-pdk\models.lib");
    let bytes = b".model nch nmos level=1\n".to_vec();
    let digest =
        rspice_vocabulary::product::ContentDigest::from_bytes(sha2::Sha256::digest(&bytes).into());
    let mut library = rspice_model_library::ModelLibrary::new("qualified_analog")
        .with_technology("Qualified analog models", "180 nm");
    library.version = "2026.07".to_owned();
    library.root_path = Some(root.clone());
    library.source_closure = vec![rspice_model_library::ModelSourcePin {
        path: root.clone(),
        digest,
    }];
    library.source_contents = vec![rspice_model_library::ModelSourceContent { path: root, bytes }];
    library.add_model(rspice_model_library::DeviceModel::new(
        "nch",
        rspice_model_library::ModelType::Nmos,
    ));
    let binding = ProjectTechnologyBinding::from_model_library(&library)
        .expect("exact retained source is attachable");
    binding
        .validate_model_library(&library)
        .expect("unchanged catalog matches");

    library.version = "2026.08".to_owned();
    assert!(matches!(
        binding.validate_model_library(&library),
        Err(TechnologyBindingError::CatalogDrift { .. })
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
    assert_eq!(project.properties(), edited, "a refusal writes nothing");
    assert_eq!(project.revision(), published);
    let mut moved = edited;
    moved.include_search_paths.clear();
    assert!(
        !project.has_properties(&moved),
        "one field apart is not the same properties"
    );
}
