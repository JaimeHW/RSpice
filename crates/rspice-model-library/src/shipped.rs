//! The named devices that ship with RSpice, as a library a part's model is
//! chosen from, and the texts of them a project keeps.
//!
//! A project keeps the text of each device its drawings name, so a project
//! written by one RSpice runs the same models in the next. The newest text is
//! this build's; a kept text that differs from it is an older one, and the
//! library the project reads has that text in its place.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use rspice_core_base::builtin_lib::LIBRARY_VERSION;
use rspice_core_base::builtin_lib::parts::{NAMED_PART_RECORDS, NAMED_PARTS, model_in, named_part};
use rspice_core_netlist::library::{LibParser, ResolvedLibSource};
use serde::{Deserialize, Serialize};

use crate::source_bundle::ImportLimits;
use crate::{ModelCatalog, ModelLibrary};

/// The name the library goes by, as a part names it and a page shows it.
pub const RSPICE_LIBRARY: &str = "RSpice library";

/// What is on record of a named device beside its model.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRecord {
    pub maker: String,
    /// The maker's own name for the family the device is sold in, when it is
    /// another than the device's number.
    pub line: Option<String>,
    /// What a buyer orders, each a number the maker sells today.
    pub order_codes: Vec<String>,
    pub sheet: DeviceSheet,
    /// The ratings a list of parts shows.
    pub ratings: Vec<DeviceRating>,
    /// The junction temperatures the maker rates it between, in Celsius.
    pub rated_temperature: [f64; 2],
    /// The other numbers the same device is sold under.
    pub also_sold_as: Vec<String>,
}

impl DeviceRecord {
    /// The maker, with its own name for the family the device is sold in.
    #[must_use]
    pub fn made_by(&self) -> String {
        match &self.line {
            Some(line) => format!("{}, {line}", self.maker),
            None => self.maker.clone(),
        }
    }

    /// What a buyer orders, as a sentence says it.
    #[must_use]
    pub fn sold_as(&self) -> String {
        let codes = match self.order_codes.as_slice() {
            [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
            codes => codes.concat(),
        };
        format!("{} sells it as {codes}.", self.maker)
    }
}

/// The data sheet a device's model is fitted to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceSheet {
    pub number: String,
    pub revision: String,
    pub date: String,
    pub address: String,
}

/// One rating of a device's data sheet.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceRating {
    pub name: String,
    pub value: f64,
    pub unit: String,
}

/// The text of one named device, as a project keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptDevice {
    pub name: String,
    pub text: String,
    /// The RSpice that wrote the text.
    pub version: String,
}

impl KeptDevice {
    /// The device `name` as this build ships it.
    fn shipped(name: &str) -> Option<Self> {
        named_part(name).map(|part| Self {
            name: part.name.to_owned(),
            text: part.text.to_owned(),
            version: LIBRARY_VERSION.to_owned(),
        })
    }

    /// Whether this build ships the device with this model.
    #[must_use]
    pub fn is_this_builds(&self) -> bool {
        named_part(&self.name).is_some_and(|part| part.model() == model_in(&self.text))
    }

    /// Whether this build ships the device with another model.
    #[must_use]
    pub fn has_newer(&self) -> bool {
        named_part(&self.name).is_some_and(|part| part.model() != model_in(&self.text))
    }
}

/// The device `name` as a project that keeps the texts `kept` has it: the
/// text kept, else this build's. None for a name the library has no device
/// of.
#[must_use]
pub fn device_kept(name: &str, kept: &[KeptDevice]) -> Option<KeptDevice> {
    (kept.iter())
        .find(|device| device.name.eq_ignore_ascii_case(name))
        .cloned()
        .or_else(|| KeptDevice::shipped(name))
}

/// Whether `library` has a model card called `name`, in any case.
fn defines(library: &ModelLibrary, name: &str) -> bool {
    (library.models.values()).any(|model| model.name.eq_ignore_ascii_case(name))
}

/// The record of the device called `name`, in any case.
#[must_use]
pub fn device_record(name: &str) -> Option<&'static DeviceRecord> {
    static RECORDS: OnceLock<Vec<(&'static str, DeviceRecord)>> = OnceLock::new();
    RECORDS
        .get_or_init(|| {
            NAMED_PART_RECORDS
                .iter()
                .map(|(name, record)| {
                    let record = serde_json::from_str(record)
                        .unwrap_or_else(|error| panic!("the record of {name}: {error}"));
                    (*name, record)
                })
                .collect()
        })
        .iter()
        .find(|(device, _)| device.eq_ignore_ascii_case(name))
        .map(|(_, record)| record)
}

/// Every named device this build ships, read when it is first asked for.
fn shipped_library() -> &'static ModelLibrary {
    static LIBRARY: OnceLock<ModelLibrary> = OnceLock::new();
    LIBRARY.get_or_init(|| {
        let texts = NAMED_PARTS.iter().map(|part| part.text);
        library_of(texts).expect("the shipped devices read")
    })
}

/// `texts`, each one device's, as one library.
fn library_of<'a>(texts: impl Iterator<Item = &'a str>) -> Result<ModelLibrary, String> {
    let text = texts.map(str::trim_end).collect::<Vec<_>>().join("\n\n");
    let path = Path::new("/").join(format!("{RSPICE_LIBRARY}.lib"));
    let mut parsed = LibParser::new("/").parse_string(&text);
    parsed.resolved_sources = vec![ResolvedLibSource {
        path: path.clone(),
        bytes: Arc::from(text.as_bytes()),
        content: Arc::from(text.as_str()),
    }];
    let mut catalog = ModelCatalog::default();
    let limits = ImportLimits {
        max_total_bytes: usize::MAX,
    };
    let name = catalog.import_external_library(&path, parsed, None, limits, |_| {
        Err("The RSpice library's devices read no Verilog-A.".to_owned())
    })?;
    let mut library = catalog
        .remove_library(&name)
        .ok_or_else(|| "The RSpice library was not read.".to_owned())?;
    // No file a project adds may take the library's name, so the import gave
    // these another.
    RSPICE_LIBRARY.clone_into(&mut library.name);
    Ok(library)
}

/// The library's devices as a project has them: this build's, and the texts
/// the project keeps that are not this build's.
#[derive(Debug, Clone, Default)]
pub struct ProjectDevices {
    /// The texts kept that are not this build's, by name, and the library
    /// with them in place of this build's.
    kept: Option<(Vec<KeptDevice>, Arc<ModelLibrary>)>,
}

impl PartialEq for ProjectDevices {
    fn eq(&self, other: &Self) -> bool {
        self.kept() == other.kept()
    }
}

impl ProjectDevices {
    /// The devices of a project that keeps the texts `kept`. A text this
    /// build ships as well is not held: it is read from the library.
    pub fn keeping(kept: impl IntoIterator<Item = KeptDevice>) -> Result<Self, String> {
        let mut kept = kept
            .into_iter()
            .filter(|device| !device.is_this_builds())
            .collect::<Vec<_>>();
        if kept.is_empty() {
            return Ok(Self::default());
        }
        kept.sort_by(|left, right| left.name.cmp(&right.name));
        let keeps = |name: &str| {
            kept.iter()
                .any(|device| device.name.eq_ignore_ascii_case(name))
        };
        let shipped = (NAMED_PARTS.iter())
            .filter(|part| !keeps(part.name))
            .map(|part| part.text);
        let library = library_of(shipped.chain(kept.iter().map(|device| device.text.as_str())))?;
        for device in &kept {
            if !defines(&library, &device.name) {
                return Err(format!(
                    "The text the project keeps of {} does not define it.",
                    device.name
                ));
            }
        }
        Ok(Self {
            kept: Some((kept, Arc::new(library))),
        })
    }

    /// The texts kept that are not this build's, in name order.
    #[must_use]
    pub fn kept(&self) -> &[KeptDevice] {
        self.kept.as_ref().map_or(&[], |(kept, _)| kept)
    }

    /// The text kept of `name` that is not this build's.
    #[must_use]
    pub fn kept_text(&self, name: &str) -> Option<&KeptDevice> {
        self.kept()
            .iter()
            .find(|device| device.name.eq_ignore_ascii_case(name))
    }

    /// The library as the project reads it.
    #[must_use]
    pub fn library(&self) -> &ModelLibrary {
        self.kept
            .as_ref()
            .map_or_else(|| shipped_library(), |(_, library)| library)
    }

    /// The device `name` with the text a run of the project reads.
    #[must_use]
    pub fn as_kept(&self, name: &str) -> Option<KeptDevice> {
        device_kept(name, self.kept())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shipped_device_reads_with_its_record() {
        let library = ProjectDevices::default();
        let library = library.library();
        assert_eq!(library.name, RSPICE_LIBRARY);
        assert_eq!(library.models.len(), NAMED_PARTS.len());
        for part in NAMED_PARTS {
            assert!(defines(library, part.name), "{}", part.name);
            let record = device_record(&part.name.to_ascii_lowercase()).expect(part.name);
            assert!(!record.maker.is_empty() && !record.order_codes.is_empty());
            assert!(record.rated_temperature[0] < record.rated_temperature[1]);
        }
    }

    #[test]
    fn a_kept_text_stands_in_for_the_shipped_one() {
        let shipped = named_part("2N7002").expect("the 2N7002 ships");
        let kept = |text: String| KeptDevice {
            name: "2N7002".to_owned(),
            text,
            version: "0.0.9".to_owned(),
        };
        let same = ProjectDevices::keeping([kept(shipped.text.to_owned())]).expect("it reads");
        assert_eq!(same, ProjectDevices::default());
        let reworded = kept(format!("* Other words.\n{}\n", shipped.model()));
        assert!(!reworded.has_newer());
        let same = ProjectDevices::keeping([reworded]).expect("it reads");
        assert_eq!(same, ProjectDevices::default());

        let older = kept("* Another text.\n.model 2N7002 VDMOS(VTO=2)\n".to_owned());
        let project = ProjectDevices::keeping([older.clone()]).expect("it reads");
        assert!(older.has_newer());
        assert_eq!(project.kept(), std::slice::from_ref(&older));
        assert_eq!(project.as_kept("2n7002"), Some(older));
        let threshold = |library: &ModelLibrary| {
            let model = (library.models.values())
                .find(|model| model.name == "2N7002")
                .expect("the 2N7002");
            (model.parameters.iter())
                .find(|(name, _)| name.eq_ignore_ascii_case("vto"))
                .map(|(_, value)| *value)
        };
        assert_eq!(threshold(project.library()), Some(2.0));
        assert_ne!(threshold(shipped_library()), Some(2.0));
        assert_eq!(project.library().models.len(), NAMED_PARTS.len());

        // A device a later RSpice no longer ships still runs in the project.
        let gone = KeptDevice {
            name: "OLD1".to_owned(),
            text: "* A diode.\n.model OLD1 D(IS=1n)\n".to_owned(),
            version: "0.0.9".to_owned(),
        };
        assert!(!gone.has_newer());
        let project = ProjectDevices::keeping([gone]).expect("it reads");
        assert!(defines(project.library(), "old1"));
        let wrong = kept("* Nothing.\n.model OTHER D\n".to_owned());
        assert!(ProjectDevices::keeping([wrong]).is_err());
    }
}
