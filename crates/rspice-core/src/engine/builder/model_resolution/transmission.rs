use super::*;

const TXL_MIN_INDUCTANCE: f64 = 1.0e-12;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::engine::builder) enum TransmissionLineModelKind {
    #[default]
    Ltra,
    Txl,
}

/// Authoritative native scalar-LTRA model class.
///
/// Keep this classification exact: RLGC values are per-unit-length physical
/// parameters, so an absolute epsilon cannot decide whether authored shunt
/// conductance is negligible over an arbitrary line length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine::builder) enum LtraModelClass {
    /// Finite-length RLC or lossless LC line (`L > 0`, `C > 0`, `G = 0`).
    RlcLc,
    /// Finite-length RC diffusion line (`R > 0`, `C > 0`, `L = G = 0`).
    Rc,
    /// Finite-length memoryless RG line (`R > 0`, `G > 0`, `L = C = 0`).
    ///
    /// With no reactance the line's ABCD parameters are real constants, so
    /// one frequency-independent two-port describes it in DC, AC, transient
    /// and every periodic analysis. This is the only nonzero-`G` line ngspice
    /// and Xyce implement; RLGC with `G != 0` stays rejected.
    Rg,
    /// Xyce's exact `LEN=0` RC/RG ideal-through special case.
    ZeroLengthThrough,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::engine::builder) enum LtraInterpolationMode {
    Linear,
    // Ngspice's no-flag setup uses quadratic unless global LTRA history
    // compaction is enabled.
    #[default]
    Quadratic,
    Mixed,
}

#[derive(Debug, Clone, Copy, Default)]
pub(in crate::engine::builder) struct TransmissionLineModelParams {
    pub(in crate::engine::builder) kind: TransmissionLineModelKind,
    pub(in crate::engine::builder) ltra_class: Option<LtraModelClass>,
    pub(in crate::engine::builder) z0: Option<f64>,
    pub(in crate::engine::builder) td: Option<f64>,
    pub(in crate::engine::builder) freq: Option<f64>,
    pub(in crate::engine::builder) nl: Option<f64>,
    pub(in crate::engine::builder) r: Option<f64>,
    pub(in crate::engine::builder) l: Option<f64>,
    pub(in crate::engine::builder) g: Option<f64>,
    pub(in crate::engine::builder) c: Option<f64>,
    pub(in crate::engine::builder) len: Option<f64>,
    pub(in crate::engine::builder) alpha: Option<f64>,
    pub(in crate::engine::builder) atten: Option<f64>,
    pub(in crate::engine::builder) rel: Option<f64>,
    pub(in crate::engine::builder) abs: Option<f64>,
    pub(in crate::engine::builder) compactrel: Option<f64>,
    pub(in crate::engine::builder) compactabs: Option<f64>,
    pub(in crate::engine::builder) ltra_interpolation: LtraInterpolationMode,
    pub(in crate::engine::builder) ltra_step_limit: bool,
    pub(in crate::engine::builder) ltra_trunc_dont_cut: bool,
}

impl TransmissionLineModelParams {
    #[inline]
    pub(in crate::engine::builder) fn is_txl(self) -> bool {
        self.kind == TransmissionLineModelKind::Txl
    }

    #[inline]
    pub(in crate::engine::builder) fn uses_txl_lossless_branch(self) -> bool {
        if self.kind != TransmissionLineModelKind::Txl {
            return false;
        }

        let (Some(r), Some(l)) = (self.r, self.l) else {
            return false;
        };
        if !r.is_finite() || !l.is_finite() || l <= 0.0 {
            return false;
        }

        let g = self.g.unwrap_or(0.0);
        g.is_finite() && g < 1.0e-2 && r / l < 5.0e5
    }

    /// Return whether this is one of Xyce's zero-length LTRA special cases.
    ///
    /// Xyce accepts an RC line (`R > 0`, `C > 0`) or an RG line (`R > 0`,
    /// `G > 0`) with `LEN=0`.  Both reduce exactly to an ideal through
    /// connection; they are not finite-length distributed-RLC models and
    /// must therefore bypass the delayed-wave kernel entirely.
    #[inline]
    pub(in crate::engine::builder) fn is_zero_length_rc_rg(self) -> bool {
        self.kind == TransmissionLineModelKind::Ltra
            && self.ltra_class == Some(LtraModelClass::ZeroLengthThrough)
    }

    /// Return whether this is the finite-length RC special case implemented
    /// by the native scalar LTRA convolution runtime.
    #[inline]
    pub(in crate::engine::builder) fn is_finite_rc(self) -> bool {
        self.kind == TransmissionLineModelKind::Ltra && self.ltra_class == Some(LtraModelClass::Rc)
    }

    /// Return whether this is the finite-length memoryless RG special case.
    #[inline]
    pub(in crate::engine::builder) fn is_finite_rg(self) -> bool {
        self.kind == TransmissionLineModelKind::Ltra && self.ltra_class == Some(LtraModelClass::Rg)
    }
}

fn resolve_ltra_interpolation_mode(params: &[(String, f64)]) -> LtraInterpolationMode {
    let mut mode = LtraInterpolationMode::default();
    for (name, value) in params {
        if !value.is_finite() || *value == 0.0 {
            continue;
        }

        if name.eq_ignore_ascii_case("LININTERP") {
            mode = LtraInterpolationMode::Linear;
        } else if name.eq_ignore_ascii_case("QUADINTERP") {
            mode = LtraInterpolationMode::Quadratic;
        } else if name.eq_ignore_ascii_case("MIXEDINTERP") {
            mode = LtraInterpolationMode::Mixed;
        }
    }
    mode
}

fn enabled_model_flag(params: &[(String, f64)], name: &str) -> bool {
    params
        .iter()
        .rev()
        .find(|(param_name, _)| param_name.eq_ignore_ascii_case(name))
        .is_some_and(|(_, value)| value.is_finite() && *value != 0.0)
}

fn canonical_ltra_primary_parameter(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("R") || name.eq_ignore_ascii_case("R0") {
        Some("R")
    } else if name.eq_ignore_ascii_case("L") || name.eq_ignore_ascii_case("L0") {
        Some("L")
    } else if name.eq_ignore_ascii_case("G") || name.eq_ignore_ascii_case("G0") {
        Some("G")
    } else if name.eq_ignore_ascii_case("C") || name.eq_ignore_ascii_case("C0") {
        Some("C")
    } else if name.eq_ignore_ascii_case("LEN") || name.eq_ignore_ascii_case("LENGTH") {
        Some("LEN")
    } else {
        None
    }
}

fn validate_ltra_primary_parameter_uniqueness(
    model_name: &str,
    params: &[(String, f64)],
) -> Result<(), SimulationError> {
    let mut seen = std::collections::BTreeMap::<&'static str, &str>::new();
    for (name, _) in params {
        let Some(canonical) = canonical_ltra_primary_parameter(name) else {
            continue;
        };
        if let Some(previous) = seen.insert(canonical, name) {
            return Err(SimulationError::Circuit(format!(
                "LTRA model '{}' specifies {} more than once via '{}' and '{}'",
                model_name, canonical, previous, name
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub(in crate::engine::builder) struct CplModelParams {
    pub(in crate::engine::builder) r: Vec<Vec<f64>>,
    pub(in crate::engine::builder) l: Vec<Vec<f64>>,
    pub(in crate::engine::builder) c: Vec<Vec<f64>>,
    pub(in crate::engine::builder) g: Vec<Vec<f64>>,
    pub(in crate::engine::builder) length: f64,
    /// True when the authored matrices, before the transient kernel's
    /// numerical R floor is applied, describe a physically lossless line.
    pub(in crate::engine::builder) exact_lossless_frequency_model: bool,
}

pub(in crate::engine::builder) const CPL_MIN_SERIES_RESISTANCE_PER_LENGTH: f64 = 1.0e-4;

pub(in crate::engine::builder) fn resolve_tline_model_params(
    netlist: &Netlist,
    model_name: &str,
) -> Result<Option<TransmissionLineModelParams>, SimulationError> {
    let model = netlist
        .models
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(model_name));
    let Some(model) = model else {
        return Ok(None);
    };
    tline_model_params(model_name, &model.model_type, &model.params).map(Some)
}

/// The line a model card of `model_type` (LTRA or TXL) with `params`
/// describes, as `model_name`.
pub(in crate::engine::builder) fn tline_model_params(
    model_name: &str,
    model_type: &str,
    model_params: &[(String, f64)],
) -> Result<TransmissionLineModelParams, SimulationError> {
    let step_limit = enabled_model_flag(model_params, "STEPLIMIT");
    let no_step_limit = enabled_model_flag(model_params, "NOSTEPLIMIT");
    let mut params = TransmissionLineModelParams {
        kind: if model_type.eq_ignore_ascii_case("TXL") {
            TransmissionLineModelKind::Txl
        } else {
            TransmissionLineModelKind::Ltra
        },
        ltra_class: None,
        z0: model_param(model_params, &["Z0", "ZO"]),
        td: model_param(model_params, &["TD", "TDELAY"]),
        freq: model_param(model_params, &["F", "FREQ"]),
        nl: model_param(model_params, &["NL"]),
        r: model_param(model_params, &["R", "R0"]),
        l: model_param(model_params, &["L", "L0"]),
        g: model_param(model_params, &["G", "G0"]),
        c: model_param(model_params, &["C", "C0"]),
        len: model_param(model_params, &["LEN", "LENGTH"]),
        alpha: model_param(model_params, &["ALPHA"]),
        atten: model_param(model_params, &["ATTEN", "ATTENDB", "LOSSDB"]),
        rel: model_param(model_params, &["REL", "RELTOL"]),
        abs: model_param(model_params, &["ABS", "ABSTOL"]),
        compactrel: model_param(model_params, &["COMPACTREL"]),
        compactabs: model_param(model_params, &["COMPACTABS"]),
        ltra_interpolation: resolve_ltra_interpolation_mode(model_params),
        ltra_step_limit: step_limit || !no_step_limit,
        ltra_trunc_dont_cut: enabled_model_flag(model_params, "TRUNCDONTCUT"),
    };

    if params.kind == TransmissionLineModelKind::Txl {
        params = finalize_txl_model_params(model_name, params)?;
    } else {
        validate_ltra_primary_parameter_uniqueness(model_name, model_params)?;
        params = finalize_ltra_model_params(model_name, params)?;
    }

    let l = params.l;
    let c = params.c;
    let len = params.len;

    if params.z0.is_none()
        && let (Some(l), Some(c)) = (l, c)
        && l > 0.0
        && c > 0.0
    {
        params.z0 = Some((l / c).sqrt());
    }

    if params.td.is_none()
        && let (Some(f), Some(nl)) = (params.freq, params.nl)
        && f > 0.0
    {
        params.td = Some(nl / f);
    }

    if params.td.is_none()
        && let (Some(l), Some(c), Some(len)) = (l, c, len)
        && l > 0.0
        && c > 0.0
        && len > 0.0
    {
        params.td = Some(len * (l * c).sqrt());
    }

    Ok(params)
}

/// Validate the exact model-card subset implemented by the native scalar
/// Xyce LTRA runtime before an external regression deck is oracle-qualified.
/// Whether a model-backed LTRA element is supported by the native runtime.
///
/// A deck-validation probe: answers "can this model card be run?" without
/// building or solving the circuit, so a caller can classify a deck as
/// supported before committing to a run.
pub fn validate_native_xyce_ltra_model_contract(
    netlist: &Netlist,
    model_name: &str,
) -> Result<(), SimulationError> {
    let model = netlist
        .models
        .iter()
        .find(|model| model.name.eq_ignore_ascii_case(model_name))
        .ok_or_else(|| {
            SimulationError::Circuit(format!("LTRA model '{model_name}' is not defined"))
        })?;
    if !model.model_type.eq_ignore_ascii_case("LTRA") {
        return Err(SimulationError::Circuit(format!(
            "transmission-line model '{}' has type '{}', not native scalar LTRA",
            model.name, model.model_type
        )));
    }
    if !model.expr_params.is_empty()
        || !model.string_params.is_empty()
        || !model.string_vector_params.is_empty()
        || !model.real_vector_params.is_empty()
        || !model.real_vector_expr_params.is_empty()
        || !model.integer_vector_params.is_empty()
    {
        return Err(SimulationError::unsupported_capability(
            "device.ltra.model_parameter",
            format!(
                "LTRA model '{}' contains deferred, string, or vector parameters not supported by the native scalar runtime",
                model.name
            ),
        ));
    }

    const SUPPORTED: &[&str] = &[
        "R",
        "L",
        "G",
        "G0",
        "C",
        "LEN",
        "REL",
        "ABS",
        "STEPLIMIT",
        "NOSTEPLIMIT",
        "LININTERP",
        "QUADINTERP",
        "MIXEDINTERP",
        "COMPACTREL",
        "COMPACTABS",
        "TRUNCDONTCUT",
    ];
    let mut seen = std::collections::BTreeSet::new();
    for (name, value) in &model.params {
        let authored = name.to_ascii_uppercase();
        if !SUPPORTED.contains(&authored.as_str()) {
            return Err(SimulationError::unsupported_capability(
                "device.ltra.model_parameter",
                format!(
                    "LTRA model '{}' uses unsupported parameter '{}'",
                    model.name, name
                ),
            ));
        }
        let canonical = match authored.as_str() {
            "G0" => "G".to_string(),
            "LENGTH" => "LEN".to_string(),
            _ => authored,
        };
        if !seen.insert(canonical) {
            return Err(SimulationError::Circuit(format!(
                "LTRA model '{}' repeats parameter or alias '{}'",
                model.name, name,
            )));
        }
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "LTRA model '{}' has non-finite {}={}",
                model.name, name, value
            )));
        }
    }

    let params = resolve_tline_model_params(netlist, model_name)?.ok_or_else(|| {
        SimulationError::Circuit(format!("LTRA model '{model_name}' is not defined"))
    })?;
    match params.ltra_class {
        Some(
            LtraModelClass::RlcLc
            | LtraModelClass::Rc
            | LtraModelClass::Rg
            | LtraModelClass::ZeroLengthThrough,
        ) => Ok(()),
        None => Err(SimulationError::Circuit(format!(
            "LTRA model '{}' has no classified native scalar semantics",
            model.name
        ))),
    }
}

fn require_txl_param(
    model_name: &str,
    param_name: &str,
    value: Option<f64>,
) -> Result<f64, SimulationError> {
    let value = value.ok_or_else(|| {
        SimulationError::Circuit(format!(
            "TXL model '{}' is missing required {} parameter",
            model_name, param_name
        ))
    })?;
    if !value.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "TXL model '{}' has non-finite {}={}",
            model_name, param_name, value
        )));
    }
    Ok(value)
}

fn validate_optional_ltra_non_negative(
    model_name: &str,
    param_name: &str,
    value: Option<f64>,
) -> Result<(), SimulationError> {
    let Some(value) = value else {
        return Ok(());
    };
    if !value.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "LTRA model '{}' has non-finite {}={}",
            model_name, param_name, value
        )));
    }
    if value < 0.0 {
        return Err(SimulationError::Circuit(format!(
            "LTRA model '{}' has invalid {}={} (must be >= 0)",
            model_name, param_name, value
        )));
    }
    Ok(())
}

fn classify_ltra_model_params(
    model_name: &str,
    params: TransmissionLineModelParams,
) -> Result<LtraModelClass, SimulationError> {
    let len = params.len.ok_or_else(|| {
        SimulationError::Circuit(format!(
            "LTRA model '{}' requires an explicit LEN/LENGTH parameter",
            model_name
        ))
    })?;
    let r = params.r.unwrap_or(0.0);
    let l = params.l.unwrap_or(0.0);
    let g = params.g.unwrap_or(0.0);
    let c = params.c.unwrap_or(0.0);

    let rc = r > 0.0 && c > 0.0 && l == 0.0 && g == 0.0;
    let rg = r > 0.0 && g > 0.0 && l == 0.0 && c == 0.0;
    if len == 0.0 {
        if rc || rg {
            return Ok(LtraModelClass::ZeroLengthThrough);
        }
        return Err(SimulationError::Circuit(format!(
            "LTRA model '{}' has LEN=0 but is not an RC or RG ideal-through special case",
            model_name
        )));
    }

    if g > 0.0 {
        if rg {
            return Ok(LtraModelClass::Rg);
        }
        return Err(SimulationError::unsupported_capability(
            "device.ltra.rlgc_conductance",
            format!(
                "LTRA model '{}' uses finite nonzero G={} together with L or C; neither ngspice nor Xyce defines an RLGC line with shunt conductance, so nonzero G is valid only for a pure RG line with R>0 and L=C=0",
                model_name, g
            ),
        ));
    }
    if l > 0.0 && c > 0.0 {
        return Ok(LtraModelClass::RlcLc);
    }
    if rc {
        return Ok(LtraModelClass::Rc);
    }

    Err(SimulationError::unsupported_capability(
        "device.ltra.rlgc_class",
        format!(
            "LTRA model '{}' has unsupported or ambiguous RLGC combination R={}, L={}, G={}, C={}, LEN={}; expected finite RLC/LC, RC, RG, or LEN=0 RC/RG semantics",
            model_name, r, l, g, c, len
        ),
    ))
}

fn finalize_ltra_model_params(
    model_name: &str,
    mut params: TransmissionLineModelParams,
) -> Result<TransmissionLineModelParams, SimulationError> {
    validate_optional_ltra_non_negative(model_name, "R", params.r)?;
    validate_optional_ltra_non_negative(model_name, "L", params.l)?;
    validate_optional_ltra_non_negative(model_name, "G", params.g)?;
    validate_optional_ltra_non_negative(model_name, "C", params.c)?;
    validate_optional_ltra_non_negative(model_name, "LENGTH", params.len)?;
    validate_optional_ltra_non_negative(model_name, "REL", params.rel)?;
    validate_optional_ltra_non_negative(model_name, "ABS", params.abs)?;
    validate_optional_ltra_non_negative(model_name, "COMPACTREL", params.compactrel)?;
    validate_optional_ltra_non_negative(model_name, "COMPACTABS", params.compactabs)?;

    for (name, value) in [
        ("Z0", params.z0),
        ("TD", params.td),
        ("FREQ", params.freq),
        ("NL", params.nl),
        ("ALPHA", params.alpha),
        ("ATTEN", params.atten),
    ] {
        if value.is_some() {
            return Err(SimulationError::Circuit(format!(
                "LTRA model '{}' uses {} outside the distributed RLGC model contract",
                model_name, name
            )));
        }
    }

    params.ltra_class = Some(classify_ltra_model_params(model_name, params)?);
    Ok(params)
}

fn finalize_txl_model_params(
    model_name: &str,
    mut params: TransmissionLineModelParams,
) -> Result<TransmissionLineModelParams, SimulationError> {
    let r = require_txl_param(model_name, "R", params.r)?;
    let l = require_txl_param(model_name, "L", params.l)?;
    let g = require_txl_param(model_name, "G", params.g)?;
    let c = require_txl_param(model_name, "C", params.c)?;
    let len = require_txl_param(model_name, "LENGTH", params.len)?;

    if r < 0.0 {
        return Err(SimulationError::Circuit(format!(
            "TXL model '{}' has invalid R={} (must be >= 0)",
            model_name, r
        )));
    }
    if g < 0.0 {
        return Err(SimulationError::Circuit(format!(
            "TXL model '{}' has invalid G={} (must be >= 0)",
            model_name, g
        )));
    }
    if c <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "TXL model '{}' has invalid C={} (must be > 0)",
            model_name, c
        )));
    }
    if len <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "TXL model '{}' has invalid LENGTH={} (must be > 0)",
            model_name, len
        )));
    }

    params.l = Some(l.max(TXL_MIN_INDUCTANCE));
    Ok(params)
}

fn strip_netlist_comment(line: &str) -> &str {
    let mut end = line.len();
    for (idx, ch) in line.char_indices() {
        if ch == ';' || ch == '$' {
            end = idx;
            break;
        }
    }
    &line[..end]
}

fn extract_cpl_model_body(source: &str, model_name: &str) -> Option<Vec<String>> {
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = strip_netlist_comment(line).trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }

        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() >= 3
            && tokens[0].eq_ignore_ascii_case(".model")
            && tokens[1].eq_ignore_ascii_case(model_name)
            && tokens[2].eq_ignore_ascii_case("cpl")
        {
            let mut body = Vec::new();
            let inline = tokens.iter().skip(3).copied().collect::<Vec<_>>().join(" ");
            if !inline.trim().is_empty() {
                body.push(inline);
            }

            while let Some(next_line) = lines.peek() {
                let trimmed = strip_netlist_comment(next_line).trim();
                let Some(stripped) = trimmed.strip_prefix('+') else {
                    break;
                };
                body.push(stripped.trim().to_string());
                lines.next();
            }

            return Some(body);
        }
    }

    None
}

#[derive(Default)]
struct ParsedCplEntries {
    r: Vec<f64>,
    l: Vec<f64>,
    c: Vec<f64>,
    g: Vec<f64>,
    length: Option<f64>,
}

fn parse_cpl_entries(
    model_name: &str,
    body: &[String],
) -> Result<ParsedCplEntries, SimulationError> {
    let mut parsed = ParsedCplEntries::default();
    let mut current_key: Option<String> = None;

    for line in body {
        let normalized = line.replace(['(', ')', ','], " ");
        let trimmed = normalized.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (key, values_str) = if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let key = lhs.trim().to_ascii_uppercase();
            current_key = Some(key.clone());
            (key, rhs)
        } else {
            let Some(key) = current_key.clone() else {
                continue;
            };
            (key, trimmed)
        };

        if !matches!(key.as_str(), "R" | "L" | "C" | "G" | "LEN" | "LENGTH") {
            continue;
        }

        match key.as_str() {
            "R" => parsed
                .r
                .extend(parse_cpl_value_list(model_name, &key, values_str)?),
            "L" => parsed
                .l
                .extend(parse_cpl_value_list(model_name, &key, values_str)?),
            "C" => parsed
                .c
                .extend(parse_cpl_value_list(model_name, &key, values_str)?),
            "G" => parsed
                .g
                .extend(parse_cpl_value_list(model_name, &key, values_str)?),
            "LEN" | "LENGTH" => {
                let values = parse_cpl_value_list(model_name, &key, values_str)?;
                parsed.length = values.first().copied();
            }
            _ => {}
        }
    }

    if parsed.length.is_none() {
        return Err(SimulationError::Circuit(format!(
            "CPL model '{}' is missing LENGTH/LEN",
            model_name
        )));
    }

    Ok(parsed)
}

fn parse_cpl_value_list(
    model_name: &str,
    key: &str,
    values_str: &str,
) -> Result<Vec<f64>, SimulationError> {
    values_str
        .split_whitespace()
        .map(|token| {
            crate::netlist::lexer::parse_spice_value(token).map_err(|err| {
                SimulationError::Circuit(format!(
                    "CPL model '{}' has invalid {} value '{}': {}",
                    model_name, key, token, err
                ))
            })
        })
        .collect()
}

fn symmetric_matrix_from_upper_triangle(
    model_name: &str,
    label: &str,
    values: &[f64],
    dimension: usize,
    floor_abs_below: Option<f64>,
) -> Result<Vec<Vec<f64>>, SimulationError> {
    let expected = dimension * (dimension + 1) / 2;
    if values.len() != expected {
        return Err(SimulationError::Circuit(format!(
            "CPL model '{}' has {} {} entries, expected {} for {} conductors",
            model_name,
            values.len(),
            label,
            expected,
            dimension
        )));
    }

    let mut matrix = vec![vec![0.0; dimension]; dimension];
    let mut idx = 0usize;
    // Every entry is written at `[row][col]` and at its transpose, which are
    // in different rows, so there is no one row to iterate over.
    #[allow(clippy::needless_range_loop)]
    for row in 0..dimension {
        for col in row..dimension {
            let mut value = values[idx];
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "CPL model '{}' has non-finite {}[{},{}]",
                    model_name,
                    label,
                    row + 1,
                    col + 1
                )));
            }
            if let Some(min_value) = floor_abs_below
                && value.abs() < min_value
            {
                value = min_value;
            }
            matrix[row][col] = value;
            matrix[col][row] = value;
            idx += 1;
        }
    }
    Ok(matrix)
}

pub(in crate::engine::builder) fn resolve_cpl_model_params(
    netlist: &Netlist,
    model_name: &str,
    conductors: usize,
) -> Result<Option<CplModelParams>, SimulationError> {
    let model = netlist
        .models
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(model_name));
    let Some(model) = model else {
        return Ok(None);
    };
    if !model.model_type.eq_ignore_ascii_case("CPL") {
        return Ok(None);
    }

    let source = netlist.source_text.as_deref().ok_or_else(|| {
        SimulationError::Circuit(format!(
            "CPL model '{}' requires raw source text for RLGC matrix resolution",
            model_name
        ))
    })?;
    let body = extract_cpl_model_body(source, model_name).ok_or_else(|| {
        SimulationError::Circuit(format!(
            "Unable to locate raw .MODEL block for CPL model '{}'",
            model_name
        ))
    })?;
    let parsed = parse_cpl_entries(model_name, &body)?;

    let length = parsed.length.unwrap_or(0.0);
    if !length.is_finite() || length <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "CPL model '{}' has invalid LENGTH={} (must be finite and > 0)",
            model_name, length
        )));
    }

    let exact_lossless_frequency_model =
        parsed.r.iter().chain(&parsed.g).all(|value| *value == 0.0);
    Ok(Some(CplModelParams {
        r: symmetric_matrix_from_upper_triangle(
            model_name,
            "R",
            &parsed.r,
            conductors,
            Some(CPL_MIN_SERIES_RESISTANCE_PER_LENGTH),
        )?,
        l: symmetric_matrix_from_upper_triangle(model_name, "L", &parsed.l, conductors, None)?,
        c: symmetric_matrix_from_upper_triangle(model_name, "C", &parsed.c, conductors, None)?,
        g: symmetric_matrix_from_upper_triangle(model_name, "G", &parsed.g, conductors, None)?,
        length,
        exact_lossless_frequency_model,
    }))
}

pub(in crate::engine::builder) fn tline_model_attenuation(
    params: TransmissionLineModelParams,
    z0: f64,
) -> Option<f64> {
    let len = params.len.unwrap_or(1.0).max(0.0);

    // Explicit alpha (Np/unit length) takes precedence.
    if let Some(alpha) = params.alpha
        && alpha.is_finite()
        && alpha >= 0.0
    {
        return Some((-alpha * len).exp());
    }

    // ATTEN/ATTENDB: interpret <=1 as linear ratio, otherwise as dB.
    if let Some(atten) = params.atten
        && atten.is_finite()
        && atten >= 0.0
    {
        if atten <= 1.0 {
            return Some(atten);
        }
        let db_total = if params.len.is_some() {
            atten * len
        } else {
            atten
        };
        return Some(10_f64.powf(-db_total / 20.0));
    }

    // Derive from primary RLGC line loss when available.
    let r = params.r.unwrap_or(0.0).max(0.0);
    let g = params.g.unwrap_or(0.0).max(0.0);
    if (r > 0.0 || g > 0.0) && z0.is_finite() && z0 > 0.0 {
        let alpha = r / (2.0 * z0) + g * z0 / 2.0;
        if alpha.is_finite() && alpha >= 0.0 {
            return Some((-alpha * len).exp());
        }
    }

    None
}

pub(in crate::engine::builder) fn tline_model_loss_time_constant(
    params: TransmissionLineModelParams,
) -> Option<f64> {
    let len = params.len?;
    if !len.is_finite() || len <= 0.0 {
        return None;
    }

    let rc_term = params.r.unwrap_or(0.0).max(0.0) * params.c.unwrap_or(0.0).max(0.0);
    let lg_term = params.l.unwrap_or(0.0).max(0.0) * params.g.unwrap_or(0.0).max(0.0);
    let tau = 0.5 * (rc_term + lg_term) * len * len;
    if tau.is_finite() && tau > 0.0 {
        Some(tau)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_test_cpl(source: &str, conductors: usize) -> CplModelParams {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        resolve_cpl_model_params(&netlist, "m", conductors)
            .expect("CPL model resolves")
            .expect("CPL model exists")
    }

    fn resolve_test_tline(source: &str) -> TransmissionLineModelParams {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        resolve_tline_model_params(&netlist, "y")
            .expect("transmission-line model resolves")
            .expect("transmission-line model exists")
    }

    fn resolve_test_tline_err(source: &str) -> SimulationError {
        let netlist = crate::netlist::Netlist::parse(source).expect("test netlist parses");
        resolve_tline_model_params(&netlist, "y").expect_err("LTRA model should be rejected")
    }

    fn resolve_test_txl(source: &str) -> TransmissionLineModelParams {
        let params = resolve_test_tline(source);
        assert_eq!(params.kind, TransmissionLineModelKind::Txl);
        params
    }

    #[test]
    fn ltra_interpolation_flags_select_requested_mode() {
        let default = resolve_test_tline(
            r#"title
.model y ltra r=1 l=1n g=0 c=1p len=1
.end
"#,
        );
        let lin = resolve_test_tline(
            r#"title
.model y ltra r=1 l=1n g=0 c=1p len=1 lininterp
.end
"#,
        );
        let quad = resolve_test_tline(
            r#"title
.model y ltra r=1 l=1n g=0 c=1p len=1 quadinterp
.end
"#,
        );
        let mixed = resolve_test_tline(
            r#"title
.model y ltra r=1 l=1n g=0 c=1p len=1 mixedinterp
.end
"#,
        );

        assert_eq!(default.ltra_interpolation, LtraInterpolationMode::Quadratic);
        assert_eq!(lin.ltra_interpolation, LtraInterpolationMode::Linear);
        assert_eq!(quad.ltra_interpolation, LtraInterpolationMode::Quadratic);
        assert_eq!(mixed.ltra_interpolation, LtraInterpolationMode::Mixed);
    }

    #[test]
    fn ltra_zero_length_rc_and_rg_resolve_as_exact_special_cases() {
        let rc = resolve_test_tline(
            r#"title
.model y ltra r=0.05 c=20p len=0
.end
"#,
        );
        assert!(rc.is_zero_length_rc_rg());
        assert_eq!(rc.r, Some(0.05));
        assert_eq!(rc.c, Some(20e-12));
        assert_eq!(rc.len, Some(0.0));
        assert_eq!(rc.ltra_class, Some(LtraModelClass::ZeroLengthThrough));

        let rg = resolve_test_tline(
            r#"title
.model y ltra r=0.05 g=20 len=0
.end
"#,
        );
        assert!(rg.is_zero_length_rc_rg());
        assert_eq!(rg.r, Some(0.05));
        assert_eq!(rg.g, Some(20.0));
        assert_eq!(rg.len, Some(0.0));
        assert_eq!(rg.ltra_class, Some(LtraModelClass::ZeroLengthThrough));
    }

    #[test]
    fn ltra_finite_length_rc_resolves_with_l_zero() {
        // An LTRA card with L=0 is an RC line, not a malformed RLC one:
        // ngspice's LTRA models RLC, RC, LC and RG lines, and the native
        // convolution runtime implements the finite-length RC case. The
        // L>0 check therefore applies only outside `is_finite_rc`.
        for line in [
            ".model y ltra r=1 l=0 g=0 c=1p length=1",
            ".model y ltra r=1 g=0 c=1p length=1",
        ] {
            let resolved = resolve_test_tline(&format!("title\n{line}\n.end\n"));
            assert!(
                resolved.is_finite_rc(),
                "{line} should resolve as finite RC"
            );
            assert_eq!(resolved.r, Some(1.0));
            assert_eq!(resolved.c, Some(1e-12));
            assert_eq!(resolved.len, Some(1.0));
            assert_eq!(resolved.ltra_class, Some(LtraModelClass::Rc));
        }
    }

    #[test]
    fn ltra_finite_rlc_and_lc_receive_one_authoritative_class() {
        for line in [
            ".model y ltra r=1 l=1n g=0 c=1p len=1",
            ".model y ltra l=1n c=1p len=1",
        ] {
            let resolved = resolve_test_tline(&format!("title\n{line}\n.end\n"));
            assert_eq!(resolved.ltra_class, Some(LtraModelClass::RlcLc));
        }
    }

    #[test]
    fn native_xyce_ltra_contract_accepts_zero_length_rc_and_rg_only() {
        for model in [
            ".model y ltra r=0.05 c=20p len=0",
            ".model y ltra r=0.05 g=20 len=0",
        ] {
            let netlist = crate::netlist::Netlist::parse(&format!("title\n{model}\n.end\n"))
                .expect("zero-length special-case model parses");
            validate_native_xyce_ltra_model_contract(&netlist, "y")
                .expect("zero-length RC/RG is part of native contract");
        }
    }

    #[test]
    fn ltra_rejects_negative_series_resistance() {
        let err = resolve_test_tline_err(
            r#"title
.model y ltra r=-1 l=1n g=0 c=1p length=1
.end
"#,
        );

        assert!(
            err.to_string()
                .contains("LTRA model 'y' has invalid R=-1 (must be >= 0)"),
            "{err}"
        );
    }

    #[test]
    fn ltra_rejects_unsupported_shunt_conductance() {
        let err = resolve_test_tline_err(
            r#"title
.model y ltra r=1 l=1n g=1u c=1p length=1
.end
"#,
        );

        assert!(err.to_string().contains("finite nonzero G"), "{err}");
        assert!(err.to_string().contains("pure RG line"), "{err}");
    }

    #[test]
    fn ltra_rejects_every_tiny_nonzero_g_outside_zero_length_rg() {
        for g in [1.0e-30_f64, -1.0e-30_f64] {
            let err = resolve_test_tline_err(&format!(
                "title\n.model y ltra r=1 l=1n g={g:e} c=1p len=1e30\n.end\n"
            ));
            let text = err.to_string();
            if g.is_sign_negative() {
                assert!(text.contains("invalid G="), "{err}");
                assert!(text.contains("must be >= 0"), "{err}");
            } else {
                assert!(text.contains("finite nonzero G"), "{err}");
            }
        }
    }

    #[test]
    fn ltra_classifies_finite_rg_as_its_own_memoryless_class() {
        let params = resolve_test_tline(
            r#"title
.model y ltra r=3 g=1u len=10
.end
"#,
        );
        assert_eq!(params.ltra_class, Some(LtraModelClass::Rg));
        assert!(params.is_finite_rg());
        assert!(!params.is_finite_rc());
        assert!(!params.is_zero_length_rc_rg());
    }

    #[test]
    fn ltra_rejects_unclassified_cards_before_synthetic_line_defaults() {
        for line in [
            ".model y ltra",
            ".model y ltra r=1 len=1",
            ".model y ltra l=1n len=1",
            ".model y ltra c=1p len=1",
            ".model y ltra g=1u len=1",
            ".model y ltra r=1 l=1n len=1",
            ".model y ltra l=1n g=0 c=1p",
            ".model y ltra z0=50 td=1n",
        ] {
            let err = resolve_test_tline_err(&format!("title\n{line}\n.end\n"));
            assert!(err.to_string().contains("LTRA model 'y'"), "{line}: {err}");
        }
    }

    #[test]
    fn ltra_rejects_duplicate_primary_aliases() {
        for line in [
            ".model y ltra r=1 l=1n g=0 g0=0 c=1p len=1",
            ".model y ltra r=1 l=1n c=1p len=1 length=1",
        ] {
            let err = resolve_test_tline_err(&format!("title\n{line}\n.end\n"));
            assert!(err.to_string().contains("more than once"), "{line}: {err}");
        }
    }

    #[test]
    fn ltra_rejects_invalid_primary_rlc_values() {
        for (line, expected) in [
            (
                ".model y ltra r=1 l=1n g=0 c=-1p length=1",
                "invalid C=-0.000000000001",
            ),
            (
                ".model y ltra r=1 l=1n g=0 c=1p length=0",
                "LEN=0 but is not an RC or RG",
            ),
        ] {
            let source = format!("title\n{line}\n.end\n");
            let err = resolve_test_tline_err(&source);
            assert!(err.to_string().contains(expected), "{err}");
        }
    }

    #[test]
    fn native_xyce_ltra_contract_accepts_typed_rlc_flags() {
        let netlist = crate::netlist::Netlist::parse(
            r#"title
.model cable1 ltra truncdontcut=1 nosteplimit=1
+ r=3 l=10n g=0 c=5p len=10 compactrel=1e-4 compactabs=1e-13
.end
"#,
        )
        .expect("canonical LTRA model parses");

        validate_native_xyce_ltra_model_contract(&netlist, "cable1")
            .expect("native scalar RLC flags are qualified");
        let params = resolve_tline_model_params(&netlist, "cable1")
            .unwrap()
            .unwrap();
        assert!(!params.ltra_step_limit);
        assert!(params.ltra_trunc_dont_cut);
    }

    #[test]
    fn native_xyce_ltra_contract_accepts_g0_alias_and_rejects_alias_collision() {
        let accepted = crate::netlist::Netlist::parse(
            r#"title
.model cable1 ltra r=0.05 g0=20 len=0
.end
"#,
        )
        .expect("G0 alias model parses");
        validate_native_xyce_ltra_model_contract(&accepted, "cable1")
            .expect("G0 follows the execution alias for zero-length RG");

        let duplicate = crate::netlist::Netlist::parse(
            r#"title
.model cable1 ltra r=0.05 g=20 g0=20 len=0
.end
"#,
        )
        .expect("duplicate alias model parses");
        let error = validate_native_xyce_ltra_model_contract(&duplicate, "cable1")
            .expect_err("G and G0 must not define one physical parameter twice");
        assert!(
            error
                .to_string()
                .to_ascii_lowercase()
                .contains("repeats parameter or alias 'g0'"),
            "{error}"
        );
    }

    #[test]
    fn native_xyce_ltra_contract_rejects_tiny_positive_and_negative_g() {
        for g in [1.0e-30_f64, -1.0e-30_f64] {
            let netlist = crate::netlist::Netlist::parse(&format!(
                "title\n.model cable1 ltra r=1 l=1n g0={g:e} c=1p len=1e30\n.end\n"
            ))
            .expect("tiny-G model parses");
            let error = validate_native_xyce_ltra_model_contract(&netlist, "cable1")
                .expect_err("the public native-LTRA contract must reject every nonzero finite G");
            let text = error.to_string();
            if g.is_sign_negative() {
                assert!(text.contains("invalid G="), "{error}");
            } else {
                assert!(text.contains("finite nonzero G"), "{error}");
            }
        }
    }

    #[test]
    fn native_xyce_ltra_contract_rejects_unimplemented_or_non_scalar_parameters() {
        for model in [
            ".model cable1 ltra r=3 l=10n c=5p len=10 truncnr=1",
            ".model cable1 ltra r=3 l=10n c=5p len=10 complexstepcontrol=1",
            ".model cable1 ltra r=3 l=10n c=5p len=10 z0=50",
        ] {
            let netlist = crate::netlist::Netlist::parse(&format!("title\n{model}\n.end\n"))
                .expect("model parses before semantic qualification");
            let error = validate_native_xyce_ltra_model_contract(&netlist, "cable1")
                .expect_err("unsupported model parameter must fail closed");
            assert!(
                error.to_string().contains("unsupported parameter"),
                "{error}"
            );
        }
    }

    #[test]
    fn txl_clamps_l_before_derived_delay_and_impedance() {
        let params = resolve_test_txl(
            r#"title
.model y txl r=0 l=1e-15 g=0 c=1e-12 length=2
.end
"#,
        );

        assert_eq!(params.l, Some(TXL_MIN_INDUCTANCE));
        assert_eq!(params.z0, Some(1.0));
        assert_eq!(params.td, Some(2.0e-12));
    }

    #[test]
    fn txl_requires_primary_rlgc_and_length() {
        let netlist = crate::netlist::Netlist::parse(
            r#"title
.model y txl r=1 l=1n c=1p length=1
.end
"#,
        )
        .expect("test netlist parses");

        let err = resolve_tline_model_params(&netlist, "y").expect_err("missing G is rejected");
        assert!(
            err.to_string().contains("missing required G parameter"),
            "{err}"
        );
    }

    #[test]
    fn cpl_r_entries_below_ngspice_floor_are_mirrored_to_minimum() {
        let params = resolve_test_cpl(
            r#"title
.model m cpl
+ r = 0 0 2e-4
+ l = 1n 0 1n
+ c = 1p -0.1p 1p
+ g = 0 0 0
+ length = 1
.end
"#,
            2,
        );

        assert_eq!(params.r[0][0], CPL_MIN_SERIES_RESISTANCE_PER_LENGTH);
        assert_eq!(params.r[0][1], CPL_MIN_SERIES_RESISTANCE_PER_LENGTH);
        assert_eq!(params.r[1][0], CPL_MIN_SERIES_RESISTANCE_PER_LENGTH);
        assert_eq!(params.r[1][1], 2e-4);
        assert_eq!(params.c[0][1], -0.1e-12);
        assert_eq!(params.c[1][0], -0.1e-12);
    }

    #[test]
    fn cpl_ibm2_r_matches_ngspice_off_diagonal_floor() {
        let params = resolve_test_cpl(
            r#"title
.model m cpl
+ r = 0.5 0 0.5
+ l = 1n 0.1n 1n
+ c = 1p -0.1p 1p
+ g = 0 0 0
+ length = 1
.end
"#,
            2,
        );

        assert_eq!(params.r[0][0], 0.5);
        assert_eq!(params.r[0][1], CPL_MIN_SERIES_RESISTANCE_PER_LENGTH);
        assert_eq!(params.r[1][0], CPL_MIN_SERIES_RESISTANCE_PER_LENGTH);
        assert_eq!(params.r[1][1], 0.5);
    }

    #[test]
    fn cpl3_4_line_r_matches_ngspice_off_diagonal_floor() {
        let params = resolve_test_cpl(
            r#"title
.model m cpl
+ r = 0.3 0 0 0 0.3 0 0 0.3 0 0.3
+ l = 1n 0.1n 0.1n 0.1n 1n 0.1n 0.1n 1n 0.1n 1n
+ c = 1p -0.1p -0.1p -0.1p 1p -0.1p -0.1p 1p -0.1p 1p
+ g = 0 0 0 0 0 0 0 0 0 0
+ length = 1
.end
"#,
            4,
        );

        for row in 0..4 {
            for col in 0..4 {
                let expected = if row == col {
                    0.3
                } else {
                    CPL_MIN_SERIES_RESISTANCE_PER_LENGTH
                };
                assert_eq!(params.r[row][col], expected);
            }
        }
    }

    #[test]
    fn cpl_requires_full_upper_triangle_matrices() {
        let netlist = crate::netlist::Netlist::parse(
            r#"title
.model m cpl
+ r = 0 0 0
+ l = 1n 0
+ c = 1p 0 1p
+ g = 0 0 0
+ length = 1
.end
"#,
        )
        .expect("test netlist parses");

        let err = resolve_cpl_model_params(&netlist, "m", 2)
            .expect_err("short upper triangle is rejected");
        assert!(
            err.to_string().contains("has 2 L entries, expected 3"),
            "{err}"
        );
    }

    #[test]
    fn cpl_requires_g_matrix_like_ngspice_setup() {
        let netlist = crate::netlist::Netlist::parse(
            r#"title
.model m cpl
+ r = 0 0 0
+ l = 1n 0 1n
+ c = 1p 0 1p
+ length = 1
.end
"#,
        )
        .expect("test netlist parses");

        let err = resolve_cpl_model_params(&netlist, "m", 2).expect_err("missing G is rejected");
        assert!(
            err.to_string().contains("has 0 G entries, expected 3"),
            "{err}"
        );
    }
}
