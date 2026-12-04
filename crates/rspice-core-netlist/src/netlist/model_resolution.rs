//! Builder-accurate existence checking for device model references.
//!
//! The circuit builder rejects a device whose model name resolves to nothing
//! at bind time — the "references unknown model" family of diagnostics. An
//! editor wants that answer before a run, and the deck text cannot give it:
//! the text also holds elements inside subcircuits nobody instantiates.
//!
//! This module asks the builder's question against the builder's inputs: the
//! flattened instantiated topology, and the top-level `.MODEL` cards plus the
//! scoped cards flattening mints. Existence is the whole question here —
//! whether a card's type suits the element that names it stays the builder's
//! job, because only the builder knows what it is about to construct.
//!
//! The per-family fallbacks live in [`FamilyRule`].

use std::collections::HashSet;

use super::{ElementKind, FlattenedNetlist, ModelDef, Netlist, flatten_netlist_with_models};
use crate::builtin_lib::GenericDeviceFamily;

/// One instantiated device whose model name the builder would reject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedDeviceModelReference {
    /// Flattened instance name, e.g. `x1.m2`.
    pub element: String,
    /// Device family, spelled as the builder's own diagnostic spells it.
    pub device_kind: &'static str,
    /// Model name as the card writes it.
    pub model: String,
}

/// Builder-accurate model-existence check over the instantiated topology only.
///
/// Resolution per family, mirroring the bind-time sites one for one:
///
/// | Family | `.MODEL` card | Additional acceptance |
/// | --- | --- | --- |
/// | Resistor, Capacitor, Inductor | required | none |
/// | Jiles-Atherton inductor | required | none |
/// | Diode | required | the generic `D` card |
/// | BJT | required | the generic `NPN`/`PNP` cards |
/// | MOSFET | required, or a `<name>.<bin>` bin family | the generic `NMOS`/`PMOS`/`NVDMOS`/`PVDMOS`/`NMOS_SOI`/`PMOS_SOI` cards |
/// | JFET | required | the generic `NJF`/`PJF` cards |
/// | MESFET | required | the generic `NMF`/`PMF` cards, or bare `NHFET`/`PHFET` |
/// | Xyce memristor | required | none |
/// | Switches (`S`/`W`/generic) | required | none |
/// | Transmission line | required only when the card carries no `Z0` | none |
/// | Coupling | required | none |
/// | XSPICE code model | required | built-in code-model names |
///
/// A Verilog-A module named by a `.VERILOGA` directive resolves for every
/// family.
///
/// The check is deliberately one-sided: it never reports a name the builder
/// accepts, and where the builder rejects a resolvable-looking name for a
/// reason other than existence — an uncovered bin, an incompatible card type —
/// it stays silent and leaves the diagnostic to the builder.
///
/// The one exception is `veriloga-builtins-base`, which lets a resistor,
/// diode, BJT or MOSFET name a generated Verilog-A model type directly and
/// bind with no card at all. That alias table lives in `engine::builder`,
/// twelve architectural layers above this one, so it cannot be consulted from
/// here; under that feature the check can report a card-free generated type
/// name the builder would have accepted.
pub fn unresolved_device_model_references(
    netlist: &Netlist,
) -> Result<Vec<UnresolvedDeviceModelReference>, String> {
    let flattened = flatten_netlist_with_models(netlist)
        .map_err(|error| format!("subcircuit flattening failed: {error}"))?;
    Ok(unresolved_flattened_device_model_references(
        netlist, &flattened,
    ))
}

/// [`unresolved_device_model_references`] over `flattened`, a flattening of
/// `netlist` the caller has already made, so a caller that needs the
/// flattening for other checks too makes it once.
pub fn unresolved_flattened_device_model_references(
    netlist: &Netlist,
    flattened: &FlattenedNetlist,
) -> Vec<UnresolvedDeviceModelReference> {
    let declared = DeclaredModels::collect(netlist, &flattened.scoped_models);

    let mut unresolved = Vec::new();
    for element in &flattened.elements {
        let Some((rule, model)) = model_reference(&element.kind) else {
            continue;
        };
        if declared.resolves(rule, model) {
            continue;
        }
        unresolved.push(UnresolvedDeviceModelReference {
            element: element.name.clone(),
            device_kind: rule.kind,
            model: model.to_string(),
        });
    }
    unresolved
}

/// What the builder consults when no `.MODEL` card carries the name.
#[derive(Clone, Copy)]
enum ModelFallback {
    /// A card is the only resolution.
    CardOnly,
    /// The generic cards of these families, whose names run the standard
    /// SPICE defaults, and further type names the builder accepts with no
    /// card.
    Generic {
        families: &'static [GenericDeviceFamily],
        bare: &'static [&'static str],
    },
    /// XSPICE code models compiled into this build.
    CodeModel,
}

const DIODE_FALLBACK: ModelFallback = ModelFallback::Generic {
    families: &[GenericDeviceFamily::Diode],
    bare: &[],
};

const BJT_FALLBACK: ModelFallback = ModelFallback::Generic {
    families: &[GenericDeviceFamily::NpnBjt, GenericDeviceFamily::PnpBjt],
    bare: &[],
};

/// A vertical power card is reached by the same `M` element as an ordinary
/// bulk card, so both share one fallback; no bare `VDMOS` type is accepted,
/// because it would say nothing about polarity.
const MOS_FALLBACK: ModelFallback = ModelFallback::Generic {
    families: &[
        GenericDeviceFamily::Nmos,
        GenericDeviceFamily::Pmos,
        GenericDeviceFamily::NVdmos,
        GenericDeviceFamily::PVdmos,
        GenericDeviceFamily::NmosSoi,
        GenericDeviceFamily::PmosSoi,
    ],
    bare: &[],
};

const JFET_FALLBACK: ModelFallback = ModelFallback::Generic {
    families: &[GenericDeviceFamily::Njfet, GenericDeviceFamily::Pjfet],
    bare: &[],
};

const MESFET_FALLBACK: ModelFallback = ModelFallback::Generic {
    families: &[GenericDeviceFamily::Nmesfet, GenericDeviceFamily::Pmesfet],
    bare: &["NHFET", "PHFET"],
};

/// How one element family resolves a model name at bind time.
#[derive(Clone, Copy)]
struct FamilyRule {
    kind: &'static str,
    fallback: ModelFallback,
    /// MOSFET names may address a bin family whose cards are `<name>.<bin>`.
    bin_family: bool,
}

const fn card_only(kind: &'static str) -> FamilyRule {
    FamilyRule {
        kind,
        fallback: ModelFallback::CardOnly,
        bin_family: false,
    }
}

const fn with_fallback(kind: &'static str, fallback: ModelFallback) -> FamilyRule {
    FamilyRule {
        kind,
        fallback,
        bin_family: false,
    }
}

/// The model name one element references, with the rule that resolves it.
///
/// A transmission line names a model optionally and only needs it when the
/// card carries no `Z0`, so an inline `T` line with a stray model name is not
/// a bind-time failure and is not reported here.
fn model_reference(kind: &ElementKind) -> Option<(FamilyRule, &str)> {
    match kind {
        ElementKind::Resistor {
            model: Some(model), ..
        } => Some((card_only("Resistor"), model)),
        ElementKind::Capacitor {
            model: Some(model), ..
        } => Some((card_only("Capacitor"), model)),
        ElementKind::Inductor {
            model: Some(model), ..
        } => Some((card_only("Inductor"), model)),
        ElementKind::JilesAthertonInductor { model, .. } => {
            Some((card_only("Jiles-Atherton inductor"), model))
        }
        ElementKind::Diode { model, .. } => {
            Some((with_fallback("Diode", DIODE_FALLBACK), model.as_str()))
        }
        ElementKind::Bjt { model, .. } => {
            Some((with_fallback("BJT", BJT_FALLBACK), model.as_str()))
        }
        ElementKind::Mosfet { model, .. } => Some((
            FamilyRule {
                kind: "MOSFET",
                fallback: MOS_FALLBACK,
                bin_family: true,
            },
            model.as_str(),
        )),
        ElementKind::Jfet { model, .. } => {
            Some((with_fallback("JFET", JFET_FALLBACK), model.as_str()))
        }
        ElementKind::Mesfet { model, .. } => {
            Some((with_fallback("MESFET", MESFET_FALLBACK), model.as_str()))
        }
        ElementKind::XyceMemristor { model, .. } => Some((card_only("Xyce memristor"), model)),
        ElementKind::VSwitch { model, .. } => Some((card_only("Voltage-controlled switch"), model)),
        ElementKind::ISwitch { model, .. } => Some((card_only("Current-controlled switch"), model)),
        ElementKind::GenericSwitch { model, .. } => Some((card_only("Generic switch"), model)),
        ElementKind::TransmissionLine {
            z0: None,
            model: Some(model),
            ..
        } => Some((card_only("Transmission line"), model)),
        ElementKind::Coupling {
            model: Some(model), ..
        } => Some((card_only("Nonlinear magnetic coupling"), model)),
        ElementKind::Xspice { model, .. } => Some((
            with_fallback("XSPICE code model", ModelFallback::CodeModel),
            model.as_str(),
        )),
        _ => None,
    }
}

/// The model names one build sees: top-level cards, the scoped cards
/// flattening minted, and the Verilog-A modules the deck pulled in.
struct DeclaredModels {
    names: HashSet<String>,
    /// Prefixes addressable as a MOSFET bin family, from every `<family>.<bin>`
    /// card name.
    bin_families: HashSet<String>,
}

impl DeclaredModels {
    fn collect(netlist: &Netlist, scoped_models: &[ModelDef]) -> Self {
        let mut names = HashSet::new();
        let mut bin_families = HashSet::new();
        for model in netlist.models.iter().chain(scoped_models) {
            let name = model.name.to_ascii_uppercase();
            collect_bin_families(&name, &mut bin_families);
            names.insert(name);
        }
        for include in &netlist.veriloga_includes {
            names.extend(include.declared_model_names().map(str::to_ascii_uppercase));
        }
        Self {
            names,
            bin_families,
        }
    }

    fn resolves(&self, rule: FamilyRule, model: &str) -> bool {
        let name = model.to_ascii_uppercase();
        if self.names.contains(&name) {
            return true;
        }
        if rule.bin_family && self.bin_families.contains(&name) {
            return true;
        }
        match rule.fallback {
            ModelFallback::CardOnly => false,
            ModelFallback::Generic { families, bare } => {
                GenericDeviceFamily::named(&name).is_some_and(|family| families.contains(&family))
                    || bare.contains(&name.as_str())
            }
            ModelFallback::CodeModel => crate::codemodels::is_builtin_model_name(model),
        }
    }
}

/// Record every prefix of an uppercased card name that a MOSFET may address as
/// a bin family: `nch.1.2` is reachable as `NCH` and as `NCH.1`. A trailing
/// dot names no bin, so it contributes nothing.
fn collect_bin_families(card_name: &str, families: &mut HashSet<String>) {
    let mut cut = 0;
    while let Some(offset) = card_name[cut..].find('.') {
        let end = cut + offset;
        if end > 0 && end + 1 < card_name.len() {
            families.insert(card_name[..end].to_string());
        }
        cut = end + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::{UnresolvedDeviceModelReference, unresolved_device_model_references};
    use crate::netlist::Netlist;

    fn unresolved(deck: &str) -> Vec<UnresolvedDeviceModelReference> {
        let netlist = Netlist::parse(deck).expect("deck parses");
        unresolved_device_model_references(&netlist).expect("topology flattens")
    }

    fn flagged_models(deck: &str) -> Vec<String> {
        unresolved(deck)
            .into_iter()
            .map(|reference| reference.model)
            .collect()
    }

    #[test]
    fn declared_model_card_resolves() {
        let deck = "model resolution\n\
            M1 d g s b nch W=1u L=1u\n\
            .model nch nmos\n\
            .end\n";

        assert_eq!(unresolved(deck), Vec::new());
    }

    #[test]
    fn unknown_model_on_an_instantiated_device_is_flagged() {
        let deck = "model resolution\n\
            .subckt cell d g s b\n\
            M2 d g s b missing_n W=1u L=1u\n\
            .ends\n\
            X1 d g s b cell\n\
            .end\n";

        let unresolved = unresolved(deck);
        assert_eq!(unresolved.len(), 1, "{unresolved:?}");
        assert!(
            unresolved[0].element.eq_ignore_ascii_case("x1.m2"),
            "{:?}",
            unresolved[0].element
        );
        assert_eq!(unresolved[0].device_kind, "MOSFET");
        assert!(
            unresolved[0].model.eq_ignore_ascii_case("missing_n"),
            "{:?}",
            unresolved[0].model
        );
    }

    /// Every generic type name resolves with no card, for its own family:
    /// the builder runs it on the standard SPICE defaults.
    #[test]
    fn generic_type_names_resolve_without_a_card() {
        let deck = "model resolution\n\
            D1 a 0 d\n\
            Q1 c b e npn\n\
            Q2 c b e PNP\n\
            M1 d g s b NMOS W=1u L=1u\n\
            M2 d g s b PMOS W=1u L=1u\n\
            M3 d g s b NVDMOS\n\
            M4 d g s PVDMOS\n\
            M5 d g s e p NMOS_SOI\n\
            J1 jd jg js NJF\n\
            J2 jd jg js PJF\n\
            Z1 zd zg zs NMF\n\
            Z2 zd zg zs PMF\n\
            Z3 zd zg zs NHFET\n\
            .end\n";
        assert_eq!(unresolved(deck), Vec::new());
    }

    /// The generic names are per-family fallbacks, not one untyped pool: a
    /// diode naming `NPN` names nothing a diode can bind.
    #[test]
    fn generic_names_resolve_only_for_their_own_family() {
        let crossed = "model resolution\n\
            D2 a 0 NPN\n\
            Q2 c b e D\n\
            M2 d g s b NJF W=1u L=1u\n\
            J2 jd jg js NMOS\n\
            Z2 zd zg zs NJF\n\
            .end\n";
        let flagged = flagged_models(crossed);
        assert_eq!(flagged.len(), 5, "{flagged:?}");
    }

    /// A name that is no generic type is still refused: the fallback must not
    /// turn every unknown name into a silent generic device. A bare `VDMOS`
    /// says nothing about polarity, and the retired built-in part names are
    /// ordinary unknown names.
    #[test]
    fn unknown_names_stay_refused() {
        let deck = "model resolution\n\
            Z1 zd zg zs missing_z\n\
            M1 d g s b missing_m\n\
            M2 d g s b VDMOS\n\
            D1 a 0 RSPICE_ZENER\n\
            Q1 c b e RSPICE_NPN\n\
            .end\n";
        let flagged = flagged_models(deck);
        assert_eq!(flagged.len(), 5, "{flagged:?}");
    }

    /// A deck's own card of a generic name is what the name means there.
    #[test]
    fn a_deck_card_of_a_generic_name_resolves_as_any_card_does() {
        let deck = "model resolution\n\
            Q1 c b e NPN\n\
            .model NPN NPN (BF=200)\n\
            .end\n";
        assert_eq!(unresolved(deck), Vec::new());
    }

    #[test]
    fn uninstantiated_subcircuit_bodies_are_not_checked() {
        let deck = "model resolution\n\
            .subckt unused a k\n\
            D1 a k missing_d\n\
            .ends\n\
            R1 a 0 1k\n\
            .end\n";

        assert_eq!(unresolved(deck), Vec::new());
    }

    #[test]
    fn scoped_model_minted_by_parameterized_expansion_resolves() {
        let deck = "model resolution\n\
            .subckt cell a k scale=1\n\
            D1 a k dmod\n\
            .model dmod d (is='1e-14*scale')\n\
            .ends\n\
            X1 in 0 cell scale=2\n\
            V1 in 0 1\n\
            .end\n";

        assert_eq!(unresolved(deck), Vec::new());
    }

    #[test]
    fn model_names_match_case_insensitively() {
        let deck = "model resolution\n\
            D1 a 0 DMOD\n\
            Q1 c b e npn\n\
            M1 d g s b nmos W=1u L=1u\n\
            .model dmod d\n\
            .end\n";

        assert_eq!(unresolved(deck), Vec::new());
    }
}
