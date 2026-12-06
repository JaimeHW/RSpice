//! Resolve exact project PDK pins against the retained validated runtime packages.

use super::ValidatedPdkTechnologyPackage;
use rspice_model_library::{
    ProjectPdkPackagePin, ProjectTechnologyBinding, TechnologyBindingError,
};

pub fn project_pdk_package<'a>(
    packages: &'a [ValidatedPdkTechnologyPackage],
    binding: Option<&ProjectTechnologyBinding>,
) -> Result<Option<&'a ValidatedPdkTechnologyPackage>, String> {
    let Some(binding) = binding else {
        return Ok(None);
    };
    let Some(pin) = binding.pdk_package() else {
        return Err("Project technology binding has no PDK package pin.".to_owned());
    };
    validate_project_binding(packages, binding).map_err(binding_unavailable)?;
    packages
        .iter()
        .find(|package| {
            package
                .manifest()
                .package_id
                .eq_ignore_ascii_case(pin.package_id())
                && package.manifest().revision == pin.revision()
                && package.manifest_digest() == pin.manifest_digest()
                && package.archive_digest() == pin.archive_digest()
        })
        .map(Some)
        .ok_or_else(|| {
            "The project's exact PDK package is not present in the current trusted runtime catalog."
                .to_owned()
        })
}

/// Why a project's PDK binding does not resolve, as a reader is told it: a
/// technology this computer does not have says so in its own words.
fn binding_unavailable(error: TechnologyBindingError) -> String {
    match error {
        TechnologyBindingError::PdkPackageUnavailable { .. }
        | TechnologyBindingError::PdkPackageRuntime(_) => error.to_string(),
        error => format!("PDK project binding is unavailable: {error}"),
    }
}

pub fn validate_project_binding(
    packages: &[ValidatedPdkTechnologyPackage],
    binding: &ProjectTechnologyBinding,
) -> Result<(), TechnologyBindingError> {
    let pin = binding
        .pdk_package()
        .ok_or(TechnologyBindingError::MissingPdkPackage)?;
    validate_project_pin(packages, pin)
}

pub fn validate_project_pin(
    packages: &[ValidatedPdkTechnologyPackage],
    pin: &ProjectPdkPackagePin,
) -> Result<(), TechnologyBindingError> {
    pin.validate()?;
    let package = packages
        .iter()
        .find(|package| {
            package
                .manifest()
                .package_id
                .eq_ignore_ascii_case(pin.package_id())
                && package.manifest().revision == pin.revision()
                && package.manifest_digest() == pin.manifest_digest()
                && package.archive_digest() == pin.archive_digest()
        })
        .ok_or_else(|| TechnologyBindingError::PdkPackageUnavailable {
            package_id: pin.package_id().to_owned(),
            revision: pin.revision().to_owned(),
        })?;
    let observed = ProjectPdkPackagePin::from_package_metadata(package.metadata())?;
    if &observed != pin {
        return Err(TechnologyBindingError::PdkPackageMetadataDrift {
            package_id: pin.package_id().to_owned(),
            revision: pin.revision().to_owned(),
        });
    }
    package
        .runtime_compatibility()
        .map_err(TechnologyBindingError::PdkPackageRuntime)
}

/// Check the live model catalog and runtime PDK package for a project binding.
pub fn validate_project_technology_inputs(
    binding: &ProjectTechnologyBinding,
    models: &rspice_model_library::ModelCatalog,
    packages: &[ValidatedPdkTechnologyPackage],
) -> Result<(), String> {
    models.validate_attached_technology(Some(binding))?;
    validate_project_binding(packages, binding).map_err(binding_unavailable)
}

impl super::PdkTechnologyRegistry {
    pub fn project_pdk_package(
        &self,
        binding: Option<&ProjectTechnologyBinding>,
    ) -> Result<Option<&ValidatedPdkTechnologyPackage>, String> {
        super::project_pdk_package(self.validated_packages(), binding)
    }

    pub fn validate_project_binding(
        &self,
        binding: &ProjectTechnologyBinding,
    ) -> Result<(), TechnologyBindingError> {
        super::validate_project_binding(self.validated_packages(), binding)
    }
}
