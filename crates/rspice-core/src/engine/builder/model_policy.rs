//! Model-policy and native-device selection helpers for circuit construction.

use super::version_metadata::parse_dotted_version_metadata;
use super::*;
use crate::netlist::name_without_branches;

/// Construct a Jiles-Atherton (magnetic-core) inductor instance and add it,
/// together with its linear runtime companion, to the circuit.
pub(super) fn add_jiles_atherton_inductor_element(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &crate::netlist::Element,
    value: f64,
    model: &str,
    initial_current: Option<f64>,
) -> Result<(), SimulationError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Jiles-Atherton inductor '{}' has invalid inductance value {}",
            element.name, value
        )));
    }

    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    let branch = circuit.allocate_branch_named(&element.name);

    let model_def = find_model_def(netlist, model).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Jiles-Atherton inductor '{}' references unknown model '{}'",
            element.name, model
        ))
    })?;
    ensure_model_type(
        "Jiles-Atherton inductor",
        &element.name,
        model,
        model_def,
        &["CORE", "JA", "JILES", "JILESATHERTON"],
    )?;

    let mut params = resolve_jiles_atherton_model_params(model_def, value)?;
    let copies = match &element.kind {
        crate::netlist::ElementKind::Inductor {
            instance_params, ..
        } => instance_param(instance_params, &["M", "MULT"]).unwrap_or(1.0),
        _ => 1.0,
    };
    // Infer turns from one winding first. The branch carries total current,
    // including its IC. With path length M*l, H = N*(I/M)/l follows one
    // core's hysteresis and the differential inductance is L(H)/M.
    params.length *= copies;
    if !params.length.is_finite() || params.length <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Jiles-Atherton inductor '{}' has invalid multiplicity M={copies} (effective path length must be finite and > 0)",
            element.name
        )));
    }
    let mut ja = crate::device::passive::JilesAthertonInductor::new(element.name.clone(), np, nn)
        .with_params(params);
    if let Some(ic) = initial_current {
        ja.set_initial_current(ic);
    }

    let effective_l = ja.effective_inductance();
    let runtime_l = if effective_l.is_finite() && effective_l > 0.0 {
        effective_l
    } else if copies != 1.0 {
        return Err(SimulationError::Circuit(format!(
            "Jiles-Atherton inductor '{}' has unrepresentable inductance at M={copies}",
            element.name
        )));
    } else {
        value
    };

    if let Some(ic) = initial_current {
        circuit
            .inductors
            .add_with_ic(element.name.clone(), np, nn, branch, runtime_l, ic);
    } else {
        circuit
            .inductors
            .add(element.name.clone(), np, nn, branch, runtime_l);
    }

    let inductor_index = circuit.inductors.len().saturating_sub(1);
    circuit.add_jiles_atherton_inductor(inductor_index, branch, ja);

    Ok(())
}

/// Construct a single-winding Xyce `K ... Core(...)` device.  The winding
/// value is the physical turn count (not an inductance), and the K-card name
/// is retained for the `YMIN!KNAME_{M,H,B}` operating-point namespace.
pub(super) fn add_xyce_core_inductor_element(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &crate::netlist::Element,
    winding_turns: f64,
    model: &str,
    core_output_name: String,
    initial_current: Option<f64>,
) -> Result<(), SimulationError> {
    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    let branch = circuit.allocate_branch_named(&element.name);
    let model_def = find_model_def(netlist, model).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Xyce Core winding '{}' references unknown model '{}'",
            element.name, model
        ))
    })?;
    ensure_model_type(
        "Xyce nonlinear magnetic core",
        &element.name,
        model,
        model_def,
        &["CORE"],
    )?;

    let params = resolve_xyce_core_model_params(model_def, winding_turns)?;
    let core_bh_si_units =
        model_param(&model_def.params, &["BHSIUNITS"]).is_some_and(|value| value != 0.0);
    let core = crate::device::passive::JilesAthertonInductor::new(element.name.clone(), np, nn)
        .with_params(params);
    let effective_initial_current =
        initial_current.filter(|value| value.is_finite() && *value != 0.0);

    // MutIndNonLin's Q vector is the authored vacuum inductance.  The
    // constitutive `mid` factor belongs only to F and its Jacobian; using the
    // nonlinear effective value as the ordinary MNA companion coefficient
    // would make the Core cancellation state-dependent and double-count Q.
    let runtime_l = core.nominal_inductance();
    if !runtime_l.is_finite() || runtime_l <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Xyce Core winding '{}' produced invalid initial inductance {}",
            element.name, runtime_l
        )));
    }
    // MutIndNonLin2 does not honor instance IC values.  LEVEL=1 fixes only
    // the public branch current at transient start; its hidden M/R state is
    // still initialized by the device equations.
    if !core.is_xyce_core_level2() {
        if let Some(ic) = effective_initial_current {
            circuit
                .inductors
                .add_with_ic(element.name.clone(), np, nn, branch, runtime_l, ic);
        } else {
            circuit
                .inductors
                .add(element.name.clone(), np, nn, branch, runtime_l);
        }
    } else {
        circuit
            .inductors
            .add(element.name.clone(), np, nn, branch, runtime_l);
    }
    let inductor_index = circuit.inductors.len().saturating_sub(1);
    circuit.add_xyce_core_inductor(
        inductor_index,
        branch,
        core,
        core_output_name,
        core_bh_si_units,
    );
    Ok(())
}

/// Add one winding branch belonging to a shared multi-winding Xyce Core.
/// The branch remains in the ordinary inductor SoA so its MNA KCL row and
/// initial-current history are available to the group DAE; the nonlinear
/// constitutive device itself is registered once, after all windings exist.
pub(super) fn add_xyce_core_winding_element(
    circuit: &mut CircuitData,
    netlist: &Netlist,
    element: &crate::netlist::Element,
    winding_turns: f64,
    model: &str,
    initial_current: Option<f64>,
) -> Result<(), SimulationError> {
    if !winding_turns.is_finite() || winding_turns <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Xyce Core winding '{}' has invalid turns {}",
            element.name, winding_turns
        )));
    }
    let model_def = find_model_def(netlist, model).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Xyce Core winding '{}' references unknown model '{}'",
            element.name, model
        ))
    })?;
    ensure_model_type(
        "Xyce nonlinear magnetic core",
        &element.name,
        model,
        model_def,
        &["CORE"],
    )?;
    let params = resolve_xyce_core_model_params(model_def, winding_turns)?;
    let core = crate::device::passive::JilesAthertonInductor::new(element.name.clone(), 0, 0)
        .with_params(params);
    let effective_initial_current =
        initial_current.filter(|value| value.is_finite() && *value != 0.0);
    let runtime_l = core.nominal_inductance();
    if !runtime_l.is_finite() || runtime_l <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Xyce Core winding '{}' produced invalid vacuum inductance {}",
            element.name, runtime_l
        )));
    }

    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    let branch = circuit.allocate_branch_named(&element.name);
    if !core.is_xyce_core_level2() {
        if let Some(ic) = effective_initial_current {
            circuit
                .inductors
                .add_with_ic(element.name.clone(), np, nn, branch, runtime_l, ic);
        } else {
            circuit
                .inductors
                .add(element.name.clone(), np, nn, branch, runtime_l);
        }
    } else {
        circuit
            .inductors
            .add(element.name.clone(), np, nn, branch, runtime_l);
    }
    Ok(())
}

/// `true` when a model card's type names a magnetic-core (Jiles-Atherton)
/// model rather than a linear inductor card.
pub(super) fn is_magnetic_core_model_type(model_type: &str) -> bool {
    model_type.eq_ignore_ascii_case("CORE")
        || model_type.eq_ignore_ascii_case("JA")
        || model_type.eq_ignore_ascii_case("JILES")
        || model_type.eq_ignore_ascii_case("JILESATHERTON")
}

/// MOS model levels with a native bulk-MOSFET implementation: Berkeley
/// MOS1/MOS2/MOS3/MOS6 (1/2/3/6), ngspice MOS9 (9), and the legacy BSIM1/BSIM2
/// ports (4/5). Levels 8/49 plus Xyce-selected level 9 (BSIM3v3.3), 14/54
/// (BSIM4 v4.8) and 55-57 (BSIM3-SOI) are routed to dedicated devices before
/// this check applies.
pub(super) fn native_bulk_mos_level(level: i32) -> bool {
    matches!(level, 1 | 2 | 3 | 4 | 5 | 6 | 9)
}

/// The MOS levels that run on a native evaluator under `spice_dialect`, as a
/// refusal lists them. The Best dialect runs LEVEL 5 and 55 on EKV 2.6
/// ([`selects_ekv26`]), not on the native BSIM2 and BSIM3-SOI FD that the
/// ngspice and Xyce dialects give them.
pub(super) fn native_mos_levels(spice_dialect: SpiceDialect) -> &'static str {
    match spice_dialect {
        SpiceDialect::BestAvailable => {
            "1, 2, 3 and 6 (Berkeley MOS1, MOS2, MOS3 and MOS6), 4 (BSIM1), 7 (PSpice's \
             BSIM3, run as BSIM3v3.3), 9 (MOS9, or BSIM3v3.3 for a Xyce-style card), 8 and 49 \
             (BSIM3v3.3), 14 and 54 (BSIM4 v4.8), 10, 56 and 57 (BSIM-SOI) and 18 (VDMOS)"
        }
        SpiceDialect::Ngspice | SpiceDialect::Xyce => {
            "1, 2, 3 and 6 (Berkeley MOS1, MOS2, MOS3 and MOS6), 4 and 5 (BSIM1 and BSIM2), \
             9 (MOS9, or BSIM3v3.3 for a Xyce-style card), 8 and 49 (BSIM3v3.3), 14 and 54 \
             (BSIM4 v4.8), 10, 55, 56 and 57 (BSIM-SOI) and 18 (VDMOS)"
        }
    }
}

pub(super) fn has_any_model_param(
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
    names: &[&str],
) -> bool {
    names.iter().any(|name| {
        params.keys().any(|param| param.eq_ignore_ascii_case(name))
            || expr_params
                .iter()
                .any(|(param, _)| param.eq_ignore_ascii_case(name))
            || string_params
                .iter()
                .any(|(param, _)| param.eq_ignore_ascii_case(name))
    })
}

// These are dispatch signatures, not complete model parameter inventories.
// BestAvailable chooses Xyce-style BSIM3 LEVEL=9 only for a decisive BSIM3
// surface, while ngspice-shaped LEVEL=9 remains MOS9.
pub(super) use rspice_core_base::bsim3_signature::{
    BSIM3_STRONG_SIGNATURE_PARAMS as LEVEL9_BSIM3_STRONG_SIGNATURE_PARAMS,
    BSIM3_VERSION_PARAM as LEVEL9_BSIM3_VERSION_PARAM,
};
pub(super) const LEVEL9_MOS9_SIGNATURE_PARAMS: &[&str] = &[
    "VTO", "VT0", "VTH0", "KP", "U0", "UO", "GAMMA", "PHI", "ETA", "THETA", "KAPPA", "DELTA",
    "NFS", "VMAX", "XJ", "TOX", "LD", "XL", "XW", "WD", "RD", "RS", "RSH", "CBD", "CBS", "CJ",
    "MJ", "CJSW", "MJSW", "PB", "FC", "CGSO", "CGDO", "CGBO", "IS", "JS", "TPG",
];

pub(super) fn level9_selects_bsim3(
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
    dialect: SpiceDialect,
) -> bool {
    match dialect {
        SpiceDialect::Xyce => true,
        SpiceDialect::Ngspice => false,
        SpiceDialect::BestAvailable => {
            let has_strong_bsim3_signature = has_any_model_param(
                params,
                expr_params,
                string_params,
                LEVEL9_BSIM3_STRONG_SIGNATURE_PARAMS,
            );
            let has_bsim3_version = has_any_model_param(
                params,
                expr_params,
                string_params,
                LEVEL9_BSIM3_VERSION_PARAM,
            );
            let has_mos9_signature = has_any_model_param(
                params,
                expr_params,
                string_params,
                LEVEL9_MOS9_SIGNATURE_PARAMS,
            );
            has_strong_bsim3_signature || (has_bsim3_version && !has_mos9_signature)
        }
    }
}

/// Whether a LEVEL=7 card is PSpice's BSIM3, by the rule the model catalog
/// names its family with: `rspice_core_base::bsim3_signature`.
pub(super) fn level7_selects_pspice_bsim3(
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> bool {
    rspice_core_base::bsim3_signature::level7_names_pspice_bsim3(
        params
            .keys()
            .map(String::as_str)
            .chain(expr_params.iter().map(|(name, _)| name.as_str()))
            .chain(string_params.iter().map(|(name, _)| name.as_str())),
    )
}

/// The refusal for a LEVEL=7 card the deck's dialect does not run.
pub(super) fn level7_refusal(
    element_name: &str,
    model_name: &str,
    spice_dialect: SpiceDialect,
) -> SimulationError {
    let why = match spice_dialect {
        SpiceDialect::BestAvailable => {
            return SimulationError::Circuit(format!(
                "MOSFET '{element_name}': model '{model_name}' is a LEVEL=7 card that names no \
                 BSIM3 parameter, so it is not run. RSpice runs LEVEL=7 as PSpice's BSIM3, \
                 version 3.3, when the card names VERSION or another BSIM3 parameter; HSPICE \
                 gives LEVEL=7 to a different model, which RSpice does not have."
            ));
        }
        SpiceDialect::Ngspice => {
            "ngspice has no LEVEL=7 model, and its PSpice compatibility mode runs such a card as \
             BSIM3 version 3.2.4, which RSpice does not have, so ngspice compatibility does not \
             run it"
        }
        SpiceDialect::Xyce => "Xyce has no LEVEL=7 model, so Xyce compatibility does not run it",
    };
    SimulationError::Circuit(format!(
        "MOSFET '{element_name}': model '{model_name}' is a LEVEL=7 card. {why}. LEVEL=7 is \
         PSpice's number for BSIM3, and the RSpice setting runs the card as BSIM3 version 3.3, \
         as QSPICE does."
    ))
}

/// Say once per model card that a PSpice BSIM3 card asking for an earlier
/// BSIM3 version runs as version 3.3, as QSPICE runs it.
pub(super) fn note_pspice_bsim3_version(model_name: &str, requested: &str) {
    let model_name = name_without_branches(model_name);
    let line = format!(
        "Model '{model_name}' asks for BSIM3 version {requested}. RSpice runs it as BSIM3 version \
         3.3, as QSPICE does for a PSpice LEVEL=7 card."
    );
    if crate::log_scope::first_saying(&line) {
        log::warn!("{line}");
    }
}

/// The refusal for a LEVEL=8 or 49 card that asks for a BSIM3 version before
/// 3.3. ngspice runs those on separate BSIM3v3.1 and v3.2 ports with other
/// equations, which RSpice does not carry.
pub(super) fn bsim3_version_refusal(
    element_name: &str,
    model_name: &str,
    level: i32,
    requested: &str,
) -> SimulationError {
    SimulationError::Circuit(format!(
        "MOSFET '{element_name}': model '{model_name}' is a BSIM3 card (LEVEL={level}) that asks \
         for version {requested}. RSpice has BSIM3 version 3.3, not {requested}, and the two give \
         different currents, so the card is not run. To run it as version 3.3, set VERSION=3.3 \
         on the card."
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Bsim3VersionFamily {
    LegacyV31Metadata(String),
    V32(String),
    V33OrLater,
    UnsupportedPre33(String),
}

impl Bsim3VersionFamily {
    /// The version the card asks for, when it is earlier than 3.3.
    pub(super) fn before_33(&self) -> Option<&str> {
        match self {
            Self::LegacyV31Metadata(version)
            | Self::V32(version)
            | Self::UnsupportedPre33(version) => Some(version),
            Self::V33OrLater => None,
        }
    }
}

/// The BSIM3 version family a card's VERSION names, if it names one.
pub(super) fn bsim3_version_family(
    params: &HashMap<String, f64>,
    string_params: &[(String, String)],
) -> Option<Bsim3VersionFamily> {
    if let Some(version) = params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("VERSION"))
        .map(|(_, value)| *value)
    {
        let requested = if version.fract() == 0.0 {
            format!("{version:.1}")
        } else {
            format!("{version}")
        };
        return Some(if approx_any(version, &[3.2, 3.22, 3.23, 3.24]) {
            Bsim3VersionFamily::V32(requested)
        } else if approx_any(version, &[3.1]) {
            Bsim3VersionFamily::LegacyV31Metadata(requested)
        } else if version < 3.3 {
            Bsim3VersionFamily::UnsupportedPre33(requested)
        } else {
            Bsim3VersionFamily::V33OrLater
        });
    }

    let version = string_params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("VERSION"))
        .map(|(_, value)| value.trim());
    version.map(|value| {
        let normalized = value.trim_matches('"').trim_matches('\'').trim();
        if matches!(
            normalized,
            "3.2" | "3.20" | "3.2.0" | "3.22" | "3.2.2" | "3.23" | "3.2.3" | "3.24" | "3.2.4"
        ) {
            Bsim3VersionFamily::V32(normalized.to_string())
        } else if matches!(normalized, "3.1" | "3.10" | "3.1.0") {
            Bsim3VersionFamily::LegacyV31Metadata(normalized.to_string())
        } else if normalized.parse::<f64>().is_ok_and(|version| version < 3.3) {
            Bsim3VersionFamily::UnsupportedPre33(normalized.to_string())
        } else {
            Bsim3VersionFamily::V33OrLater
        }
    })
}

pub(super) fn approx_any(value: f64, candidates: &[f64]) -> bool {
    candidates
        .iter()
        .any(|candidate| (value - candidate).abs() <= 1.0e-12)
}

pub(super) fn known_advanced_mos_level_without_native(level: i32) -> bool {
    matches!(
        level,
        58 | 61
            | 62
            | 68
            | 70
            | 73
            | 77
            | 102
            | 103
            | 104
            | 107
            | 108
            | 109
            | 110
            | 111
            | 301
            | 1000
            | 1031
            | 2000
            | 2001
            | 2002
            | 70450
            | 70470
            | 10240
    )
}

/// Whether a MOS card's LEVEL selects EKV 2.6 under the deck's dialect.
///
/// Xyce numbers EKV 2.6 260, and every dialect reads 260 so. LTspice runs
/// LEVEL=12, 44 and 55 cards on EKV 2.6 and QSPICE LEVEL=5, 12 and 55, and
/// the Best dialect takes those numbers too. ngspice keeps 5 for BSIM2 and 55
/// for BSIM3-SOI FD and gives 12 and 44 no meaning, and Xyce gives 5, 12, 44
/// and 55 none, so those dialects read them as before.
pub(super) fn selects_ekv26(spice_dialect: SpiceDialect, level: i32) -> bool {
    level == 260
        || (spice_dialect == SpiceDialect::BestAvailable && matches!(level, 5 | 12 | 44 | 55))
}

/// Whether a MOS card is B4SOI, BSIM-SOI 4.x, under the deck's dialect.
///
/// ngspice registers B4SOI at LEVEL=10 and LEVEL=58 (inpdomod.c:347-348).
/// Xyce registers its BSIM3-SOI 3.2 at LEVEL=10 (N_DEV_MOSFET_B3SOI.C:19144)
/// and nothing at 58. The default dialect takes 58, which has no other
/// reading, as B4SOI, and decides LEVEL=10 by the card's VERSION: 4.x is
/// B4SOI, while 2.x/3.x or no VERSION at all (as Xyce's BSIMSOI3 cards are
/// written) stays on the native BSIM3-SOI family.
pub(super) fn selects_b4soi(spice_dialect: SpiceDialect, level: i32, version: Option<f64>) -> bool {
    match (spice_dialect, level) {
        (SpiceDialect::Ngspice, 10 | 58) | (SpiceDialect::BestAvailable, 58) => true,
        (SpiceDialect::BestAvailable, 10) => {
            version.is_some_and(|version| (4.0..5.0).contains(&version))
        }
        _ => false,
    }
}

/// A card's VERSION metadata, numeric or dotted (`4.6.1`).
pub(super) fn card_version_metadata(
    params: Option<&HashMap<String, f64>>,
    string_params: &[(String, String)],
) -> Option<f64> {
    params
        .and_then(|params| params.get("VERSION").copied())
        .or_else(|| {
            string_params
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("VERSION"))
                .and_then(|(_, value)| parse_dotted_version_metadata(value))
        })
}

/// Refuse a B4SOI card in a build without the generated BSIM-SOI builtin.
///
/// The native BSIM3-SOI family is an older, different model: on the CMC
/// BSIM-SOI 4.4 QA card its drain current is 9x low, so running a B4SOI card
/// on it would be a silent wrong answer.
pub(super) fn missing_b4soi_builtin_error(
    element_name: &str,
    model_name: &str,
    level: i32,
    version: Option<f64>,
) -> SimulationError {
    let version = version.map_or_else(
        || "VERSION 4.4, ngspice's default".to_string(),
        |version| format!("VERSION={version}"),
    );
    SimulationError::Circuit(format!(
        "MOSFET '{element_name}': model '{model_name}' requests LEVEL={level} B4SOI \
         (BSIM-SOI 4.x, {version}), which only the BSIM-SOI 4.6.1 builtin 'bsimsoi_va' \
         from the Verilog-A-to-Rust codegen implements, and that builtin is not compiled \
         into this build. Enable the 'veriloga-model-bsimsoi-va' feature to run this card; \
         the native BSIM3-SOI equations are a different model and must not stand in for it."
    ))
}

pub(super) fn missing_advanced_mos_builtin_error(
    element_name: &str,
    model_name: &str,
    level: i32,
    spice_dialect: SpiceDialect,
) -> SimulationError {
    let descriptor = mos_level_descriptor(level, spice_dialect);
    SimulationError::Circuit(format!(
        "MOSFET '{element_name}': model '{model_name}' requests {descriptor}, but no generated \
         Verilog-A builtin for that exact advanced compact-model family is available in this \
         build. Advanced CMC/HiSIM model families must not run through the simplified MOS \
         approximation; add or enable the exact Verilog-A-to-Rust codegen builtin with \
         reference-backed validation before running this card."
    ))
}

/// Whether a `Q` card selects VBIC 1.3 by LEVEL, in any dialect: 11 or 12.
/// The card runs on its generated module where the build includes it; a card
/// that reaches the native BJT builder instead is one this build cannot run.
pub(super) fn selects_generated_vbic13_bjt(model_type: &str, level: Option<f64>) -> bool {
    !is_lpnp_bjt_model_type(model_type)
        && resolve_bjt_type_from_model(model_type).is_some()
        && level
            .is_some_and(|level| bjt_level_matches(level, 11.0) || bjt_level_matches(level, 12.0))
}

/// The refusal for a VBIC 1.3 card (LEVEL=11 or 12) in a build that does not
/// include the generated module the card runs on.
pub(super) fn missing_generated_vbic13_error(
    element_name: &str,
    model_name: &str,
    level: f64,
) -> SimulationError {
    SimulationError::Circuit(format!(
        "BJT '{element_name}': model '{model_name}' is VBIC 1.3 (LEVEL={level}), a compact model \
         RSpice ships, but this build was made without it; a release build includes it"
    ))
}

pub(super) fn bjt_level_matches(level: f64, expected: f64) -> bool {
    level.is_finite() && level == expected
}

pub(super) fn is_native_vbic_bjt_level(level: f64) -> bool {
    bjt_level_matches(level, 4.0) || bjt_level_matches(level, 9.0) || bjt_level_matches(level, 13.0)
}

/// How a card reaches the generated model of a BJT family that has no native
/// implementation, and whether this build carries that model.
fn generated_bjt_family_route(level: f64) -> Option<(&'static str, bool)> {
    if bjt_level_matches(level, 8.0) || bjt_level_matches(level, 234.0) {
        return Some((
            "a card whose model type is HICUML2 selects",
            cfg!(feature = "veriloga-model-hicuml2va"),
        ));
    }
    if bjt_level_matches(level, 230.0) {
        return Some((
            "a card whose model type is HICUML0 selects",
            cfg!(feature = "veriloga-model-hicuml0va"),
        ));
    }
    if bjt_level_matches(level, 504.0) {
        return Some((
            "a card whose model type is MEXTRAM504 selects, as does LEVEL=504 in the Xyce dialect",
            cfg!(feature = "veriloga-model-bjt504va"),
        ));
    }
    if bjt_level_matches(level, 505.0) {
        return Some((
            "a card whose model type is MEXTRAM504T selects, as does LEVEL=505 in the Xyce dialect",
            cfg!(feature = "veriloga-model-bjt504tva"),
        ));
    }
    None
}

pub(super) fn known_unsupported_bjt_family(level: f64) -> Option<(&'static str, &'static str)> {
    if bjt_level_matches(level, 23.0) {
        return Some(("Xyce HBT_X", "Q level 23"));
    }
    if bjt_level_matches(level, 8.0) {
        return Some(("ngspice HICUM/L2", "Q level 8"));
    }
    if bjt_level_matches(level, 230.0) {
        return Some(("Xyce HICUM/L0", "Q level 230"));
    }
    if bjt_level_matches(level, 234.0) {
        return Some(("Xyce HICUM/L2", "Q level 234"));
    }
    if bjt_level_matches(level, 504.0) || bjt_level_matches(level, 505.0) {
        return Some(("MEXTRAM", "Q level 504/505"));
    }
    None
}

/// A BJT compact model whose equations are owned by the Verilog-A model
/// program rather than written by hand here.
///
/// The generated backend routes these `.MODEL` type names to a compiled
/// module when its feature is enabled. When it is not, the card must be
/// refused by name here: without this, an authored `HICUML2` type falls
/// through to native BJT resolution and is rejected as an "incompatible type",
/// which reads as a typo in the deck rather than as the build decision it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VerilogADeliveredBjtModel {
    /// Compact-model family as its literature and both reference simulators
    /// name it.
    pub(super) family: &'static str,
    /// Generated module the routing layer selects when it is compiled in.
    pub(super) generated_model: &'static str,
    /// Cargo feature that compiles that module into the build.
    pub(super) feature: &'static str,
}

/// Match a `.MODEL` type name against the Verilog-A-delivered BJT families.
///
/// Comparison ignores case and non-alphanumeric separators, matching the
/// generated routing layer's own key normalization, so `BJT505_VA`,
/// `bjt505va` and `BJT505-VA` name the same module.
pub(super) fn verilog_a_delivered_bjt_model(model_type: &str) -> Option<VerilogADeliveredBjtModel> {
    const DELIVERED: &[(&[&str], VerilogADeliveredBjtModel)] = &[
        (
            &["HICUML0VA", "HICUML0"],
            VerilogADeliveredBjtModel {
                family: "HICUM/L0",
                generated_model: "hicumL0va",
                feature: "veriloga-model-hicuml0va",
            },
        ),
        (
            &["HICUML2VA", "HICUML2"],
            VerilogADeliveredBjtModel {
                family: "HICUM/L2",
                generated_model: "hicumL2va",
                feature: "veriloga-model-hicuml2va",
            },
        ),
        (
            &["BJT505_VA", "MEXTRAM505"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 505",
                generated_model: "bjt505_va",
                feature: "veriloga-model-bjt505-va",
            },
        ),
        (
            &["BJT505T_VA", "MEXTRAM505T"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 505 self-heating",
                generated_model: "bjt505t_va",
                feature: "veriloga-model-bjt505t-va",
            },
        ),
        (
            &["BJTD505_VA"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 505 with a diffusion-charge split",
                generated_model: "bjtd505_va",
                feature: "veriloga-model-bjtd505-va",
            },
        ),
        (
            &["BJTD505T_VA"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 505 with a diffusion-charge split and self-heating",
                generated_model: "bjtd505t_va",
                feature: "veriloga-model-bjtd505t-va",
            },
        ),
        (
            &["BJT504VA", "MEXTRAM504"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 504",
                generated_model: "bjt504va",
                feature: "veriloga-model-bjt504va",
            },
        ),
        (
            &["BJT504TVA", "MEXTRAM504T"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 504 self-heating",
                generated_model: "bjt504tva",
                feature: "veriloga-model-bjt504tva",
            },
        ),
        (
            &["BJTD504VA"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 504 without a substrate terminal",
                generated_model: "bjtd504va",
                feature: "veriloga-model-bjtd504va",
            },
        ),
        (
            &["BJTD504TVA"],
            VerilogADeliveredBjtModel {
                family: "MEXTRAM 504 without a substrate terminal, with self-heating",
                generated_model: "bjtd504tva",
                feature: "veriloga-model-bjtd504tva",
            },
        ),
    ];

    let normalized = normalize_model_type_key(model_type);
    DELIVERED
        .iter()
        .find(|(aliases, _)| {
            aliases
                .iter()
                .any(|alias| normalize_model_type_key(alias) == normalized)
        })
        .map(|(_, model)| *model)
}

fn normalize_model_type_key(value: &str) -> String {
    value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_uppercase)
        .collect()
}

/// Refuse a Verilog-A-delivered BJT card this build did not compile.
///
/// The rejection names the model program that owns the equations, the module
/// the routing layer would have selected, and the feature that supplies it,
/// so the answer to "why did my HICUM deck not run" is the build
/// configuration rather than a guess about the netlist.
pub(super) fn verilog_a_delivered_bjt_model_error(
    element_name: &str,
    model_name: &str,
    model_type: &str,
    delivered: VerilogADeliveredBjtModel,
) -> SimulationError {
    SimulationError::Circuit(format!(
        "BJT '{element_name}': model '{model_name}' selects the {} compact model (type \
         '{model_type}'), which is delivered by the Verilog-A model program as generated module \
         '{}' and is not compiled into this build. Enable the '{}' feature to route this card; it \
         must not fall back to the native Gummel-Poon or VBIC equations, which are a different \
         model.",
        delivered.family, delivered.generated_model, delivered.feature
    ))
}

pub(super) fn supported_diode_level(level: f64) -> bool {
    bjt_level_matches(level, 0.0)
        || bjt_level_matches(level, 1.0)
        || xyce_diode_level2(level)
        || ngspice_diode_level3(level)
}

fn xyce_diode_level2(level: f64) -> bool {
    bjt_level_matches(level, 2.0)
}

/// ngspice's geometric diode. Note that ngspice itself implements 1 and 3 and
/// rejects 2, while Xyce implements 1 and 2 and has no 3; RSpice carries all
/// three because its conformance corpora draw decks from both.
fn ngspice_diode_level3(level: f64) -> bool {
    bjt_level_matches(level, 3.0)
}

pub(super) fn supported_bjt_level(level: f64) -> bool {
    legacy_gummel_poon_bjt_level(level) || is_native_vbic_bjt_level(level)
}

pub(super) fn legacy_gummel_poon_bjt_level(level: f64) -> bool {
    bjt_level_matches(level, 0.0) || bjt_level_matches(level, 1.0) || bjt_level_matches(level, 2.0)
}

/// The refusal for a device whose voltage limiting Xyce's `DEVICE VOLTLIM=0`
/// cannot yet switch off. Running it limited instead would silently change
/// the Newton path the deck asked for.
#[cfg(feature = "veriloga-builtins-base")]
pub(super) fn voltage_limiting_cannot_be_disabled(device: &str, family: &str) -> SimulationError {
    SimulationError::Circuit(format!(
        "DEVICE.VOLTLIM=0 is not implemented for {family} device '{device}'; its voltage limiting cannot yet be disabled"
    ))
}

pub(super) fn bjt_level_descriptor(level: f64) -> String {
    if level.is_finite() && (level - level.round()).abs() <= 1e-9 {
        format!("LEVEL={:.0}", level.round())
    } else {
        format!("LEVEL={level}")
    }
}

pub(super) fn effective_native_bjt_tnom_celsius(
    element_name: &str,
    model_name: &str,
    model: Option<&crate::netlist::ModelDef>,
    params: &HashMap<String, f64>,
    global_tnom_celsius: Option<f64>,
) -> Result<f64, SimulationError> {
    // ngspice also spells TNOM as TREF (bjt.c:83).
    let is_tnom =
        |name: &str| name.eq_ignore_ascii_case("TNOM") || name.eq_ignore_ascii_case("TREF");
    let deferred_tnom = model.is_some_and(|model| {
        model
            .expr_params
            .iter()
            .chain(model.string_params.iter())
            .any(|(name, _)| is_tnom(name))
            || model
                .string_vector_params
                .iter()
                .any(|(name, _)| is_tnom(name))
            || model
                .real_vector_params
                .iter()
                .any(|(name, _)| is_tnom(name))
            || model
                .real_vector_expr_params
                .iter()
                .any(|(name, _)| is_tnom(name))
            || model
                .integer_vector_params
                .iter()
                .any(|(name, _)| is_tnom(name))
    });
    if deferred_tnom {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model_name}' has a non-scalar or unresolved TNOM; TNOM must be a finite Celsius scalar above absolute zero"
        )));
    }

    let tnom_celsius = params
        .get("TNOM")
        .or_else(|| params.get("TREF"))
        .copied()
        .or(global_tnom_celsius)
        .unwrap_or(27.0);
    if !tnom_celsius.is_finite() || crate::constants::celsius_to_kelvin(tnom_celsius) <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model_name}' has invalid TNOM={tnom_celsius}; TNOM is Celsius and must be finite and above absolute zero"
        )));
    }
    Ok(tnom_celsius)
}

/// The saturation currents ngspice's Gummel-Poon model gives each junction,
/// and the emission coefficient of the substrate's.
const LEGACY_SPLIT_JUNCTION_PARAMETERS: [&str; 4] = ["IBE", "IBC", "ISS", "NS"];

/// Whether `name` is a Gummel-Poon setting Xyce does not have, which a run in
/// its dialect leaves out of the card ([`validate_bjt_model_level`] says so).
pub(super) fn xyce_ignores_bjt_parameter(name: &str) -> bool {
    LEGACY_SPLIT_JUNCTION_PARAMETERS.contains(&name)
        || crate::device::Bjt::legacy_temperature_parameter_names().any(|legacy| legacy == name)
}

pub(super) fn validate_bjt_model_level(
    element_name: &str,
    model: &str,
    spice_dialect: SpiceDialect,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
    has_vector_params: bool,
) -> Result<(), SimulationError> {
    if has_vector_params {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' contains vector parameters; native BJT model parameters must be scalars"
        )));
    }
    for (name, expr) in expr_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' has unresolved LEVEL={expr}; \
                 LEVEL selectors must be finite numeric literals"
            )));
        }
    }
    for (name, value) in string_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' has non-numeric LEVEL=\"{value}\"; \
                 LEVEL selectors must be finite numeric literals"
            )));
        }
    }

    let level = params.get("LEVEL").copied();
    if let Some(level_value) = level
        && !level_value.is_finite()
    {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' has invalid LEVEL={level_value}"
        )));
    }
    // A family with no native implementation is refused by name before any
    // parameter check: those checks describe the native Gummel-Poon and VBIC
    // parameter sets, so a Mextram card's KFN would read as a VBIC requirement.
    if let Some(level) = level
        && !supported_bjt_level(level)
    {
        let descriptor = bjt_level_descriptor(level);
        if let Some((family, selector)) = known_unsupported_bjt_family(level) {
            let route = match generated_bjt_family_route(level) {
                Some((route, true)) => {
                    format!("RSpice runs it only as its generated Verilog-A model, which {route}")
                }
                Some((route, false)) => format!(
                    "RSpice runs it only as its generated Verilog-A model, which {route}, \
                     and this build has no generated model for it"
                ),
                None => "RSpice has no generated Verilog-A model of it either".to_owned(),
            };
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' requests {family} {descriptor} ({selector}), \
                 which has no native implementation. {route}. The card never falls back to \
                 another BJT model."
            )));
        }
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' requests {descriptor}, which has no native \
             implementation. Supported BJT model levels: legacy Gummel-Poon (no LEVEL or \
             LEVEL=1/2), and LEVEL=4/9/13 (VBIC). Advanced CMC BJT models are generated \
             from Verilog-A rather than hand-written here."
        )));
    }

    validate_bjt_model_alias_groups(element_name, model, params, expr_params, string_params)?;

    for name in [
        "TCRTH", "TMINCLIP", "TMAXCLIP", "AVCX1", "AVCX2", "TAVCX", "MCX", "MAXEXP", "TCVEF",
        "TCVER", "KFN", "AFN", "BFN", "PNJMAXI",
    ] {
        let authored = params.contains_key(name)
            || expr_params
                .iter()
                .chain(string_params.iter())
                .any(|(key, _)| key.eq_ignore_ascii_case(name));
        if !authored {
            continue;
        }
        let noise_parameter = matches!(name, "KFN" | "AFN" | "BFN");
        let supported = noise_parameter && level.is_some_and(is_native_vbic_bjt_level);
        if !supported {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} requires {}",
                if noise_parameter {
                    "a VBIC model"
                } else {
                    "VBIC 1.3, LEVEL=11 or LEVEL=12"
                }
            )));
        }
        let valid = params
            .get(name)
            .is_some_and(|value| value.is_finite() && (name != "KFN" || *value >= 0.0));
        if !valid {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} must be a finite scalar{}",
                if name == "KFN" {
                    " greater than or equal to zero"
                } else {
                    ""
                }
            )));
        }
    }

    for name in ["XTI", "PT", "EG"] {
        let authored = params.contains_key(name)
            || expr_params
                .iter()
                .chain(string_params.iter())
                .any(|(key, _)| key.eq_ignore_ascii_case(name));
        if authored && !params.get(name).is_some_and(|value| value.is_finite()) {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} must be a finite scalar"
            )));
        }
    }

    // Parameter-based VBIC inference must agree with device construction.
    let native_vbic_model = crate::device::Bjt::uses_vbic_charge_model(params);
    // VBIC's temperature laws take EA and its seven siblings. LTspice,
    // ngspice and Xyce all run a VBIC card that names EG as if it did not;
    // ngspice and Xyce say so, and so does this.
    if native_vbic_model
        && (params.contains_key("EG")
            || expr_params
                .iter()
                .chain(string_params.iter())
                .any(|(key, _)| key.eq_ignore_ascii_case("EG")))
    {
        let model = name_without_branches(model);
        let line =
            format!("BJT model '{model}': EG is not a VBIC parameter: use EA. EG is ignored.");
        if crate::log_scope::first_saying(&line) {
            log::warn!("{line}");
        }
    }
    // Xyce's transistor has none of the settings below. It warns and runs the
    // card without them.
    let mut ignored = Vec::new();
    let mut temperature_parameters_given = false;
    for name in crate::device::Bjt::legacy_temperature_parameter_names() {
        let authored = params.contains_key(name)
            || expr_params
                .iter()
                .chain(string_params)
                .any(|(key, _)| key.eq_ignore_ascii_case(name));
        if !authored {
            continue;
        }
        if native_vbic_model {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} requires a native ngspice Gummel-Poon model"
            )));
        }
        if spice_dialect == SpiceDialect::Xyce {
            ignored.push(name);
            continue;
        }
        temperature_parameters_given = true;
        if !params.get(name).is_some_and(|value| {
            value.is_finite()
                && match name {
                    "TLEV" => [0.0, 1.0, 3.0].contains(value),
                    "TLEVC" => [0.0, 1.0].contains(value),
                    _ => true,
                }
        }) {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} must be {}",
                if name == "TLEV" {
                    "one of 0, 1, 3"
                } else if name == "TLEVC" {
                    "one of 0, 1"
                } else {
                    "a finite scalar"
                }
            )));
        }
    }
    if temperature_parameters_given {
        for name in [
            "NF", "NR", "NE", "NLE", "NEN", "NC", "NCN", "NS", "BF", "BFM", "BR", "BRM", "VJE",
            "PE", "VJC", "PC", "VJS", "PS", "PSUB",
        ] {
            let authored = params.contains_key(name)
                || expr_params
                    .iter()
                    .chain(string_params)
                    .any(|(key, _)| key.eq_ignore_ascii_case(name));
            if authored
                && !params
                    .get(name)
                    .is_some_and(|value| value.is_finite() && *value > 0.0)
            {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': model '{model}' parameter {name} must be finite and positive for temperature-dependent junctions"
                )));
            }
        }
        for name in [
            "IS", "ISE", "JLE", "IBEN", "ISC", "JLC", "IBCN", "XTB", "TB", "TCB", "TNF", "CJE",
            "CJC", "CJS", "CJCP", "CCS", "CSUB", "MJE", "ME", "MJC", "MC", "MJS", "MS", "ESUB",
            "VAF", "VA", "VBF", "VAR", "VB", "VRB", "BV", "VEF", "VER", "IKF", "IK", "JBF", "IKR",
            "JBR", "IRB", "JRB", "IOB", "TF", "TR", "ITF", "JTF", "RC", "RE", "RB", "RBM",
        ] {
            let authored = params.contains_key(name)
                || expr_params
                    .iter()
                    .chain(string_params)
                    .any(|(key, _)| key.eq_ignore_ascii_case(name));
            let signed = [
                "XTB", "TB", "TCB", "TNF", "MJE", "ME", "MJC", "MC", "MJS", "MS", "ESUB",
            ]
            .contains(&name);
            if authored
                && !params
                    .get(name)
                    .is_some_and(|value| value.is_finite() && (signed || *value >= 0.0))
            {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': model '{model}' parameter {name} must be a finite {}scalar for temperature-dependent junctions",
                    if signed { "" } else { "nonnegative " }
                )));
            }
        }
    }
    for name in LEGACY_SPLIT_JUNCTION_PARAMETERS {
        let authored = params.contains_key(name)
            || expr_params
                .iter()
                .chain(string_params.iter())
                .any(|(key, _)| key.eq_ignore_ascii_case(name));
        if !authored {
            continue;
        }
        if native_vbic_model {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} requires a native ngspice Gummel-Poon model"
            )));
        }
        if spice_dialect == SpiceDialect::Xyce {
            ignored.push(name);
            continue;
        }
        if !params.get(name).is_some_and(|value| {
            value.is_finite()
                && if name == "NS" {
                    *value > 0.0
                } else {
                    *value >= 0.0
                }
        }) {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' parameter {name} must be a finite scalar {}",
                if name == "NS" {
                    "greater than zero"
                } else {
                    "greater than or equal to zero"
                }
            )));
        }
    }
    if !ignored.is_empty() {
        let line = format!(
            "BJT model '{}': Xyce has no {}, and this run ignores {} as Xyce does.",
            name_without_branches(model),
            ignored.join(", "),
            if ignored.len() == 1 { "it" } else { "them" }
        );
        if crate::log_scope::first_saying(&line) {
            log::warn!("{line}");
        }
    } else if params.contains_key("IBE") && params.contains_key("IBC") {
        for name in ["NF", "NR"] {
            if params
                .get(name)
                .is_some_and(|value| !value.is_finite() || *value <= 0.0)
            {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': model '{model}' parameter {name} must be finite and positive for split junction currents"
                )));
            }
        }
    }
    reject_unsupported_vbic13_params(
        element_name,
        model,
        params,
        expr_params,
        string_params,
        // Breakdown compatibility fields require an explicit native LEVEL;
        // inferring VBIC from these same fields would bypass that contract.
        level.is_some_and(is_native_vbic_bjt_level),
    )?;

    if native_vbic_model {
        reject_deferred_native_bjt_model_params(
            element_name,
            model,
            "VBIC",
            params,
            expr_params,
            string_params,
        )?;
    }

    Ok(())
}

/// The instance parameters the native Berkeley bulk MOSFET reads: geometry,
/// junction areas and squares, `OFF`, the `IC=` components, multiplicity, the
/// instance temperature, and the size keys model binning selects on.
pub(super) const CLASSIC_MOS_INSTANCE_PARAMS: &[&str] = &[
    "W", "WIDTH", "L", "LENGTH", "NFIN", "AD", "AS", "PD", "PS", "NRD", "NRS", "OFF", "IC_VDS",
    "IC_VGS", "IC_VBS", "IC_VES", "IC_VPS", "M", "MULT", "NF", "TEMP", "DTEMP",
];
/// The instance parameters the native diode reads.
pub(super) const DIODE_INSTANCE_PARAMS: &[&str] = &[
    "AREA",
    "PJ",
    "PERIM",
    "W",
    "L",
    "WM",
    "LM",
    "WP",
    "LP",
    "M",
    "MULT",
    "OFF",
    "IC",
    "TEMP",
    "DTEMP",
    "NOISELESS",
];
/// The instance parameters the native Gummel-Poon and VBIC BJT read.
pub(super) const BJT_INSTANCE_PARAMS: &[&str] = &[
    "AREA",
    "AREAB",
    "AREAC",
    "M",
    "MULT",
    "OFF",
    "IC_VBE",
    "IC_VCE",
    "TEMP",
    "DTEMP",
    "TRISE",
    "DTA",
    "SW_ET",
    "SW_NOISE",
    "NOISELESS",
];
/// The instance parameters the native JFET, MESFET, MESA and HFET read.
pub(super) const FET_INSTANCE_PARAMS: &[&str] = &[
    "AREA",
    "W",
    "L",
    "NF",
    "M",
    "MULT",
    "OFF",
    "IC_VDS",
    "IC_VGS",
    "TEMP",
    "DTEMP",
    "TS",
    "TD",
    "NOISELESS",
];

/// The instance parameters a resistor's build reads.
pub(super) const RESISTOR_INSTANCE_PARAMS: &[&str] = &[
    "R",
    "VALUE",
    "AC",
    "L",
    "LENGTH",
    "W",
    "WIDTH",
    "A",
    "AREA",
    "NRS",
    "NRSQ",
    "NSQ",
    "SQUARES",
    "RESISTIVITY",
    "HEATCAPACITY",
    "THERMAL_L",
    "THERMAL_A",
    "THERMAL_HEATCAPACITY",
    "M",
    "MULT",
    "SCALE",
    "TC1",
    "TC2",
    "TCE",
    "TEMP",
    "DTEMP",
    "NOISY",
    "NOISE",
    "NOISETEMP",
    "NOISELESS",
];
/// The instance parameters a capacitor's build reads.
pub(super) const CAPACITOR_INSTANCE_PARAMS: &[&str] = &[
    "C",
    "CAP",
    "VALUE",
    "IC",
    "L",
    "LENGTH",
    "W",
    "WIDTH",
    "AGE",
    "D",
    "M",
    "MULT",
    "SCALE",
    "TC1",
    "TC2",
    "TEMP",
    "DTEMP",
    "NOISY",
    "NOISE",
    "NOISELESS",
];
/// The instance parameters an inductor's build reads.
pub(super) const INDUCTOR_INSTANCE_PARAMS: &[&str] = &[
    "L",
    "IND",
    "VALUE",
    "IC",
    "NT",
    "M",
    "MULT",
    "SCALE",
    "TC1",
    "TC2",
    "TEMP",
    "DTEMP",
    "NOISY",
    "NOISE",
    "NOISELESS",
];
/// What LTspice's part lists write beside a resistor, capacitor or inductor:
/// ratings and a tolerance, which change nothing that is solved.
const PASSIVE_RATINGS: &[&str] = &["V", "IRMS", "IPK", "PWR", "TOL"];

/// The instance parameters the native semiconductor an element of `letter`
/// builds reads: the table its build checks the element's line against. Empty
/// for every other element.
pub fn native_instance_parameters(letter: char) -> &'static [&'static str] {
    match letter.to_ascii_uppercase() {
        'D' => DIODE_INSTANCE_PARAMS,
        'Q' => BJT_INSTANCE_PARAMS,
        'M' => CLASSIC_MOS_INSTANCE_PARAMS,
        'J' | 'Z' => FET_INSTANCE_PARAMS,
        _ => &[],
    }
}

/// Report each instance parameter the native device does not read, once per
/// run, and go on without it, as QSPICE does.
pub(super) fn warn_unknown_instance_params(
    element_name: &str,
    instance_params: &[(String, f64)],
    known: &[&str],
) {
    for (name, _) in instance_params {
        if !known.iter().any(|known| name.eq_ignore_ascii_case(known)) {
            warn_ignored_instance_param(element_name, name);
        }
    }
}

/// [`warn_unknown_instance_params`] for a resistor, capacitor or inductor,
/// which may state its ratings.
pub(super) fn warn_unknown_passive_params(
    element_name: &str,
    instance_params: &[(String, f64)],
    known: &[&str],
) {
    for (name, _) in instance_params {
        let reads = |names: &[&str]| names.iter().any(|known| name.eq_ignore_ascii_case(known));
        if !reads(known) && !reads(PASSIVE_RATINGS) {
            warn_ignored_instance_param(element_name, name);
        }
    }
}

/// Report each instance parameter the device's build never asked for.
pub(super) fn warn_unread_instance_params(element_name: &str, reads: InstanceParamReads) {
    for name in reads.unread() {
        warn_ignored_instance_param(element_name, &name);
    }
}

pub(super) fn warn_ignored_instance_param(element_name: &str, name: &str) {
    let line = format!(
        "Ignoring unknown instance parameter \"{}\" of device {element_name}.",
        name.to_ascii_uppercase()
    );
    if crate::log_scope::first_saying(&line) {
        log::warn!("{line}");
    }
}

/// Device temperature in kelvin, an explicit TEMP if present, and the
/// offset to use on parasitic resistors when TEMP is absent.
pub(super) fn junction_temperature(
    family: &str,
    name: &str,
    params: &[(String, f64)],
    ambient: f64,
    offsets: &[&str],
) -> Result<(f64, Option<f64>, f64), SimulationError> {
    let explicit = instance_param(params, &["TEMP"]).map(crate::constants::celsius_to_kelvin);
    let offset = instance_param(params, offsets).unwrap_or(0.0);
    let kelvin = explicit.unwrap_or(ambient + offset);
    if !kelvin.is_finite() || kelvin <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "{family} '{name}' absolute instance temperature must be finite and positive, got {kelvin} K"
        )));
    }
    Ok((kelvin, explicit, offset))
}

/// Native Q/J/Z constructors ignore invalid values. Reject them before
/// constructing parasitic branches or inheriting the unit scale.
pub(super) fn validate_junction_scale(
    instance: &str,
    params: &[(String, f64)],
    geometry: &[&str],
) -> Result<(), SimulationError> {
    for (name, value) in params {
        let multiplier = name.eq_ignore_ascii_case("M") || name.eq_ignore_ascii_case("MULT");
        if multiplier && *value == 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Instance '{instance}' cannot be disabled by {name}=0 (multiplicity must be positive)"
            )));
        }
        if (multiplier
            || name.eq_ignore_ascii_case("AREA")
            || geometry.iter().any(|p| name.eq_ignore_ascii_case(p)))
            && (!value.is_finite() || *value <= 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "Instance '{instance}' requires {name}={value} to be finite and positive"
            )));
        }
    }
    Ok(())
}

pub(super) fn validate_fet_scale(
    jfet: &crate::device::Jfet,
    params: &[(String, f64)],
) -> Result<(), SimulationError> {
    validate_effective_area(&jfet.name, jfet.area, jfet.m)?;
    if jfet.params.channel_model == JfetChannelModel::Hfet1 {
        // MESA and HFET use NF on width, and W*L in the gate and charge laws.
        let wl = jfet.width.max(1e-12) * jfet.length.max(1e-12);
        let gate = 0.5 * wl * jfet.area;
        if jfet.width <= 0.0 || !wl.is_finite() || !gate.is_finite() || gate <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "Instance '{}' requires finite positive effective width and gate area",
                jfet.name
            )));
        }
        // TS and TD independently override TEMP (or ambient + DTEMP) in Celsius.
        for key in ["TS", "TD"] {
            if let Some(value) = instance_param(params, &[key])
                && (!value.is_finite() || value <= -273.15)
            {
                return Err(SimulationError::Circuit(format!(
                    "Instance '{}' requires {key}={value} to be finite and above absolute zero",
                    jfet.name
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_effective_area(
    name: &str,
    area: f64,
    multiplier: f64,
) -> Result<(), SimulationError> {
    let scale = area * multiplier;
    if !scale.is_finite() || scale <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Instance '{name}' requires AREA*M to be finite and positive, got {scale}"
        )));
    }
    Ok(())
}

pub(super) fn validate_bjt_instance_controls(
    element_name: &str,
    vbic: bool,
    spice_dialect: SpiceDialect,
    params: &[(String, f64)],
) -> Result<(), SimulationError> {
    let mut temperature_offset = false;
    for (name, value) in params {
        if name.eq_ignore_ascii_case("AREAB") || name.eq_ignore_ascii_case("AREAC") {
            if vbic || spice_dialect == SpiceDialect::Xyce {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': {name} requires a native ngspice Gummel-Poon model"
                )));
            }
            if !value.is_finite() || *value < 0.0 {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': {name}={value} must be finite and nonnegative"
                )));
            }
        }
        let switch = name.eq_ignore_ascii_case("SW_ET") || name.eq_ignore_ascii_case("SW_NOISE");
        let vbic_offset = name.eq_ignore_ascii_case("TRISE") || name.eq_ignore_ascii_case("DTA");
        if (switch || vbic_offset)
            && (!vbic || !value.is_finite() || (switch && *value != 0.0 && *value != 1.0))
        {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': {name}={value} requires a VBIC model and {}",
                if switch {
                    "a binary value (0 or 1)"
                } else {
                    "a finite temperature offset"
                }
            )));
        }
        if vbic && (vbic_offset || name.eq_ignore_ascii_case("DTEMP")) {
            if temperature_offset {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': specify only one of the temperature-offset aliases TRISE, DTEMP, DTA"
                )));
            }
            temperature_offset = true;
        }
    }
    Ok(())
}

/// The BJT model parameters that name one quantity under several spellings,
/// each group with the quantity it sets.
pub(crate) const BJT_MODEL_ALIAS_GROUPS: &[(&str, &[&str])] = &[
    ("forward beta", &["BF", "BFM"]),
    ("forward Early voltage", &["VAF", "VA", "VBF"]),
    ("forward high-current roll-off", &["IKF", "IK", "JBF"]),
    ("base-emitter leakage current", &["ISE", "JLE"]),
    ("base-emitter leakage emission coefficient", &["NE", "NLE"]),
    ("reverse beta", &["BR", "BRM"]),
    ("reverse Early voltage", &["VAR", "VB", "VRB", "BV"]),
    ("reverse high-current roll-off", &["IKR", "JBR"]),
    ("base-collector leakage current", &["ISC", "JLC"]),
    ("base-resistance half-current", &["IRB", "JRB", "IOB"]),
    ("base-emitter built-in potential", &["VJE", "PE"]),
    ("base-emitter grading coefficient", &["MJE", "ME"]),
    ("base-collector built-in potential", &["VJC", "PC"]),
    ("base-collector grading coefficient", &["MJC", "MC"]),
    ("base-collector capacitance partition", &["XCJC", "CDIS"]),
    ("collector-substrate capacitance", &["CJS", "CCS", "CSUB"]),
    ("substrate built-in potential", &["VJS", "PS", "PSUB"]),
    ("substrate grading coefficient", &["MJS", "MS", "ESUB"]),
    (
        "forward transit-time high-current parameter",
        &["ITF", "JTF"],
    ),
    ("beta temperature exponent", &["XTB", "TB", "TCB"]),
    ("saturation-current temperature exponent", &["XTI", "PT"]),
];

fn validate_bjt_model_alias_groups(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<(), SimulationError> {
    let is_authored = |candidate: &str| {
        params.contains_key(candidate)
            || expr_params
                .iter()
                .chain(string_params.iter())
                .any(|(name, _)| name.eq_ignore_ascii_case(candidate))
    };
    for (quantity, aliases) in BJT_MODEL_ALIAS_GROUPS {
        let authored = aliases
            .iter()
            .copied()
            .filter(|name| is_authored(name))
            .collect::<Vec<_>>();
        if authored.len() > 1 {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' sets {quantity} more than once through aliases {}; specify exactly one of {}",
                authored.join(", "),
                aliases.join(", ")
            )));
        }
    }
    Ok(())
}

pub(super) fn reject_deferred_native_bjt_model_params(
    element_name: &str,
    model: &str,
    family: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<(), SimulationError> {
    if let Some((name, expr)) = expr_params.first() {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': native {family} model '{model}' uses unresolved model parameter {name}={expr}; \
             native {family} model parameters must be finite numeric literals"
        )));
    }
    if let Some((name, value)) = string_params.first() {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': native {family} model '{model}' uses non-numeric model parameter {name}=\"{value}\"; \
             native {family} model parameters must be finite numeric literals"
        )));
    }
    for (name, value) in params {
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': native {family} model '{model}' uses non-finite model parameter {name}={value}; \
                 native {family} model parameters must be finite numeric literals"
            )));
        }
    }

    Ok(())
}

pub(super) const VBIC13_PARAMS: &[&str] =
    &["VBBE", "NBBE", "IBBE", "TVBBE1", "TVBBE2", "TNBBE", "EBBE"];

pub(super) fn canonical_vbic13_param(name: &str) -> Option<&'static str> {
    VBIC13_PARAMS
        .iter()
        .copied()
        .find(|param| param.eq_ignore_ascii_case(name))
}

pub(super) fn push_unique_vbic13_param(list: &mut Vec<&'static str>, param: &'static str) {
    if !list.contains(&param) {
        list.push(param);
    }
}

pub(super) fn reject_unsupported_vbic13_params(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
    native_vbic_level: bool,
) -> Result<(), SimulationError> {
    let mut present: Vec<&'static str> = Vec::new();
    for param in VBIC13_PARAMS
        .iter()
        .copied()
        .filter(|param| params.contains_key(*param))
    {
        push_unique_vbic13_param(&mut present, param);
    }
    for (name, _) in expr_params {
        if let Some(param) = canonical_vbic13_param(name) {
            push_unique_vbic13_param(&mut present, param);
        }
    }
    for (name, _) in string_params {
        if let Some(param) = canonical_vbic13_param(name) {
            push_unique_vbic13_param(&mut present, param);
        }
    }
    if present.is_empty() {
        return Ok(());
    }

    let present_list = present.join(", ");
    if !native_vbic_level {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' uses VBIC13 parameter(s) {present_list}; \
             these are unsupported on legacy GP routing, accepted only on VBIC LEVEL=4, \
             LEVEL=9, or LEVEL=13 cards, and must not be silently ignored"
        )));
    }

    for (name, expr) in expr_params {
        let Some(param) = canonical_vbic13_param(name) else {
            continue;
        };
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' uses unresolved VBIC13 parameter {param}={expr}; \
             accepted VBIC13 compatibility parameters must be finite numeric literals"
        )));
    }
    for (name, value) in string_params {
        let Some(param) = canonical_vbic13_param(name) else {
            continue;
        };
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' uses non-numeric VBIC13 parameter {param}=\"{value}\"; \
             accepted VBIC13 compatibility parameters must be finite numeric literals"
        )));
    }

    for param in &present {
        if !params.contains_key(*param) {
            continue;
        }
        let value = params
            .get(*param)
            .copied()
            .expect("present VBIC13 parameter has a value");
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' uses non-finite VBIC13 parameter {param}={value}; \
                 accepted VBIC13 parameters must be finite numeric literals"
            )));
        }
    }

    let vbbe = params.get("VBBE").copied().unwrap_or(0.0);
    if vbbe < 0.0 {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' uses VBIC13 parameter VBBE={vbbe}; \
             VBBE must be nonnegative for native VBIC13 reverse B-E breakdown"
        )));
    }

    let nbbe = params.get("NBBE").copied().unwrap_or(1.0);
    if nbbe <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' uses VBIC13 parameter NBBE={nbbe}; \
             NBBE must be positive for native VBIC13 reverse B-E breakdown"
        )));
    }

    let ibbe = params.get("IBBE").copied().unwrap_or(1e-6);
    if ibbe <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "BJT '{element_name}': model '{model}' uses VBIC13 parameter IBBE={ibbe}; \
             IBBE must be positive for native VBIC13 reverse B-E breakdown"
        )));
    }

    if vbbe > 0.0 {
        for (name, expr) in expr_params {
            if name.eq_ignore_ascii_case("WBE") {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': model '{model}' uses unresolved WBE={expr} with active \
                     VBIC13 reverse B-E breakdown; WBE must be a finite numeric literal for the \
                     native split path"
                )));
            }
        }
        for (name, value) in string_params {
            if name.eq_ignore_ascii_case("WBE") {
                return Err(SimulationError::Circuit(format!(
                    "BJT '{element_name}': model '{model}' uses non-numeric WBE=\"{value}\" with \
                     active VBIC13 reverse B-E breakdown; WBE must be a finite numeric literal for \
                     the native split path"
                )));
            }
        }
        let wbe = params.get("WBE").copied().unwrap_or(1.0);
        if !wbe.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "BJT '{element_name}': model '{model}' uses active VBIC13 reverse B-E breakdown \
                 with WBE={wbe}; WBE must be finite for the native split path"
            )));
        }
    }

    Ok(())
}

pub(super) fn validate_diode_model_level(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
    has_vector_params: bool,
) -> Result<(), SimulationError> {
    for (name, expr) in expr_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "Diode '{element_name}': model '{model}' has unresolved LEVEL={expr}; \
                 LEVEL selectors must be finite numeric literals"
            )));
        }
    }
    for (name, value) in string_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "Diode '{element_name}': model '{model}' has non-numeric LEVEL=\"{value}\"; \
                 LEVEL selectors must be finite numeric literals"
            )));
        }
    }

    let Some(level) = params.get("LEVEL").copied() else {
        return Ok(());
    };
    if !level.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' has invalid LEVEL={level}"
        )));
    }
    if xyce_diode_level2(level) {
        validate_xyce_level2_diode_native_subset(
            element_name,
            model,
            params,
            expr_params,
            string_params,
            has_vector_params,
        )?;
    }
    if !supported_diode_level(level) {
        let descriptor = bjt_level_descriptor(level);
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' requests {descriptor}, which has no native \
             implementation. Supported diode model levels: legacy SPICE (no LEVEL, LEVEL=0, or \
             LEVEL=1), Xyce/HSPICE LEVEL=2 when all model parameters are in the native diode \
             subset, and ngspice LEVEL=3."
        )));
    }

    Ok(())
}

fn validate_xyce_level2_diode_native_subset(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
    has_vector_params: bool,
) -> Result<(), SimulationError> {
    if has_vector_params {
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' uses vector parameters with Xyce/HSPICE \
             LEVEL=2; only finite numeric native diode parameters are supported"
        )));
    }
    if let Some((name, expr)) = expr_params.first() {
        let param = name.to_ascii_uppercase();
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' uses unresolved Xyce/HSPICE LEVEL=2 \
             parameter {param}={expr}; only finite numeric native diode parameters are supported"
        )));
    }
    if let Some((name, value)) = string_params.first() {
        let param = name.to_ascii_uppercase();
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' uses non-numeric Xyce/HSPICE LEVEL=2 \
             parameter {param}=\"{value}\"; only finite numeric native diode parameters are \
             supported"
        )));
    }
    for (name, value) in params {
        let param = name.to_ascii_uppercase();
        if !xyce_level2_native_diode_param(&param) {
            return Err(SimulationError::Circuit(format!(
                "Diode '{element_name}': model '{model}' uses Xyce/HSPICE LEVEL=2 parameter \
                 {param}, which is outside the native diode parameter subset"
            )));
        }
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Diode '{element_name}': model '{model}' uses non-finite Xyce/HSPICE LEVEL=2 \
                 parameter {param}={value}; native diode parameters must be finite numeric literals"
            )));
        }
    }
    if let Some(isr) = params.get("ISR")
        && *isr < 0.0
    {
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' uses Xyce/HSPICE LEVEL=2 ISR={isr}; \
             recombination saturation current must be >= 0"
        )));
    }
    if let Some(nr) = params.get("NR")
        && *nr <= 0.0
    {
        return Err(SimulationError::Circuit(format!(
            "Diode '{element_name}': model '{model}' uses Xyce/HSPICE LEVEL=2 NR={nr}; \
             recombination emission coefficient must be > 0"
        )));
    }
    Ok(())
}

fn xyce_level2_native_diode_param(name: &str) -> bool {
    matches!(
        name,
        "LEVEL"
            | "IS"
            | "JS"
            | "N"
            | "RS"
            | "KF"
            | "AF"
            | "BV"
            | "VB"
            | "IBV"
            | "IKF"
            | "IK"
            | "IKR"
            | "ISR"
            | "NR"
            | "CJO"
            | "CJ0"
            | "CJ"
            | "VJ"
            | "M"
            | "TT"
            | "FC"
            | "JSW"
            | "NS"
            | "CJSW"
            | "CJP"
            | "PHP"
            | "VJSW"
            | "MJSW"
            | "FCS"
            | "NBV"
            | "IBVL"
            | "NBVL"
            | "XTI"
            | "EG"
            | "TNOM"
            | "T_MEASURED"
            | "TBV1"
            | "TBV2"
    )
}

pub(super) const VSWITCH_MODEL_PARAMS: &[&str] = &[
    "VT",
    "VH",
    "VON",
    "VOFF",
    "VHON",
    "VHOFF",
    "ON",
    "OFF",
    "ONH",
    "OFFH",
    "RON",
    "ROFF",
    "SMOOTH",
    "NOISELESS",
    "LEVEL",
    "ILIMIT",
    "VSER",
    "LSER",
    "ONEWAY",
    "EPSILON",
];
pub(super) const ISWITCH_MODEL_PARAMS: &[&str] = &[
    "IT",
    "IH",
    "ION",
    "IOFF",
    "IHON",
    "IHOFF",
    "ON",
    "OFF",
    "ONH",
    "OFFH",
    "RON",
    "ROFF",
    "SMOOTH",
    "NOISELESS",
];

/// Refuse a `W` card's `Vser` or `Lser`: no law for them has been measured.
pub(super) fn refuse_unmeasured_current_switch_params(
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
) -> Result<(), SimulationError> {
    let named = |wanted: &str| {
        model_def
            .params
            .iter()
            .map(|(name, _)| name)
            .chain(model_def.expr_params.iter().map(|(name, _)| name))
            .any(|name| name.eq_ignore_ascii_case(wanted))
    };
    for name in ["VSER", "LSER"] {
        if named(name) {
            return Err(SimulationError::Circuit(format!(
                "Current-controlled switch '{element_name}' model '{model_name}' sets {name}, \
                 which RSpice has no law for on a current switch"
            )));
        }
    }
    Ok(())
}

/// Settle the parameters that hold only at one LTspice switch level, returning
/// the series inductance a level 1 card asks for. Measured on LTspice 26.1.1:
/// `Lser` is read at level 1 alone, `epsilon` at level 2 alone, and each is
/// passed over at the other level with a warning; `oneway` at level 1 is an
/// error. ngspice defines none of the four, and they are dropped there with a
/// warning.
pub(super) fn settle_ltspice_switch_card_params(
    params: &mut HashMap<String, Value>,
    dialect: SpiceDialect,
    element_name: &str,
    model_name: &str,
) -> Result<Option<Value>, SimulationError> {
    if dialect == SpiceDialect::Ngspice {
        for name in ["VSER", "LSER", "ONEWAY", "EPSILON"] {
            if params.remove(name).is_some() {
                let model_name = name_without_branches(model_name);
                log::warn!(
                    "Switch '{element_name}' model '{model_name}': ngspice does not define \
                     {name}; it was not applied"
                );
            }
        }
        return Ok(None);
    }
    let level2 = params
        .get("LEVEL")
        .is_some_and(|level| (*level - 2.0).abs() < 1.0e-9);
    if !level2 && params.contains_key("ONEWAY") {
        return Err(SimulationError::Circuit(format!(
            "Switch '{element_name}' model '{model_name}' sets ONEWAY, which applies to a \
             level 2 switch only"
        )));
    }
    let passed_over = if level2 { "LSER" } else { "EPSILON" };
    if params.remove(passed_over).is_some() {
        let model_name = name_without_branches(model_name);
        log::warn!(
            "Switch '{element_name}' model '{model_name}': {passed_over} does not apply at this \
             switch level, as in LTspice; it was not applied"
        );
    }
    Ok(params.remove("LSER").filter(|henries| *henries > 0.0))
}

/// Give a voltage- or current-controlled switch card that names no `ROFF`
/// the off resistance its dialect's reference simulator gives it.
///
/// * Xyce: 1 MΩ for every switch family (`N_DEV_SW.C:89`,
///   `addPar("ROFF", 1.0e6, …)`).
/// * ngspice, and the native dialect, which reads SPICE3 switch cards as
///   ngspice does: a SPICE3 `SW`/`CSW` card is off at the circuit GMIN,
///   `#define SW_OFF_CONDUCTANCE ckt->CKTgmin` (`sw/swdefs.h:65`,
///   `csw/cswdefs.h:66`, installed by `swsetup.c`/`cswsetup.c` when `ROFF` is
///   not given), so it follows `.OPTIONS GMIN`. A PSpice `VSWITCH`/`ISWITCH`
///   card gets what ngspice's PSpice translation makes of it
///   (`frontend/inpcompat.c`): its `VT`/`VH` (`IT`/`IH`) form becomes a
///   `sw`/`csw` card with `roff=1.0e12`, its `VON`/`VOFF` (`ION`/`IOFF`) form
///   a `pswitch`/`aswitch` code model with `r_off=1.0e6`.
///
/// `GMIN = 0` leaves a SPICE3 card no finite off resistance, which the
/// log-resistance switch law cannot represent, so it is refused by name.
pub(super) fn insert_default_switch_off_resistance(
    params: &mut HashMap<String, Value>,
    dialect: SpiceDialect,
    model_type: &str,
    gmin: Value,
    element_name: &str,
    model_name: &str,
) -> Result<(), SimulationError> {
    if params.contains_key("ROFF") {
        return Ok(());
    }
    let pspice_card =
        model_type.eq_ignore_ascii_case("VSWITCH") || model_type.eq_ignore_ascii_case("ISWITCH");
    let roff = if dialect == SpiceDialect::Xyce {
        1.0e6
    } else if pspice_card {
        if ["VON", "VOFF", "ION", "IOFF"]
            .iter()
            .any(|key| params.contains_key(*key))
        {
            1.0e6
        } else {
            1.0e12
        }
    } else {
        let roff = 1.0 / gmin;
        if !(gmin > 0.0 && roff.is_finite()) {
            return Err(SimulationError::Circuit(format!(
                "Switch '{element_name}' model '{model_name}' names no ROFF, and a {model_type} \
                 card's default off resistance is 1/GMIN, which .OPTIONS GMIN={gmin:e} leaves \
                 infinite; give the model an explicit ROFF"
            )));
        }
        roff
    };
    params.insert("ROFF".to_owned(), roff);
    Ok(())
}

/// Give a Xyce `W` card on an `ISWITCH` model its `ON`/`OFF` curve even when
/// it names none.
///
/// Xyce reads `W` as an `S` switch controlled by `I(Vname)`
/// (`N_IO_DeviceBlock.C`, `extractSwitchDeviceData`), and every Xyce switch
/// follows the cubic log-resistance law between `OFF` and `ON`, which for an
/// `ISWITCH` model default to `IOFF = 0` and `ION = 1 mA` (`N_DEV_SW.C:116`,
/// `:127`). Xyce has no threshold (`IT`/`IH`) form, so an `ISWITCH` card
/// naming neither a curve value nor a threshold takes that curve rather than
/// the SPICE3 law.
pub(super) fn insert_xyce_current_switch_curve(
    params: &mut HashMap<String, Value>,
    dialect: SpiceDialect,
    model_type: &str,
) {
    const FORM_KEYS: [&str; 10] = [
        "ION", "IOFF", "IHON", "IHOFF", "ON", "OFF", "ONH", "OFFH", "IT", "IH",
    ];
    if dialect == SpiceDialect::Xyce
        && model_type.eq_ignore_ascii_case("ISWITCH")
        && !FORM_KEYS.iter().any(|key| params.contains_key(*key))
    {
        params.insert("ION".to_owned(), 1.0e-3);
        params.insert("IOFF".to_owned(), 0.0);
    }
}

/// QSPICE and LTspice read a negative hysteresis on a threshold switch card
/// as a smooth transition between `VT - |VH|` and `VT + |VH|` (`IT`/`IH` for
/// a current switch), cubic in log conductance: the law of an `ON`/`OFF` card
/// with those ends, which the card becomes. ngspice keeps its inverted band.
pub(super) fn insert_smooth_switch_transition(
    params: &mut HashMap<String, Value>,
    dialect: SpiceDialect,
    [threshold, hysteresis]: [&str; 2],
) {
    const CURVE_KEYS: [&str; 12] = [
        "VON", "VOFF", "VHON", "VHOFF", "ION", "IOFF", "IHON", "IHOFF", "ON", "OFF", "ONH", "OFFH",
    ];
    let Some(&width) = params.get(hysteresis) else {
        return;
    };
    let level2 = params
        .get("LEVEL")
        .is_some_and(|level| (*level - 2.0).abs() < 1.0e-9);
    if dialect == SpiceDialect::Ngspice
        || width >= 0.0
        || level2
        || CURVE_KEYS.iter().any(|key| params.contains_key(*key))
    {
        return;
    }
    let center = params.get(threshold).copied().unwrap_or(0.0);
    params.remove(hysteresis);
    params.insert("ON".to_owned(), center - width);
    params.insert("OFF".to_owned(), center + width);
}

pub(super) const XYCE_TEAM_MODEL_PARAMS: &[&str] = &[
    "LEVEL",
    "KON",
    "KOFF",
    "ALPHAON",
    "ALPHAOFF",
    "XON",
    "XOFF",
    "RON",
    "ROFF",
    "ION",
    "IOFF",
    "XSCALING",
    "D",
    "P",
    "J",
    "AON",
    "AOFF",
    "WC",
    "WT",
    "RESNOISE",
    "RESSEED",
    "RESLAMBDA",
    "RESTD",
    "RESEPTD",
    "RESDELTA",
    "RESDELTAGRAD",
];

pub(super) const XYCE_PEM_NUMERIC_MODEL_PARAMS: &[&str] = &[
    "LEVEL", "V1", "V2", "I1", "I2", "G0", "VP", "VN", "D1", "D2", "C1", "C2",
];

pub(super) const XYCE_PEM_MODEL_PARAMS: &[&str] = &[
    "LEVEL", "V1", "V2", "I1", "I2", "G0", "VP", "VN", "D1", "D2", "C1", "C2", "FXPDATA", "FXMDATA",
];

pub(super) fn native_mos_instance_multiplier(
    element_name: &str,
    family: &str,
    instance_params: &[(String, f64)],
) -> Result<f64, SimulationError> {
    note_instance_param_read("M");
    note_instance_param_read("MULT");
    let mut multiplier = None;
    for (alias, value) in instance_params
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("M") || name.eq_ignore_ascii_case("MULT"))
    {
        if !value.is_finite() || *value <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native {family} instance parameter {alias}={value} must be finite and > 0"
            )));
        }
        if multiplier.is_none() {
            multiplier = Some(*value);
        }
    }
    Ok(multiplier.unwrap_or(1.0))
}

/// BSIM4 instance selector parsing mirrors ngspice's `floor(value + 0.5)`
/// coercion, then fails closed if the effective selector is not native.
pub(super) fn native_bsim4v8_instance_selector(
    element_name: &str,
    family: &str,
    instance_params: &[(String, f64)],
    param: &str,
    default: i32,
    allowed: &[i32],
) -> Result<(i32, bool), SimulationError> {
    note_instance_param_read(param);
    let Some((_, raw)) = instance_params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(param))
    else {
        return Ok((default, false));
    };
    let supported = allowed
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if !raw.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance selector {param}={raw} \
             must be a finite numeric selector (supported values: {supported})"
        )));
    }
    let rounded = (*raw + 0.5).floor();
    if !rounded.is_finite() || rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance selector {param}={raw} \
             rounds outside the finite integer range (supported values: {supported})"
        )));
    }
    let value = rounded as i32;
    if allowed.contains(&value) {
        Ok((value, true))
    } else {
        Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance selector {param}={raw} \
             must round to a finite integer in the supported set ({supported}); effective {value}"
        )))
    }
}

pub(super) fn native_mos_instance_integer_selector_reset_to_default(
    element_name: &str,
    family: &str,
    instance_params: &[(String, f64)],
    deferred_params: &[(String, String)],
    param: &str,
    default: i32,
    allowed: &[i32],
) -> Result<(i32, bool), SimulationError> {
    note_instance_param_read(param);
    if let Some((_, expr)) = deferred_params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(param))
    {
        let supported = allowed
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance selector {param}={expr} \
             must be a finite integer (supported values: {supported})"
        )));
    }
    let Some((_, raw)) = instance_params
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(param))
    else {
        return Ok((default, false));
    };
    let supported = allowed
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if !raw.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance selector {param}={raw} \
             must be a finite numeric selector (supported values: {supported})"
        )));
    }
    let rounded = (*raw + 0.5).floor();
    if !rounded.is_finite() || rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} instance selector {param}={raw} \
             rounds outside the finite integer range (supported values: {supported})"
        )));
    }
    let value = rounded as i32;
    if allowed.contains(&value) {
        Ok((value, true))
    } else {
        Ok((default, true))
    }
}

pub(super) const B3SOI_DEBUG_SUPPORTED: &str = "-1 or any non-negative 32-bit integer";

pub(super) fn native_b3soi_debug_mod(
    element_name: &str,
    family: &str,
    instance_params: &[(String, f64)],
    deferred_params: &[(String, String)],
) -> Result<Option<i32>, SimulationError> {
    note_instance_param_read("DEBUG");
    for (name, expr) in deferred_params {
        if name.eq_ignore_ascii_case("DEBUG") {
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native {family} instance selector DEBUG={expr} \
                 must be a finite integer (supported values: {B3SOI_DEBUG_SUPPORTED})"
            )));
        }
    }

    let mut debug_mod = None;
    for (_, raw) in instance_params
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("DEBUG"))
    {
        if !raw.is_finite() || raw.trunc() != *raw || *raw < -1.0 || *raw > f64::from(i32::MAX) {
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native {family} instance selector DEBUG={raw} \
                 must be a finite integer in the supported range ({B3SOI_DEBUG_SUPPORTED})"
            )));
        }
        if debug_mod.is_none() {
            debug_mod = Some(*raw as i32);
        }
    }
    Ok(debug_mod)
}

pub(super) fn checked_integer_model_level(
    device_kind: &str,
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<Option<i32>, SimulationError> {
    for (name, expr) in expr_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "{device_kind} '{element_name}': model '{model}' has unresolved LEVEL={expr}; LEVEL selectors must be finite numeric literals representing finite integers"
            )));
        }
    }
    for (name, value) in string_params {
        if name.eq_ignore_ascii_case("LEVEL") {
            return Err(SimulationError::Circuit(format!(
                "{device_kind} '{element_name}': model '{model}' has non-numeric LEVEL=\"{value}\"; LEVEL selectors must be finite numeric literals representing finite integers"
            )));
        }
    }

    let Some(level) = params.get("LEVEL").copied() else {
        return Ok(None);
    };

    let rounded = level.round();
    if !level.is_finite() || (level - rounded).abs() > 1e-9 {
        return Err(SimulationError::Circuit(format!(
            "{device_kind} '{element_name}': model '{model}' has invalid LEVEL={level}; LEVEL selectors must be finite numeric literals representing finite integers"
        )));
    }

    Ok(Some(rounded as i32))
}

pub(super) fn reject_deferred_native_mos_model_params(
    element_name: &str,
    model: &str,
    family: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<(), SimulationError> {
    if let Some((name, expr)) = expr_params.first() {
        let param = name.to_ascii_uppercase();
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} model '{model}' uses unresolved model parameter {param}={expr}; \
             native {family} model parameters must be finite numeric literals"
        )));
    }
    for (name, value) in string_params {
        let param = name.to_ascii_uppercase();
        if matches!(param.as_str(), "MFG" | "VENDOR" | "PN" | "TYPE") {
            // Part annotations (LTspice's VDMOS catalog writes `mfg=`) name
            // the part. They have no electrical meaning and ngspice ignores
            // them, so accepting one must not alter the compact model.
            continue;
        }
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native {family} model '{model}' uses non-numeric model parameter {param}=\"{value}\"; \
             native {family} model parameters must be finite numeric literals"
        )));
    }
    for (name, value) in params {
        if !value.is_finite() {
            let param = name.to_ascii_uppercase();
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native {family} model '{model}' uses non-finite model parameter {param}={value}; \
                 native {family} model parameters must be finite numeric literals"
            )));
        }
    }

    Ok(())
}

/// Convert the SI concentration spellings accepted by the Berkeley model
/// readers to their internal cm^-3 units. Apply each parser's threshold to
/// individual coefficients before size binning, never to a combined value.
pub(super) fn normalize_bsim_doping(
    params: &mut HashMap<String, f64>,
    level: i32,
    dialect: SpiceDialect,
) {
    if dialect == SpiceDialect::Xyce {
        return;
    }
    let mut convert = |names: &[&str], threshold| {
        for &name in names {
            if let Some(value) = params.get_mut(name)
                && *value > threshold
            {
                *value *= 1e-6;
            }
        }
    };
    match level {
        7 | 8 | 49 => {
            convert(&["NCH", "LNCH", "WNCH", "PNCH"], 1e20);
            // b3mpar.c uses a distinct cutoff for the unbinned gate term.
            convert(&["NGATE"], 1.000001e24);
            convert(&["LNGATE", "WNGATE", "PNGATE"], 1e23);
        }
        14 | 54 => {
            convert(&["NDEP", "LNDEP", "WNDEP", "PNDEP"], 1e20);
            convert(&["NSD", "LNSD", "WNSD", "PNSD"], 1e23);
            convert(&["NGATE", "LNGATE", "WNGATE", "PNGATE"], 1e23);
        }
        55..=57 => {
            // BSIM3SOI DD/FD/PD leave their bin coefficients untouched.
            convert(&["NCH"], 1e20);
            convert(&["NGATE"], 1e23);
        }
        _ => {} // Xyce LEVEL=9/10 take the card literally.
    }
}

pub(super) fn native_bsimsoi_model_params_upper_map(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<HashMap<String, f64>, SimulationError> {
    let mut resolved = params.clone();

    if let Some((name, expr)) = expr_params.first() {
        let param = name.to_ascii_uppercase();
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native BSIMSOI model '{model}' uses unresolved model parameter {param}={expr}; \
             native BSIMSOI model parameters must be finite numeric literals, except VERSION=3.2 metadata"
        )));
    }

    for (name, value) in string_params {
        let param = name.to_ascii_uppercase();
        if param == "VERSION" {
            let version = parse_dotted_version_metadata(value).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "MOSFET '{element_name}': native BSIMSOI model '{model}' has invalid VERSION=\"{value}\"; \
                     the qualified BSIM3-SOI route requires VERSION=3.2"
                ))
            })?;
            if (version - 3.2).abs() > f64::EPSILON * 8.0 {
                return Err(SimulationError::Circuit(format!(
                    "MOSFET '{element_name}': native BSIMSOI model '{model}' requests unsupported VERSION=\"{value}\"; \
                     the qualified BSIM3-SOI route requires VERSION=3.2"
                )));
            }
            resolved.insert(param, version);
            continue;
        }

        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native BSIMSOI model '{model}' uses non-numeric model parameter {param}=\"{value}\"; \
             native BSIMSOI model parameters must be finite numeric literals, except VERSION=3.2 metadata"
        )));
    }

    for (name, value) in &resolved {
        if !value.is_finite() {
            let param = name.to_ascii_uppercase();
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native BSIMSOI model '{model}' uses non-finite model parameter {param}={value}; \
                 native BSIMSOI model parameters must be finite numeric literals"
            )));
        }
    }

    Ok(resolved)
}

pub(super) fn native_bsim3_model_params_upper_map(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<HashMap<String, f64>, SimulationError> {
    let mut resolved = params.clone();

    if let Some((name, expr)) = expr_params.first() {
        let param = name.to_ascii_uppercase();
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native BSIM3 model '{model}' uses unresolved model parameter {param}={expr}; \
             native BSIM3 model parameters must be finite numeric literals, except dotted VERSION metadata"
        )));
    }

    for (name, value) in string_params {
        let param = name.to_ascii_uppercase();
        if param == "VERSION" {
            let version = parse_dotted_version_metadata(value).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "MOSFET '{element_name}': native BSIM3 model '{model}' has invalid VERSION=\"{value}\"; \
                     VERSION metadata must be a dotted numeric version such as 3.3.0"
                ))
            })?;
            resolved.insert(param, version);
            continue;
        }

        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native BSIM3 model '{model}' uses non-numeric model parameter {param}=\"{value}\"; \
             native BSIM3 model parameters must be finite numeric literals, except dotted VERSION metadata"
        )));
    }

    for (name, value) in &resolved {
        if !value.is_finite() {
            let param = name.to_ascii_uppercase();
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native BSIM3 model '{model}' uses non-finite model parameter {param}={value}; \
                 native BSIM3 model parameters must be finite numeric literals"
            )));
        }
    }

    Ok(resolved)
}

pub(super) fn native_bsim4_model_params_upper_map(
    element_name: &str,
    model: &str,
    params: &HashMap<String, f64>,
    expr_params: &[(String, String)],
    string_params: &[(String, String)],
) -> Result<HashMap<String, f64>, SimulationError> {
    let mut resolved = params.clone();

    if let Some((name, expr)) = expr_params.first() {
        let param = name.to_ascii_uppercase();
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native BSIM4 model '{model}' uses unresolved model parameter {param}={expr}; \
             native BSIM4 model parameters must be finite numeric literals, except dotted VERSION metadata"
        )));
    }

    for (name, value) in string_params {
        let param = name.to_ascii_uppercase();
        if param == "VERSION" {
            let version = parse_dotted_version_metadata(value).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "MOSFET '{element_name}': native BSIM4 model '{model}' has invalid VERSION=\"{value}\"; \
                     VERSION metadata must be a dotted numeric version such as 4.6.1"
                ))
            })?;
            resolved.insert(param, version);
            continue;
        }

        return Err(SimulationError::Circuit(format!(
            "MOSFET '{element_name}': native BSIM4 model '{model}' uses non-numeric model parameter {param}=\"{value}\"; \
             native BSIM4 model parameters must be finite numeric literals, except dotted VERSION metadata"
        )));
    }

    for (name, value) in &resolved {
        if !value.is_finite() {
            let param = name.to_ascii_uppercase();
            return Err(SimulationError::Circuit(format!(
                "MOSFET '{element_name}': native BSIM4 model '{model}' uses non-finite model parameter {param}={value}; \
                 native BSIM4 model parameters must be finite numeric literals"
            )));
        }
    }

    Ok(resolved)
}

/// Report topology diagnostics and return their typed DC severity, with the
/// nodes still to warn about.
///
/// Two independent questions are asked here. Xyce's device count supplies
/// the "connected to only 1 device Terminal" notice, which is a wiring-mistake
/// heuristic. [`analyze_dc_ground_paths`] answers the separate question of
/// whether anything determines a node's DC voltage. Every such node is worth
/// a warning, which waits until the build has tied the isolated parts. The
/// typed result separately identifies current-driven floating components
/// that the operating point must refuse. One walk over the
/// elements answers both; only a deck with a global shunt, which skips the
/// DC question, asks the Xyce analysis for its count.
///
/// [`analyze_dc_ground_paths`]: crate::netlist::analyze_dc_ground_paths
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_floating_nodes(
    engine: &Engine,
    flat_elements: &[crate::netlist::Element],
    has_global_rshunt: bool,
    capacitor_ic_mode: crate::netlist::CapacitorIcDcMode,
    inductor_ic_enforced: bool,
    reference: Option<&str>,
    module_conduction: &dyn Fn(
        &crate::netlist::Element,
    ) -> Option<crate::netlist::ModuleDcConduction>,
    code_model_nodes: &CodeModelNodes,
) -> (crate::netlist::DcGroundPathDiagnostics, Vec<String>) {
    let report = !topology_already_reported();
    let warn_one_device_nodes = |nodes: Vec<String>| {
        for node in nodes {
            let warning = format!("Voltage Node ({node}) connected to only 1 device Terminal");
            if engine.first_wiring_warning(&warning) {
                log::warn!("{warning}");
            }
        }
    };

    if has_global_rshunt {
        if report && let Ok(diagnostics) = crate::netlist::analyze_xyce_connectivity(flat_elements)
        {
            warn_one_device_nodes(diagnostics.one_device_terminal_nodes);
        }
        // RSHUNT is an authored conducting path from every electrical node to
        // ground. Lead-count diagnostics remain useful, but a no-DC-path
        // warning or fatal subset would contradict the installed circuit.
        return (
            crate::netlist::DcGroundPathDiagnostics {
                analysis_complete: true,
                ..Default::default()
            },
            Vec::new(),
        );
    }

    // An unanalyzable topology yields no nodes rather than a guess, leaving
    // every analysis free to run exactly as it did before.
    let Ok(mut diagnostics) = crate::netlist::analyze_dc_ground_paths_with_ic_modes(
        flat_elements,
        capacitor_ic_mode,
        inductor_ic_enforced,
        reference,
        module_conduction,
        report,
    ) else {
        return Default::default();
    };
    let mut unreported = Vec::new();
    if report {
        warn_one_device_nodes(
            diagnostics
                .one_device_terminal_nodes
                .take()
                .unwrap_or_default(),
        );
        let accounted = code_model_nodes.accounted_floating_nodes(&diagnostics);
        unreported.extend(
            diagnostics
                .reported_no_dc_path_nodes()
                .filter(|node| !accounted.contains(*node))
                .map(str::to_owned),
        );
    }
    (diagnostics, unreported)
}

/// The components of nodes the initial-condition solve leaves unset: those
/// no element connects to ground once every winding holds its `IC=` current.
/// `None` when no winding has an IC, or a global shunt sets every node.
///
/// The build's own walk shorts a winding whose IC holds only at the
/// transient operating point, so for those dialects (`walk_again`) the
/// windings are opened in a walk of their own. Xyce enforces winding ICs in
/// every operating point and ngspice only those it holds, both of which the
/// build's walk already opens. Only the components the walk is sure of are
/// kept, and none a compiled module's terminal reaches.
#[allow(clippy::too_many_arguments)]
pub(super) fn ic_solve_unset_components(
    flat_elements: &[crate::netlist::Element],
    build_walk: &crate::netlist::DcGroundPathDiagnostics,
    has_global_rshunt: bool,
    capacitor_ic_mode: crate::netlist::CapacitorIcDcMode,
    walk_again: bool,
    reference: Option<&str>,
    module_conduction: &dyn Fn(
        &crate::netlist::Element,
    ) -> Option<crate::netlist::ModuleDcConduction>,
) -> Option<Vec<Vec<String>>> {
    let winding_ic = flat_elements.iter().any(|element| {
        matches!(
            element.kind,
            ElementKind::Inductor {
                initial_current: Some(_),
                ..
            }
        )
    });
    if !winding_ic || has_global_rshunt {
        return None;
    }
    let own_walk;
    let walk = if walk_again {
        own_walk = crate::netlist::analyze_dc_ground_paths_with_ic_modes(
            flat_elements,
            capacitor_ic_mode,
            true,
            reference,
            module_conduction,
            false,
        )
        .ok()?;
        &own_walk
    } else {
        build_walk
    };
    Some(
        walk.floating_components
            .iter()
            .zip(&walk.floating_component_is_certain)
            .zip(&walk.floating_component_has_module_terminal)
            .filter(|((_, certain), module)| **certain && !**module)
            .map(|((nodes, _), _)| nodes.clone())
            .collect(),
    )
}

/// What the code models' port types say about nodes the DC walk cannot see
/// through: the walk leaves every XSPICE terminal undecided, so it reports a
/// node a code model's voltage output drives, and a digital net, as lacking a
/// DC path.
///
/// Only the no-DC-path warning reads this. The engine's floating components
/// are the walk's own.
#[derive(Debug, Default)]
pub(super) struct CodeModelNodes {
    /// Nodes on a single-ended voltage output (`dac_bridge`'s, `gain`'s, any
    /// code model's `v` output), which drives them from ground.
    voltage_driven: BTreeSet<String>,
    /// Nodes only event ports (digital or real) reach: event nets, which
    /// carry no voltage.
    event_only: BTreeSet<String>,
}

impl CodeModelNodes {
    /// Classify every code-model terminal by the port type it resolves to:
    /// an explicit `%` type, else the port's default. A node any other
    /// element or analog port reaches is not an event net.
    pub(super) fn classify(
        netlist: &Netlist,
        registry: &crate::xspice::CodeModelRegistry,
        flat_elements: &[crate::netlist::Element],
    ) -> Self {
        let mut nodes = Self::default();
        // Without a code model no node is driven by one or event-only, and a
        // flat deck's tens of thousands of analog nodes need not be collected.
        if !flat_elements
            .iter()
            .any(|element| matches!(element.kind, ElementKind::Xspice { .. }))
        {
            return nodes;
        }
        let mut event = BTreeSet::new();
        let mut analog = BTreeSet::new();
        for element in flat_elements {
            let ElementKind::Xspice { model, ports, .. } = &element.kind else {
                analog.extend(element.nodes.iter().map(|node| node.to_ascii_uppercase()));
                continue;
            };
            let model_type = find_model_def(netlist, model)
                .map_or(model.as_str(), |definition| definition.model_type.as_str());
            let Some(code_model) = registry.get(model_type) else {
                for port in ports {
                    analog.extend(
                        port.node_names()
                            .iter()
                            .map(|node| node.to_ascii_uppercase()),
                    );
                }
                continue;
            };
            let mut specs = code_model.ports().iter();
            for port in ports {
                let names = port.node_names();
                let names = names.iter().map(|node| node.to_ascii_uppercase());
                let Some(spec) = specs.next() else {
                    analog.extend(names);
                    continue;
                };
                let port_type = super::xspice_ports::explicit_xspice_port_type(port)
                    .unwrap_or(spec.default_type);
                if port_type.is_event_driven() {
                    event.extend(names);
                } else if spec.direction == crate::xspice::PortDirection::Out
                    && port_type == crate::xspice::PortType::Voltage
                {
                    nodes.voltage_driven.extend(names.clone());
                    analog.extend(names);
                } else {
                    analog.extend(names);
                }
            }
        }
        nodes.event_only = event.difference(&analog).cloned().collect();
        nodes
    }

    /// The no-DC-path nodes the code models account for: event nets, and
    /// every node of a floating component a voltage output drives.
    fn accounted_floating_nodes(
        &self,
        diagnostics: &crate::netlist::DcGroundPathDiagnostics,
    ) -> BTreeSet<String> {
        let mut accounted: BTreeSet<String> = diagnostics
            .no_dc_path_nodes
            .iter()
            .filter(|node| self.event_only.contains(*node))
            .cloned()
            .collect();
        for component in &diagnostics.floating_components {
            if component
                .iter()
                .any(|node| self.voltage_driven.contains(node))
            {
                accounted.extend(component.iter().cloned());
            }
        }
        accounted
    }
}

/// Whether every branch of a floating component tolerates a common-mode
/// shift. An independent source fixes a voltage difference, as does a
/// winding at bias unless a current IC opens it.
pub(super) fn passive_floating_components(
    circuit: &CircuitData,
    flat_elements: &[crate::netlist::Element],
    components: &[Vec<String>],
) -> Vec<bool> {
    if components.is_empty() {
        return Vec::new();
    }
    let mut touched_by_other = vec![false; circuit.num_nodes() + 1];
    for element in flat_elements {
        if matches!(
            element.kind,
            ElementKind::Resistor { .. }
                | ElementKind::Capacitor { .. }
                | ElementKind::VoltageSource(_)
                | ElementKind::Inductor {
                    initial_current: None,
                    ..
                }
        ) {
            continue;
        }
        for node in &element.nodes {
            if let Some(slot) = circuit
                .get_node_by_name(node)
                .and_then(|id| touched_by_other.get_mut(id))
            {
                *slot = true;
            }
        }
    }
    components
        .iter()
        .map(|nodes| {
            nodes.iter().all(|node| {
                circuit
                    .get_node_by_name(node)
                    .is_some_and(|id| !touched_by_other.get(id).copied().unwrap_or(true))
            })
        })
        .collect()
}

thread_local! {
    /// Set while a circuit is rebuilt from a deck whose build has already
    /// reported its topology, so the rebuild does not report it again.
    static TOPOLOGY_ALREADY_REPORTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `build`, a second build of a deck whose first build has already
/// reported its topology warnings, without reporting them again.
///
/// A run's result topology fingerprint rebuilds the circuit after the
/// analysis, and every topology warning used to print twice.
pub(crate) fn without_repeated_topology_reports<T>(build: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            TOPOLOGY_ALREADY_REPORTED.set(self.0);
        }
    }
    let _restore = Restore(TOPOLOGY_ALREADY_REPORTED.replace(true));
    build()
}

/// Whether this build repeats one whose topology warnings (no DC path, a
/// startup card's undefined node) were already reported.
pub(super) fn topology_already_reported() -> bool {
    TOPOLOGY_ALREADY_REPORTED.get()
}

/// Diagnostic descriptor for well-known MOS model levels, as the deck's
/// dialect reads them.
pub(super) fn mos_level_descriptor(level: i32, spice_dialect: SpiceDialect) -> String {
    match level {
        level if selects_ekv26(spice_dialect, level) => format!("LEVEL={level} (EKV 2.6)"),
        3 => "LEVEL=3 (MOS3)".to_string(),
        8 | 49 | 53 => format!("LEVEL={level} (BSIM3v3)"),
        9 => "LEVEL=9 (ngspice MOS9 / Xyce BSIM3)".to_string(),
        14 | 54 => format!("LEVEL={level} (BSIM4)"),
        18 => "LEVEL=18 (VDMOS)".to_string(),
        58 => "LEVEL=58 (ngspice B4SOI)".to_string(),
        61 | 68 => format!("LEVEL={level} (HiSIM2)"),
        62 | 73 => format!("LEVEL={level} (HiSIM_HV)"),
        70 => "LEVEL=70 (B4SOI 4.6)".to_string(),
        77 => "LEVEL=77 (BSIM6)".to_string(),
        102 => "LEVEL=102 (PSP102)".to_string(),
        103 => "LEVEL=103 (PSP103)".to_string(),
        107 => "LEVEL=107 (BSIM-CMG 107)".to_string(),
        108 => "LEVEL=108 (BSIM-CMG 108)".to_string(),
        109 => "LEVEL=109 (BSIM-CMG 109)".to_string(),
        110 => "LEVEL=110 (BSIM-CMG 110)".to_string(),
        111 => "LEVEL=111 (BSIM-CMG 111.2.1)".to_string(),
        301 => "LEVEL=301 (EKV3)".to_string(),
        1031 => "LEVEL=1031 (PSP103 thermal)".to_string(),
        2000 => "LEVEL=2000 (MVS 2.0.0 ETSOI)".to_string(),
        2001 => "LEVEL=2001 (MVS 2.0.0 HEMT)".to_string(),
        2002 => "LEVEL=2002 (MVSG 1.1.0)".to_string(),
        70450 => "LEVEL=70450 (B4SOI 4.5)".to_string(),
        70470 => "LEVEL=70470 (B4SOI 4.7)".to_string(),
        10240 => "LEVEL=10240 (L-UTSOI)".to_string(),
        _ => format!("LEVEL={level}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn diode_params(entries: &[(&str, f64)]) -> HashMap<String, f64> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_string(), *value))
            .collect()
    }

    #[test]
    fn diode_policy_accepts_xyce_level2_native_subset() {
        let params = diode_params(&[
            ("LEVEL", 2.0),
            ("IS", 1.0e-18),
            ("N", 1.0),
            ("T_MEASURED", 27.0),
        ]);

        validate_diode_model_level("D1", "DXX", &params, &[], &[], false)
            .expect("Xyce/HSPICE diode LEVEL=2 with native params and aliases is supported");
    }

    /// LEVEL=3 carries the full ngspice geometric parameter set, so unlike
    /// LEVEL=2 it is not gated on a native-subset check.
    #[test]
    fn diode_policy_accepts_ngspice_level3_with_its_geometric_parameters() {
        let params = diode_params(&[
            ("LEVEL", 3.0),
            ("IS", 2.2959e-7),
            ("JSW", 2.1207e-13),
            ("JTUN", 1.1223e-5),
            ("NTUN", 10.0),
            ("TLEV", 1.0),
            ("TLEVC", 1.0),
            ("CTA", 9.438e-4),
        ]);

        validate_diode_model_level("D1", "NP_3P3", &params, &[], &[], false)
            .expect("ngspice diode LEVEL=3 is supported");
    }

    #[test]
    fn diode_policy_still_rejects_an_unimplemented_level() {
        let params = diode_params(&[("LEVEL", 9.0)]);

        let err = validate_diode_model_level("D1", "DXX", &params, &[], &[], false)
            .expect_err("an unknown diode level fails closed");
        let message = err.to_string();
        assert!(message.contains("LEVEL=9"), "unexpected error: {message}");
        assert!(
            message.contains("ngspice LEVEL=3"),
            "the diagnostic must list what is supported: {message}"
        );
    }

    #[test]
    fn diode_policy_rejects_xyce_level2_outside_native_subset() {
        let params = diode_params(&[("LEVEL", 2.0), ("IRF", 1.0)]);

        let err = validate_diode_model_level("D1", "DXX", &params, &[], &[], false)
            .expect_err("unsupported Xyce/HSPICE LEVEL=2 diode params fail closed");
        assert!(
            err.to_string().contains("native diode parameter subset"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bjt_policy_rejects_redundant_aliases_before_model_construction() {
        let params = diode_params(&[("VAF", 50.0), ("VBF", 75.0)]);

        let err = validate_bjt_model_level(
            "Q1",
            "QMOD",
            SpiceDialect::Ngspice,
            &params,
            &[],
            &[],
            false,
        )
        .expect_err("Xyce rejects multiple names for one BJT model quantity");
        let message = err.to_string();
        assert!(
            message.contains("forward Early voltage"),
            "unexpected error: {message}"
        );
        assert!(message.contains("VAF, VBF"), "unexpected error: {message}");
        assert!(
            message.contains("VAF, VA, VBF"),
            "the diagnostic must identify the complete alias family: {message}"
        );
    }

    /// The Best dialect runs LEVEL 5 and 55 on EKV 2.6, so its list of native
    /// levels names neither; the ngspice and Xyce dialects run them natively.
    #[test]
    fn the_native_mos_levels_follow_the_dialect() {
        let best = native_mos_levels(SpiceDialect::BestAvailable);
        assert!(!best.contains("BSIM2") && !best.contains("55"), "{best}");
        for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
            let levels = native_mos_levels(dialect);
            assert!(
                levels.contains("4 and 5 (BSIM1 and BSIM2)")
                    && levels.contains("10, 55, 56 and 57 (BSIM-SOI)"),
                "{dialect:?}: {levels}"
            );
        }
    }

    #[test]
    fn native_bsimsoi_version_metadata_is_resolved_only_for_the_qualified_version() {
        let params = diode_params(&[("LEVEL", 10.0)]);
        let resolved = native_bsimsoi_model_params_upper_map(
            "M1",
            "NSOI",
            &params,
            &[],
            &[("VERSION".to_string(), "3.2".to_string())],
        )
        .expect("VERSION=3.2 dotted metadata is part of the qualified route");
        assert_eq!(resolved.get("VERSION"), Some(&3.2));

        for version in ["4.0", "3.2.1", "latest"] {
            let error = native_bsimsoi_model_params_upper_map(
                "M1",
                "NSOI",
                &params,
                &[],
                &[("VERSION".to_string(), version.to_string())],
            )
            .expect_err("unqualified BSIMSOI version metadata must fail closed");
            let message = error.to_string();
            assert!(message.contains("VERSION"), "{message}");
            assert!(message.contains("requires VERSION=3.2"), "{message}");
        }
    }
}
