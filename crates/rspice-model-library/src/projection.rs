//! Projection of parsed source into model catalogs and exact callable interfaces.

use crate::{
    DeviceModel, ModelLevel, ModelLibrary, ModelSubcircuitInterface, ModelType, ProcessCorner,
    SkippedDefinition, subcircuit_interface_key,
};
use rspice_core_base::source_location::display_source_path;
use std::{collections::HashMap, path::Path};

impl DeviceModel {
    /// Project one parsed card with its exact file and optional section provenance.
    pub fn from_parsed(
        model: &rspice_core_netlist::library::ParsedModel,
        file_path: &Path,
        section: Option<&str>,
    ) -> DeviceModel {
        let model_type = ModelType::from_name(&model.spice_type);

        DeviceModel {
            name: model.name.clone(),
            section: section.map(str::to_owned),
            model_type,
            spice_type: Some(model.spice_type.clone()),
            // A catalog is read before any deck chooses a dialect, so a card
            // is classified as the default dialect reads it.
            level: card_level(model),
            spice_level: model.level,
            model_version: model.version,
            description: model.description.clone().unwrap_or_default(),
            l_min: model.lmin,
            l_max: model.lmax,
            w_min: model.wmin,
            w_max: model.wmax,
            vdd: None,
            vth0: None,
            file_path: Some(
                model
                    .source_file
                    .as_deref()
                    .unwrap_or(file_path)
                    .to_path_buf(),
            ),
            parameters: model.parameters.clone(),
            string_parameters: model.string_params.clone(),
            source_line: model.source_line,
        }
    }
}

/// The family a parsed card claims, as the default dialect reads it. A
/// LEVEL=7 MOS card that names VERSION or a BSIM3 parameter is PSpice's
/// BSIM3, as the engine runs it; any other LEVEL=7 card the engine refuses,
/// and it stays unclassified.
fn card_level(model: &rspice_core_netlist::library::ParsedModel) -> ModelLevel {
    use rspice_core_base::config::SpiceDialect;
    let dialect = SpiceDialect::default();
    let level = ModelLevel::from_spice_card(model.level, &model.spice_type, dialect);
    let mos = matches!(
        model.spice_type.trim().to_ascii_uppercase().as_str(),
        "NMOS" | "PMOS"
    );
    let pspice_bsim3 = level == ModelLevel::Unknown
        && model.level == Some(7)
        && mos
        && dialect == SpiceDialect::BestAvailable
        && rspice_core_base::bsim3_signature::level7_names_pspice_bsim3(
            (model.parameters.keys())
                .chain(model.string_params.keys())
                .map(String::as_str),
        );
    if pspice_bsim3 {
        ModelLevel::Bsim3v3
    } else {
        level
    }
}

impl ModelLevel {
    /// Classify what a model card *claims to be* for browsing/filtering.
    /// The card's type keyword wins over the LEVEL number because several
    /// LEVEL values are overloaded across device families (e.g. 8 is
    /// BSIM3v3 on a MOS card but HICUM/L2 on a BJT card, and 2002 is MVSG
    /// on MOS but DIODE_CMC on a diode), and a MOS LEVEL is read as
    /// `dialect` reads it: the Best dialect runs LEVEL 5, 12, 44 and 55 on EKV
    /// 2.6, as LTspice and QSPICE number it, where ngspice's 55 is BSIM3-SOI
    /// FD. This is not a statement of native engine support.
    pub fn from_spice_card(
        level: Option<u32>,
        spice_type: &str,
        dialect: rspice_core_base::config::SpiceDialect,
    ) -> ModelLevel {
        let type_token = spice_type.trim().to_ascii_uppercase();

        // Family-named cards classify regardless of LEVEL.
        let by_name = match type_token.as_str() {
            t if t.starts_with("BSIMSOI") || t.starts_with("BSIM-SOI") => Some(ModelLevel::BsimSoi),
            t if t.starts_with("BSIMCMG") => Some(ModelLevel::BsimCmg),
            t if t.starts_with("BSIMBULK") => Some(ModelLevel::BsimBulk),
            t if t.starts_with("BSIMIMG") => Some(ModelLevel::BsimImg),
            t if t.starts_with("PSP") => Some(ModelLevel::Psp),
            t if t.starts_with("EKV") => Some(ModelLevel::Ekv),
            t if t.starts_with("HISIM") => Some(ModelLevel::HiSim),
            t if t.starts_with("L_UTSOI") || t.starts_with("LUTSOI") => Some(ModelLevel::LUtsoi),
            "MOSVAR" => Some(ModelLevel::Mosvar),
            t if t.starts_with("MVSG") => Some(ModelLevel::Mvsg),
            t if t.starts_with("VDMOS") || t == "NVDMOS" || t == "PVDMOS" => {
                Some(ModelLevel::Vdmos)
            }
            t if t.starts_with("VBIC") => Some(ModelLevel::Vbic),
            t if t.starts_with("MEXTRAM")
                || t.starts_with("BJT505")
                || t.starts_with("BJTD505") =>
            {
                Some(ModelLevel::Mextram)
            }
            t if t.starts_with("HICUM") => Some(ModelLevel::Hicum),
            t if t.starts_with("ASMHEMT")
                || t.starts_with("ANGELOV")
                || t.starts_with("EPFL_HEMT")
                || t.starts_with("EPFLHEMT") =>
            {
                Some(ModelLevel::Hemt)
            }
            "JUNCAP200" => Some(ModelLevel::Juncap),
            "DIODE_CMC" => Some(ModelLevel::DiodeCmc),
            t if t.starts_with("R2_CMC")
                || t.starts_with("R3_CMC")
                || t == "R2"
                || t == "R3"
                || t == "R2_ET" =>
            {
                Some(ModelLevel::RCmc)
            }
            _ => None,
        };
        if let Some(family) = by_name {
            return family;
        }

        let is_bjt = matches!(type_token.as_str(), "NPN" | "PNP" | "LPNP");
        let is_mos = matches!(type_token.as_str(), "NMOS" | "PMOS");
        let is_diode = matches!(type_token.as_str(), "D" | "DIODE");
        let is_resistor = matches!(type_token.as_str(), "R" | "RES" | "RESISTOR");

        match level {
            Some(4 | 9 | 11 | 12 | 13) if is_bjt => ModelLevel::Vbic,
            Some(8 | 230 | 234) if is_bjt => ModelLevel::Hicum,
            Some(504 | 505) if is_bjt => ModelLevel::Mextram,
            Some(200) if is_diode => ModelLevel::Juncap,
            Some(2002) if is_diode => ModelLevel::DiodeCmc,
            Some(1002 | 1003) if is_resistor => ModelLevel::RCmc,
            Some(1) => ModelLevel::SpiceLevel1,
            Some(3) => ModelLevel::SpiceLevel3,
            Some(8 | 49) if is_mos => ModelLevel::Bsim3v3,
            Some(14 | 54) if is_mos => ModelLevel::Bsim4,
            Some(5 | 12 | 44 | 55)
                if is_mos && dialect == rspice_core_base::config::SpiceDialect::BestAvailable =>
            {
                ModelLevel::Ekv
            }
            Some(10 | 55..=57 | 70470) if is_mos => ModelLevel::BsimSoi,
            Some(107 | 108 | 110 | 111) if is_mos => ModelLevel::BsimCmg,
            Some(104) if is_mos => ModelLevel::Psp,
            Some(260 | 301) if is_mos => ModelLevel::Ekv,
            Some(10240) if is_mos => ModelLevel::LUtsoi,
            Some(1000) if is_mos => ModelLevel::Mosvar,
            Some(2002) if is_mos => ModelLevel::Mvsg,
            Some(18) if is_mos => ModelLevel::Vdmos,
            // Preserve the historical level-only classification for cards
            // whose type keyword was not recognized.
            Some(8 | 49) => ModelLevel::Bsim3v3,
            Some(14 | 54) => ModelLevel::Bsim4,
            _ => ModelLevel::Unknown,
        }
    }
}

impl ModelSubcircuitInterface {
    /// Project the callable interface using the included source's own
    /// provenance. A card its body names and does not define is looked up
    /// among `section_cards`, those of its own section, then among
    /// `top_cards`, those outside every section, by its name in any case, as
    /// a deck reads names.
    pub fn from_parsed(
        subcircuit: &rspice_core_netlist::library::ParsedSubcircuit,
        file_path: &Path,
        section: Option<&str>,
        section_cards: Option<&HashMap<String, DeviceModel>>,
        top_cards: &HashMap<String, DeviceModel>,
    ) -> Self {
        fn named<'a>(
            cards: &'a HashMap<String, DeviceModel>,
            card: &str,
        ) -> Option<&'a DeviceModel> {
            cards.get(card).or_else(|| {
                cards
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(card))
                    .map(|(_, model)| model)
            })
        }
        let outer = |card: &str| {
            section_cards
                .and_then(|cards| named(cards, card))
                .or_else(|| named(top_cards, card))
                .and_then(|card| {
                    let kind = card.spice_type.as_deref().unwrap_or_default();
                    let flags = (card.parameters.keys())
                        .chain(card.string_parameters.keys())
                        .map(|name| name.to_ascii_lowercase())
                        .collect::<Vec<_>>()
                        .join(" ");
                    crate::subcircuit_body::mos_channel(kind, &flags)
                })
        };
        Self {
            calls: crate::subcircuit_body::calls(&subcircuit.content),
            power_mosfet: crate::subcircuit_body::lone_mosfet(
                &subcircuit.content,
                &subcircuit.pins,
                outer,
            ),
            name: subcircuit.name.clone(),
            ports: subcircuit.pins.clone(),
            parameter_defaults: subcircuit
                .parameter_defaults
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            description: subcircuit.description.clone(),
            file_path: Some(
                subcircuit
                    .source_file
                    .as_deref()
                    .unwrap_or(file_path)
                    .to_path_buf(),
            ),
            source_line: subcircuit.source_line,
            section: section.map(str::to_owned),
        }
    }
}

impl ModelLibrary {
    /// Read what the file `root` defines from its parse: every section's
    /// definitions and those outside them. A definition that cannot be read,
    /// or repeats one, is left out and listed with the reason. Adding a file,
    /// saving the project that keeps it and opening it again all read it
    /// here, so they agree on what it defines.
    pub fn read_definitions(
        &mut self,
        result: &rspice_core_netlist::library::LibParseResult,
        root: &Path,
    ) {
        self.models.clear();
        self.top_level_models.clear();
        self.section_models.clear();
        self.subcircuits.clear();
        self.declared_sections = result
            .section_names()
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        self.skipped_definitions = skipped_definitions(result);

        for model in &result.top_level_models {
            let device_model = DeviceModel::from_parsed(model, root, None);
            self.top_level_models
                .insert(device_model.name.clone(), device_model);
        }
        // The cards come first: a subcircuit's MOSFET may use one.
        for lib_section in &result.sections {
            let section_models = self
                .section_models
                .entry(lib_section.name.clone())
                .or_default();
            for model in &lib_section.models {
                let device_model = DeviceModel::from_parsed(model, root, Some(&lib_section.name));
                section_models.insert(device_model.name.clone(), device_model);
            }
        }

        // Every section's interfaces are retained, not just the selected one:
        // a subcircuit is addressable by section-qualified identity, and a
        // library that declares only `.subckt` definitions is still a library.
        let mut read = HashMap::new();
        insert_parsed_subcircuits(self, &mut read, &result.top_level_subcircuits, root, None);
        for lib_section in &result.sections {
            insert_parsed_subcircuits(
                self,
                &mut read,
                &lib_section.subcircuits,
                root,
                Some(&lib_section.name),
            );
        }
        // The reader writes a path with this computer's separators. A file
        // the project keeps goes by one name on every computer, so each
        // definition names its file as the library lists it.
        let Self {
            source_closure,
            top_level_models,
            section_models,
            subcircuits,
            ..
        } = self;
        for path in top_level_models
            .values_mut()
            .chain(section_models.values_mut().flat_map(HashMap::values_mut))
            .map(|model| &mut model.file_path)
            .chain(
                subcircuits
                    .values_mut()
                    .map(|subcircuit| &mut subcircuit.file_path),
            )
            .flatten()
        {
            if let Some(listed) = source_closure.iter().find(|file| file.path == *path) {
                path.clone_from(&listed.path);
            }
        }
        self.refresh_effective_model_projection();
    }

    /// Replace the parsed catalog while retaining the caller's source authority.
    /// The caller receives a complete value only after section, interface, and
    /// executable-content validation succeeds; failed imports cannot publish it.
    pub fn with_parsed_catalog(
        mut self,
        result: &rspice_core_netlist::library::LibParseResult,
        root: &Path,
        section: Option<&str>,
        diagnostic_name: &str,
    ) -> Result<Self, String> {
        self.read_definitions(result, root);
        self.model_definition_metadata.clear();
        self.corners.clear();

        for section_name in result.section_names() {
            // Build the corner through its section contract rather than by
            // field assignment: a corner with no section binding materializes
            // to nothing, so a bare name would seal an empty corner.
            let corner =
                ProcessCorner::from_composite_section(section_name, root.to_path_buf(), false);
            self.corners.insert(corner.name.clone(), corner);
        }

        // A section the reader named must be one the file declares; the
        // file's first is the one a test that says nothing of it reads.
        let selected_section = section.map(str::to_owned).or_else(|| {
            result
                .section_names()
                .first()
                .map(|name| (*name).to_owned())
        });

        if let Some(section_name) = selected_section.as_deref() {
            if let Some(lib_section) = result.get_section(section_name) {
                if let Some(corner) = self.corners.get_mut(&lib_section.name) {
                    corner.is_default = true;
                }
            } else {
                return Err(format!(
                    "Section '{}' not found. Available: {:?}",
                    section_name,
                    result.section_names()
                ));
            }
        }
        if self.top_level_models.is_empty()
            && self.section_models.values().all(HashMap::is_empty)
            && self.subcircuits.is_empty()
            && !sets_parameters(result)
            && !has_authenticated_veriloga_sources(result)?
            && !self.is_touchstone()
        {
            return Err(format!(
                "'{}' holds no model, parameter, subcircuit or Verilog-A module RSpice can use",
                diagnostic_name
            ));
        }
        Ok(self)
    }
}

/// The definitions a parse refused on their own: a card that failed to parse
/// and an encrypted block. Errors that concern the file or its dependencies
/// are not here; they refuse the whole import.
fn skipped_definitions(
    result: &rspice_core_netlist::library::LibParseResult,
) -> Vec<SkippedDefinition> {
    let broken = result.errors.iter().filter_map(|error| {
        error.definition.as_ref().map(|name| SkippedDefinition {
            name: name.clone(),
            file: error.file.clone(),
            line: error.line,
            reason: sentence(&error.message),
        })
    });
    let encrypted = result.encrypted.iter().map(|block| SkippedDefinition {
        name: block.name.clone().unwrap_or_else(|| {
            block
                .file
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        }),
        file: block.file.clone(),
        line: Some(block.line),
        reason: block.message(),
    });
    broken.chain(encrypted).collect()
}

/// A parser diagnostic as a sentence: capitalized and stopped.
fn sentence(message: &str) -> String {
    let mut characters = message.chars();
    let mut sentence = characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect::<String>())
        .unwrap_or_default();
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

/// Project one parsed subcircuit onto its callable interface. A subcircuit
/// carries its own source file when it was reached through an include, so
/// that path wins over the root being scanned. A second definition of a name
/// already in the section is skipped and reported; the first one stands, as
/// it does for the engine's own first-definition lookup. `read` finds the key
/// of each one already in the library by that key in lower case, as a run
/// tells no case apart.
fn insert_parsed_subcircuits(
    library: &mut ModelLibrary,
    read: &mut HashMap<String, String>,
    parsed: &[rspice_core_netlist::library::ParsedSubcircuit],
    file_path: &Path,
    section: Option<&str>,
) {
    for subcircuit in parsed {
        // A card the file defines outside the body: in the same section,
        // or outside every section.
        let interface = ModelSubcircuitInterface::from_parsed(
            subcircuit,
            file_path,
            section,
            section.and_then(|section| library.section_models.get(section)),
            &library.top_level_models,
        );
        let key = subcircuit_interface_key(interface.section.as_deref(), &interface.name);
        let folded = key.to_ascii_lowercase();
        let existing = read
            .get(&folded)
            .and_then(|key| library.subcircuits.get(key));
        if let Some(existing) = existing {
            library.skipped_definitions.push(SkippedDefinition {
                name: interface.name.clone(),
                file: interface.file_path.clone(),
                line: interface.source_line,
                reason: format!(
                    "Subcircuit {} is defined again; the definition at line {} is kept.",
                    interface.name,
                    existing
                        .source_line
                        .map_or_else(|| "unknown".to_owned(), |line| line.to_string())
                ),
            });
            continue;
        }
        read.insert(folded, key.clone());
        library.subcircuits.insert(key, interface);
    }
}

/// Whether the sources a parse read set a parameter: a file of a foundry's
/// switches and corner values, which the files of its cards read, is a
/// library a run reads for its parameters alone.
fn sets_parameters(result: &rspice_core_netlist::library::LibParseResult) -> bool {
    result.resolved_sources.iter().any(|source| {
        source.content.lines().any(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|word| word.eq_ignore_ascii_case(".param"))
        })
    })
}

/// Recognize HDL imports through the parser's captured resolution edges.
/// A suffix or an unrelated uploaded HDL file is not a library declaration.
fn has_authenticated_veriloga_sources(
    result: &rspice_core_netlist::library::LibParseResult,
) -> Result<bool, String> {
    for source in &result.resolved_sources {
        let projected = rspice_core_netlist::library::adapt_spectre_model_library(
            &source.path,
            &source.content,
        )
        .map_err(|error| {
            format!(
                "{}:{}: {}",
                display_source_path(&source.path),
                error.line,
                error.message
            )
        })?;
        for line in projected.lines() {
            let Some(include) = rspice_core_netlist::netlist::parse_veriloga_source_directive(line)
            else {
                continue;
            };
            let requested = rspice_core_netlist::netlist::normalize_source_path_literal(
                &include.file_path.to_string_lossy(),
            )
            .map_err(|error| error.to_string())?;
            if result.resolved_dependencies.iter().any(|edge| {
                edge.owner == source.path
                    && rspice_core_netlist::netlist::normalize_source_path_literal(
                        &edge.requested_path,
                    )
                    .is_ok_and(|path| path == requested)
                    && result
                        .resolved_sources
                        .iter()
                        .any(|target| target.path == edge.target)
            }) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use crate::{DeviceModel, ModelLevel};
    use std::path::Path;

    fn level_of(card: &str) -> (ModelLevel, Option<std::borrow::Cow<'static, str>>) {
        let parsed = rspice_core_netlist::library::LibParser::new("/").parse_string(card);
        let model =
            DeviceModel::from_parsed(&parsed.top_level_models[0], Path::new("/m.lib"), None);
        (model.level, model.level_label())
    }

    /// A PSpice LEVEL=7 card, one that names VERSION or a BSIM3 parameter,
    /// reads as BSIM3, the model the engine runs it as; a LEVEL=7 card that
    /// names neither, which the engine refuses, reads as its level.
    #[test]
    fn a_pspice_level7_card_reads_as_bsim3() {
        let (level, _) = level_of(".model FET nmos level=7 version=3.2 vth0=1.8 tox=5e-8\n");
        assert_eq!(level, ModelLevel::Bsim3v3);
        let (level, _) = level_of(".model FET pmos (LEVEL=7 PDIBLC1=0.39 U0=200)\n");
        assert_eq!(level, ModelLevel::Bsim3v3);
        let (level, label) = level_of(".model FET nmos level=7 vto=1 kp=2e-5 acm=2\n");
        assert_eq!(level, ModelLevel::Unknown);
        assert_eq!(label.as_deref(), Some("Level 7"));
    }
}
