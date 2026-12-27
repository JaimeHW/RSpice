//! Shared project Verilog-A/AMS build configuration for editing and execution.
//!
//! The profile is a project document selected by an explicit semantic role.
//! Its path is presentation only: compilation never infers policy from a
//! demonstration filename or from ambient host configuration.

use std::collections::{BTreeMap, BTreeSet};

use rspice_veriloga::{CompilerOptions, InterpreterFallbackPolicy, RuntimeQualificationOptions};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use rspice_design::project_sources::{MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES, ProjectSourceBundle};
use rspice_vocabulary::product::ContentDigest;

const VERILOGA_BUILD_PROFILE_SCHEMA: &str = "rspice.veriloga-build/v1";
const MAX_BUILD_PROFILE_BYTES: usize = 1024 * 1024;
const MAX_ENTRY_MODULES: usize = 4096;
const MAX_PREPROCESSOR_SYMBOLS: usize = 16_384;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerilogABuildProfile {
    pub schema: String,
    pub package: VerilogAPackage,
    /// Absent on older profiles. Preserve their serialized text and basic mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discipline_resolution: Option<rspice_veriloga::connect::ResolutionMode>,
    #[serde(default)]
    pub entry_modules: Vec<String>,
    /// Files to read as one shared work unit, in source order. Repeated
    /// reads are significant. An empty list selects the original root alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unit_roots: Vec<VerilogAUnitRoot>,
    #[serde(default)]
    pub include_paths: Vec<String>,
    #[serde(default)]
    pub preprocessor: VerilogAPreprocessorProfile,
    #[serde(default)]
    pub targets: VerilogATargetProfile,
    #[serde(default)]
    pub checks: VerilogACheckProfile,
    #[serde(default)]
    pub cell_bindings: BTreeMap<String, String>,
}

/// One occurrence in a project's compilation unit. Other saved source
/// files are available to includes but are never compiled on their own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerilogAUnitRoot {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<RootLanguage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RootLanguage {
    Verilog,
    #[serde(rename = "systemverilog")]
    SystemVerilog,
    VerilogAms,
}

impl VerilogAUnitRoot {
    fn effective_language(&self) -> Option<RootLanguage> {
        // Ordered units distinguish a Verilog helper from an AMS source.
        // Older single-root profiles keep the original compiler default.
        self.language.or_else(|| {
            (rspice_design::library::ViewType::of_hdl_root(&self.path)
                == Some(rspice_design::library::ViewType::Verilog))
            .then_some(RootLanguage::Verilog)
        })
    }
}

impl From<RootLanguage> for rspice_veriloga::ast::SourceLanguage {
    fn from(language: RootLanguage) -> Self {
        match language {
            RootLanguage::Verilog => Self::Verilog2005,
            RootLanguage::SystemVerilog => Self::SystemVerilog,
            RootLanguage::VerilogAms => Self::VerilogAms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerilogAPackage {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerilogAPreprocessorProfile {
    #[serde(default)]
    pub defines: BTreeMap<String, String>,
    #[serde(default)]
    pub undefines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerilogATargetProfile {
    #[serde(default = "enabled")]
    pub portable_interpreter: bool,
    #[serde(default)]
    pub generated_rust: bool,
    #[serde(default)]
    pub native_x64_jit: bool,
    #[serde(default)]
    pub fallback: VerilogAFallbackPolicy,
}

impl Default for VerilogATargetProfile {
    fn default() -> Self {
        Self {
            portable_interpreter: true,
            generated_rust: false,
            native_x64_jit: false,
            fallback: VerilogAFallbackPolicy::Allow,
        }
    }
}

const fn enabled() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerilogAFallbackPolicy {
    #[default]
    Allow,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerilogACheckProfile {
    #[serde(default = "enabled")]
    pub hidden_state: bool,
    #[serde(default = "enabled")]
    pub discontinuities: bool,
    #[serde(default = "enabled")]
    pub units_and_ranges: bool,
    #[serde(default = "enabled")]
    pub convergence: bool,
    #[serde(default = "enabled")]
    pub portability: bool,
}

impl Default for VerilogACheckProfile {
    fn default() -> Self {
        Self {
            hidden_state: true,
            discontinuities: true,
            units_and_ranges: true,
            convergence: true,
            portability: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedVerilogABuildProfile {
    pub profile: VerilogABuildProfile,
    pub logical_path: Option<String>,
    pub digest: ContentDigest,
    pub legacy_builtin: bool,
}

impl VerilogABuildProfile {
    pub fn starter(module: &str) -> Self {
        Self {
            schema: VERILOGA_BUILD_PROFILE_SCHEMA.to_owned(),
            package: VerilogAPackage {
                name: module.to_owned(),
                version: "0.1.0".to_owned(),
            },
            discipline_resolution: None,
            entry_modules: vec![module.to_owned()],
            unit_roots: Vec::new(),
            include_paths: Vec::new(),
            preprocessor: VerilogAPreprocessorProfile::default(),
            targets: VerilogATargetProfile::default(),
            checks: VerilogACheckProfile::default(),
            cell_bindings: BTreeMap::new(),
        }
    }

    pub fn parse(source: &str) -> Result<Self, String> {
        if source.len() > MAX_BUILD_PROFILE_BYTES {
            return Err(format!(
                "Verilog-A build profile exceeds the {MAX_BUILD_PROFILE_BYTES}-byte limit."
            ));
        }
        let profile: Self = toml::from_str(source)
            .map_err(|error| format!("Invalid Verilog-A build profile: {error}"))?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        self.validate()?;
        toml::to_string_pretty(self)
            .map_err(|error| format!("Could not encode Verilog-A build profile: {error}"))
    }

    pub(super) fn compiler_options(&self) -> CompilerOptions {
        CompilerOptions {
            defines: self
                .preprocessor
                .defines
                .iter()
                .map(|(name, value)| (name.clone(), Some(value.clone())))
                .collect(),
            undefines: self.preprocessor.undefines.clone(),
            discipline_resolution: self.discipline_resolution.unwrap_or_default(),
            ..crate::compilation::unified_runtime_compiler_options()
        }
    }

    pub(super) fn validate_selected_module(&self, module: &str) -> Result<(), String> {
        if !self.entry_modules.is_empty() && !self.entry_modules.iter().any(|entry| entry == module)
        {
            return Err(format!(
                "Selected module '{module}' is not declared by the Verilog-A build profile."
            ));
        }
        Ok(())
    }

    pub(super) const fn qualification_options(&self) -> RuntimeQualificationOptions {
        RuntimeQualificationOptions {
            generated_rust: self.targets.generated_rust,
            native_x64_jit: self.targets.native_x64_jit,
            // The build profile does not yet expose wasm qualification;
            // requesting none preserves the schema's exact prior behavior.
            wasm_jit: false,
            interpreter_fallback: match self.targets.fallback {
                VerilogAFallbackPolicy::Allow => InterpreterFallbackPolicy::Allow,
                VerilogAFallbackPolicy::Reject => InterpreterFallbackPolicy::Reject,
            },
        }
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if self.schema != VERILOGA_BUILD_PROFILE_SCHEMA {
            return Err(format!(
                "Unsupported Verilog-A build-profile schema '{}'; expected '{VERILOGA_BUILD_PROFILE_SCHEMA}'.",
                self.schema
            ));
        }
        validate_identifier(&self.package.name, "package name")?;
        semver::Version::parse(&self.package.version)
            .map_err(|error| format!("Invalid Verilog-A package version: {error}"))?;
        if !self.targets.portable_interpreter {
            return Err(
                "The portable interpreter is mandatory for a cross-platform Verilog-A package."
                    .to_owned(),
            );
        }
        validate_unique_identifiers(&self.entry_modules, "entry module", MAX_ENTRY_MODULES)?;
        validate_include_folders(&self.include_paths)?;
        if self.unit_roots.len() > rspice_design::project_sources::MAX_PROJECT_SOURCE_FILES {
            return Err("Too many compilation roots in the build profile.".to_owned());
        }
        for root in &self.unit_roots {
            rspice_design::project_sources::validate_logical_path(&root.path)
                .map_err(|error| error.to_string())?;
        }
        if self.preprocessor.defines.len() + self.preprocessor.undefines.len()
            > MAX_PREPROCESSOR_SYMBOLS
        {
            return Err(format!(
                "Verilog-A build profile exceeds the {MAX_PREPROCESSOR_SYMBOLS}-symbol preprocessor limit."
            ));
        }
        for name in self.preprocessor.defines.keys() {
            validate_identifier(name, "preprocessor definition")?;
        }
        validate_unique_identifiers(
            &self.preprocessor.undefines,
            "preprocessor undefinition",
            MAX_PREPROCESSOR_SYMBOLS,
        )?;
        if let Some(name) = self
            .preprocessor
            .undefines
            .iter()
            .find(|name| self.preprocessor.defines.contains_key(*name))
        {
            return Err(format!(
                "Preprocessor symbol '{name}' cannot be both defined and undefined."
            ));
        }
        for (cell, module) in &self.cell_bindings {
            validate_binding_path(cell)?;
            validate_identifier(module, "cell-model binding")?;
        }
        Ok(())
    }
}

impl VerilogABuildProfile {
    /// The storage root can differ from the first compile input after a
    /// profile edit. Never sort or deduplicate the authored input list.
    pub(super) fn virtual_sources(
        &self,
        root: &str,
        files: impl IntoIterator<Item = rspice_veriloga::VirtualSourceFile>,
        include_paths: impl IntoIterator<Item = String>,
    ) -> Result<rspice_veriloga::VirtualSourceBundle, String> {
        let first = self.unit_roots.first().map_or(root, |r| r.path.as_str());
        let bundle = rspice_veriloga::VirtualSourceBundle::new_with_include_paths(
            first,
            files,
            include_paths,
        )
        .map_err(|error| error.to_string())?;
        if self.unit_roots.is_empty() {
            return Ok(bundle);
        }
        let paths: Vec<_> = self.unit_roots.iter().map(|r| r.path.clone()).collect();
        let bundle = bundle.with_unit_roots(&paths).map_err(|e| e.to_string())?;
        let modes: Vec<_> = self
            .unit_roots
            .iter()
            .map(|r| r.effective_language().map(Into::into))
            .collect();
        bundle
            .with_root_languages(&modes)
            .map_err(|e| e.to_string())
    }

    /// The preprocessor closure records distinct files. A file included
    /// earlier may also be a root and must be read again at that position.
    pub(super) fn unit_key(
        &self,
        key: rspice_core::veriloga_store::CompiledModuleKey,
    ) -> rspice_core::veriloga_store::CompiledModuleKey {
        if self.unit_roots.is_empty() {
            return key;
        }
        let mut context = Vec::new();
        for root in &self.unit_roots {
            context.extend_from_slice(&(root.path.len() as u64).to_le_bytes());
            context.extend_from_slice(root.path.as_bytes());
            context.push(match root.effective_language() {
                None => 0,
                Some(RootLanguage::Verilog) => 1,
                Some(RootLanguage::SystemVerilog) => 2,
                Some(RootLanguage::VerilogAms) => 3,
            });
        }
        key.with_context("project compilation unit v1", &context)
    }
}

pub(super) fn project_bundle_as_virtual_with_profile(
    bundle: &ProjectSourceBundle,
    profile: &VerilogABuildProfile,
) -> Result<rspice_veriloga::VirtualSourceBundle, String> {
    let files = std::iter::once(rspice_veriloga::VirtualSourceFile::new(
        bundle.root().logical_path(),
        bundle.root().content(),
    ))
    .chain(
        bundle
            .files()
            .iter()
            .filter(|file| !bundle.is_build_profile(file.logical_path()))
            .map(|file| {
                rspice_veriloga::VirtualSourceFile::new(file.logical_path(), file.content())
            }),
    );
    // A source kept in files names each file by its whole path, so an
    // include folder is named the same way: a whole one as it is, a
    // relative one from the main file's folder.
    let root_folder = bundle
        .file()
        .and(bundle.root().logical_path().rsplit_once('/'))
        .map(|(folder, _)| folder);
    profile.virtual_sources(
        bundle.root().logical_path(),
        files,
        profile.include_paths.iter().filter_map(|folder| {
            rspice_design::project_sources::logical_include_folder(root_folder, folder)
        }),
    )
}

/// Check the cell-model bindings `profile` declares against what the compile
/// of `module_name` found (`specialist`).
pub(super) fn validate_profile_cell_bindings(
    specialist: &rspice_veriloga::specialist::SpecialistReport,
    module_name: &str,
    profile: &VerilogABuildProfile,
) -> Result<(), String> {
    for (instance_path, expected_module) in &profile.cell_bindings {
        let Some(actual) = specialist
            .evidence
            .instance_bindings
            .iter()
            .find(|binding| binding.instance_path == *instance_path)
        else {
            return Err(format!(
                "Cell-model binding '{instance_path}' references an instance path that is not present in the elaboration graph rooted at selected module '{module_name}'."
            ));
        };
        if actual.module_name != *expected_module {
            return Err(format!(
                "Cell-model binding '{instance_path}' expects module '{expected_module}', but the analyzed instance binds '{}'.",
                actual.module_name
            ));
        }
    }
    Ok(())
}

pub fn resolve_veriloga_build_profile(
    bundle: &ProjectSourceBundle,
) -> Result<ResolvedVerilogABuildProfile, String> {
    match bundle.build_profile_path() {
        None => {
            let module = module_name_from_path(bundle.root().logical_path());
            let mut profile = VerilogABuildProfile::starter(&module);
            // A legacy bundle has no authored module-selection contract. Its
            // file name is presentation metadata and must never be promoted
            // into executable semantics. With an empty entry list the
            // compiler selects the only declared module exactly, while a
            // multi-module source still fails closed until the project records
            // an explicit entry module.
            profile.entry_modules.clear();
            let encoded = profile.to_toml()?;
            Ok(ResolvedVerilogABuildProfile {
                profile,
                logical_path: None,
                digest: digest(encoded.as_bytes()),
                legacy_builtin: true,
            })
        }
        Some(path) => {
            let source = bundle.file_content(path).ok_or_else(|| {
                format!("Verilog-A build-profile role references missing document '{path}'.")
            })?;
            let profile = VerilogABuildProfile::parse(source)?;
            Ok(ResolvedVerilogABuildProfile {
                profile,
                logical_path: Some(path.to_owned()),
                digest: digest(source.as_bytes()),
                legacy_builtin: false,
            })
        }
    }
}

/// Whether `value` is an include folder a build profile accepts: any
/// folder, by its whole path or by its path from the main file's folder.
pub fn is_include_folder(value: &str) -> bool {
    validate_include_folder(value).is_ok()
}

/// Whether `value` is a preprocessor symbol a build profile accepts: letters,
/// digits and underscores, not starting with a digit.
pub fn is_preprocessor_symbol(value: &str) -> bool {
    validate_identifier(value, "preprocessor symbol").is_ok()
}

fn digest(bytes: &[u8]) -> ContentDigest {
    ContentDigest::from_bytes(Sha256::digest(bytes).into())
}

/// The module name a profile assumes for a source with none of its own: the
/// root file's stem, made a legal identifier.
pub fn module_name_from_path(path: &str) -> String {
    let stem = path
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .split('.')
        .next()
        .unwrap_or_default();
    let mut module = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if module.is_empty() || module.starts_with(|character: char| character.is_ascii_digit()) {
        module.insert_str(0, "model_");
    }
    module
}

fn validate_unique_identifiers(values: &[String], label: &str, limit: usize) -> Result<(), String> {
    if values.len() > limit {
        return Err(format!(
            "Verilog-A build profile exceeds the {limit}-{label} limit."
        ));
    }
    let mut unique = BTreeSet::new();
    for value in values {
        validate_identifier(value, label)?;
        if !unique.insert(value) {
            return Err(format!(
                "Duplicate {label} '{value}' in Verilog-A build profile."
            ));
        }
    }
    Ok(())
}

fn validate_identifier(value: &str, label: &str) -> Result<(), String> {
    let valid = !value.is_empty()
        && value.len() <= MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
        && value
            .chars()
            .next()
            .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
        && value
            .chars()
            .all(|character| character == '_' || character.is_ascii_alphanumeric());
    if !valid {
        return Err(format!("Invalid Verilog-A {label} '{value}'."));
    }
    Ok(())
}

fn validate_include_folders(values: &[String]) -> Result<(), String> {
    let mut unique = BTreeSet::new();
    for value in values {
        validate_include_folder(value)?;
        if !unique.insert(value.to_ascii_lowercase()) {
            return Err(format!(
                "Duplicate include folder '{value}' in Verilog-A build profile."
            ));
        }
    }
    Ok(())
}

fn validate_include_folder(value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.contains('\0') {
        return Err(format!("Invalid Verilog-A include folder '{value}'."));
    }
    Ok(())
}

fn validate_binding_path(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_PROJECT_SOURCE_LOGICAL_PATH_BYTES
        || value.contains('\0')
        || value.chars().any(char::is_control)
        || value
            .split('/')
            .any(|segment| validate_identifier(segment, "cell-binding path segment").is_err())
    {
        return Err(format!("Invalid Verilog-A cell binding '{value}'."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::project_sources::{
        ProjectSourceDependency, ProjectSourceFile, ProjectSourceOwner,
    };
    use rspice_veriloga::{RuntimeCompileReport, VerilogACompiler};

    #[test]
    fn ordered_unit_rejects_unsupported_partition_and_library_settings() {
        let profile = VerilogABuildProfile::starter("top");
        let text = profile.to_toml().unwrap();
        assert!(!text.contains("unit_roots"));
        assert_eq!(VerilogABuildProfile::parse(&text).unwrap(), profile);
        for field in [
            "compilation_units = [['a.sv'], ['b.sv']]",
            "library_map = 'library.map'",
            "unit_roots = [{ path = '../a.sv' }]",
            "unit_roots = [{ path = 'a.sv', language = 'unknown' }]",
            "unit_roots = [{ path = 'a.sv', library = 'other' }]",
        ] {
            assert!(
                VerilogABuildProfile::parse(&format!("{field}\n{text}")).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn ordered_unit_selects_the_declaring_file_and_its_own_language() {
        use super::super::{
            project_virtual_compile_limits, source_profile::survey_veriloga_import,
        };
        use rspice_design::library::ViewType;
        use rspice_veriloga::{VirtualSourceFile, ast::SourceLanguage};
        for (first, source, name, code, language, kind) in [
            (
                "lib/child.v",
                "module child; endmodule\n",
                "top.sv",
                "module top; logic q; child u(); endmodule\n",
                None,
                ViewType::SystemVerilog,
            ),
            (
                "lib/p.sv",
                "package p; localparam int N=1; endpackage\n",
                "top.v",
                "module top; reg q; endmodule\n",
                None,
                ViewType::Verilog,
            ),
            (
                "lib/p.sv",
                "package p; localparam int N=1; endpackage\n",
                "top.v",
                "module top; reg q; endmodule\n",
                Some(RootLanguage::VerilogAms),
                ViewType::VerilogAms,
            ),
            (
                "lib/child.v",
                "module child; endmodule\n",
                "top.v",
                "module top; logic q; child u(); endmodule\n",
                Some(RootLanguage::SystemVerilog),
                ViewType::SystemVerilog,
            ),
        ] {
            let mut profile = VerilogABuildProfile::starter("top");
            profile.unit_roots = vec![
                VerilogAUnitRoot {
                    path: first.into(),
                    language: None,
                },
                VerilogAUnitRoot {
                    path: name.into(),
                    language,
                },
            ];
            let sources = || {
                [
                    VirtualSourceFile::new(name, code),
                    VirtualSourceFile::new(first, source),
                ]
            };
            let survey = survey_veriloga_import(name, sources(), &profile).unwrap();
            let declaration = survey.tops[0].declaration.as_ref().unwrap();
            assert_eq!((declaration.path.as_str(), declaration.view), (name, kind));
            let bundle = profile.virtual_sources(name, sources(), []).unwrap();
            assert_eq!(bundle.root_path(), first);
            let prepared = VerilogACompiler::new(profile.compiler_options())
                .prepare_virtual_runtime_source(&bundle, project_virtual_compile_limits())
                .unwrap();
            let expected = match kind {
                ViewType::Verilog => SourceLanguage::Verilog2005,
                ViewType::VerilogAms => SourceLanguage::VerilogAms,
                _ => SourceLanguage::SystemVerilog,
            };
            assert_eq!(prepared.module_origin("top"), Some((name, expected)));
        }
    }

    #[test]
    fn discipline_resolution_round_trips_and_unknown_modes_fail() {
        use rspice_veriloga::connect::ResolutionMode;
        let mut profile = VerilogABuildProfile::starter("device");
        assert_eq!(
            profile.compiler_options().discipline_resolution,
            ResolutionMode::Basic
        );
        assert!(!profile.to_toml().unwrap().contains("discipline_resolution"));
        profile.discipline_resolution = Some(ResolutionMode::Detail);
        let encoded = profile.to_toml().unwrap();
        assert!(encoded.contains("discipline_resolution = \"detail\""));
        let decoded = VerilogABuildProfile::parse(&encoded).unwrap();
        assert_eq!(
            decoded.compiler_options().discipline_resolution,
            ResolutionMode::Detail
        );
        assert!(VerilogABuildProfile::parse(&encoded.replace("detail", "wrong")).is_err());
    }

    #[test]
    fn persisted_profile_is_selected_by_role_not_filename() {
        let profile = VerilogABuildProfile::starter("device").to_toml().unwrap();
        let bundle = ProjectSourceBundle::try_new_with_build_profile(
            ProjectSourceOwner::ProjectWide,
            "models/device.va",
            "module device; endmodule\n",
            [ProjectSourceFile::try_new("config/release.data", profile).unwrap()],
            [
                ProjectSourceDependency::try_new("models/device.va", "config/release.data")
                    .unwrap(),
            ],
            Some("config/release.data".to_owned()),
        )
        .unwrap();

        let resolved = resolve_veriloga_build_profile(&bundle).unwrap();
        assert_eq!(
            resolved.logical_path.as_deref(),
            Some("config/release.data")
        );
        assert_eq!(resolved.profile.entry_modules, ["device"]);
        assert!(!resolved.legacy_builtin);
    }

    #[test]
    fn legacy_profile_never_invents_an_entry_module_from_the_file_name() {
        let bundle = ProjectSourceBundle::try_new(
            ProjectSourceOwner::ProjectWide,
            "presentation_name.va",
            "module actual_model; endmodule\n",
            [],
            [],
        )
        .unwrap();

        let resolved = resolve_veriloga_build_profile(&bundle).unwrap();
        assert!(resolved.legacy_builtin);
        assert!(resolved.profile.entry_modules.is_empty());
        assert_eq!(resolved.profile.package.name, "presentation_name");
    }

    #[test]
    fn malformed_or_unsafe_profile_fails_closed() {
        let malformed = r#"
schema = "rspice.veriloga-build/v1"
entry_modules = ["device"]
include_paths = [""]

[package]
name = "device"
version = "1.0.0"
"#;
        let error = VerilogABuildProfile::parse(malformed).unwrap_err();
        assert!(error.contains("Invalid Verilog-A include folder"));
    }

    #[test]
    fn profile_round_trip_preserves_exact_policy() {
        let mut profile = VerilogABuildProfile::starter("device");
        profile.package.version = "2.3.4-rc.1".to_owned();
        profile.targets.generated_rust = true;
        profile.targets.fallback = VerilogAFallbackPolicy::Reject;
        profile
            .preprocessor
            .defines
            .insert("CORNER".to_owned(), "fast".to_owned());
        let encoded = profile.to_toml().unwrap();
        assert_eq!(VerilogABuildProfile::parse(&encoded).unwrap(), profile);
    }

    fn cell_binding_report() -> RuntimeCompileReport {
        VerilogACompiler::default()
            .compile_runtime(
                r#"
module leaf(p, n);
  inout p, n; electrical p, n;
endmodule
module child(p, n);
  inout p, n; electrical p, n;
  leaf inner (.p(p), .n(n));
endmodule
module top(p, n);
  inout p, n; electrical p, n;
  child outer (.p(p), .n(n));
endmodule
"#,
                Some("top"),
            )
            .unwrap()
    }

    #[test]
    fn build_profile_cell_bindings_match_exact_elaboration_paths() {
        let report = cell_binding_report();
        let mut profile = VerilogABuildProfile::starter("top");
        profile
            .cell_bindings
            .insert("outer".to_owned(), "child".to_owned());
        profile
            .cell_bindings
            .insert("outer/inner".to_owned(), "leaf".to_owned());

        validate_profile_cell_bindings(
            &report.specialist,
            report.abi.module_name.as_str(),
            &profile,
        )
        .unwrap();
    }

    #[test]
    fn build_profile_cell_bindings_fail_closed_on_path_or_module_mismatch() {
        let report = cell_binding_report();
        let mut profile = VerilogABuildProfile::starter("top");
        profile
            .cell_bindings
            .insert("outer/inner".to_owned(), "wrong".to_owned());
        let mismatch = validate_profile_cell_bindings(
            &report.specialist,
            report.abi.module_name.as_str(),
            &profile,
        )
        .unwrap_err();
        assert!(mismatch.contains("expects module 'wrong'"));

        profile.cell_bindings.clear();
        profile
            .cell_bindings
            .insert("inner".to_owned(), "leaf".to_owned());
        let missing = validate_profile_cell_bindings(
            &report.specialist,
            report.abi.module_name.as_str(),
            &profile,
        )
        .unwrap_err();
        assert!(missing.contains("not present in the elaboration graph"));
    }
}
