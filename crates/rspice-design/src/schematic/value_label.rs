//! The value text an instance shows.
//!
//! Concise, descriptive source labels for the canvas and the printed page
//! alike, without changing netlist serialization semantics.

use super::{component::Component, component_type::ComponentType, label_position::ValuePiece};
use std::borrow::Cow;
use std::collections::HashMap;

/// Format the component value text for schematic display.
///
/// Non-source components return `component.value` directly (borrowed).
/// Source components return a normalized, descriptive label (owned), one
/// line per excitation.
pub fn component_value_label(component: &Component) -> Cow<'_, str> {
    if matches!(component.kind, ComponentType::Vcvs | ComponentType::Vccs)
        && let Some(label) = super::transfer::value_label(component)
    {
        return Cow::Owned(label);
    }
    if let Some(label) = impedance_label(component) {
        return Cow::Owned(label);
    }
    if !component.kind.is_source() {
        return own_value(component);
    }

    Cow::Owned(format_source_label(component))
}

/// The value a part holds, or the model it names in place of one.
pub fn own_value(component: &Component) -> Cow<'_, str> {
    placed_model(component).map_or(Cow::Borrowed(&component.value), Cow::Owned)
}

/// The model of a part that holds no value beside it: what tells such a part
/// apart, as a transistor's does.
fn placed_model(component: &Component) -> Option<String> {
    let beside = component.value.trim().is_empty()
        && crate::properties::component::get_primary_property_name(component.kind) != "model";
    beside
        .then(|| crate::parameters::parse_params_string(&component.params).remove("model"))
        .flatten()
}

/// The impedance of a line or a port, which letters it in its value's place:
/// such a part has no value of its own.
fn impedance_label(component: &Component) -> Option<String> {
    if !matches!(
        component.kind,
        ComponentType::TransmissionLine | ComponentType::RfPort
    ) {
        return None;
    }
    let stated = crate::parameters::parse_params_string(&component.params).remove("z0");
    let impedance = stated
        .filter(|impedance| !impedance.trim().is_empty())
        .or_else(|| {
            let sheet = crate::properties::PropertyCatalog::shared().get(component.kind)?;
            Some(sheet.get("z0")?.empty_reading())
        })?;
    Some(format!("Z0: {}", impedance.trim()))
}

/// A function source's value on one line, for a row that lists parts: the
/// function and the levels it moves between ("PULSE 0 → 5 V"), else
/// the function and its annotation's lines ("SIN Amp: 1 V, Freq: 1Meg"). `None`
/// for every other part, whose value is its value.
pub fn source_function_line(component: &Component) -> Option<String> {
    use ComponentType as Kind;
    let (function, is_voltage) = match component.kind {
        Kind::VoltageSourcePulse => ("PULSE", true),
        Kind::CurrentSourcePulse => ("PULSE", false),
        Kind::VoltageSourceExp => ("EXP", true),
        Kind::CurrentSourceExp => ("EXP", false),
        Kind::VoltageSourceSin
        | Kind::CurrentSourceSin
        | Kind::VoltageSourcePwl
        | Kind::CurrentSourcePwl
        | Kind::VoltageSourcePwlFile
        | Kind::CurrentSourcePwlFile
        | Kind::VoltageSourceSffm
        | Kind::CurrentSourceSffm
        | Kind::VoltageSourceAm
        | Kind::CurrentSourceAm
        | Kind::VoltageSourcePat
        | Kind::CurrentSourcePat
        | Kind::VoltageSourceNoise
        | Kind::CurrentSourceNoise
        | Kind::VoltageSourceRandom
        | Kind::VoltageSourcePrbs
        | Kind::VoltageSourceMultiTone
        | Kind::CurrentSourceRandom
        | Kind::CurrentSourcePrbs
        | Kind::CurrentSourceMultiTone => {
            let label = format_source_label(component);
            let mut lines = label.lines();
            let function = lines.next()?;
            let rest = lines.collect::<Vec<_>>().join(", ");
            return Some(if rest.is_empty() {
                function.to_owned()
            } else {
                format!("{function} {rest}")
            });
        }
        _ => return None,
    };
    let params = crate::parameters::parse_params_string(&component.params);
    let levels = levels(
        &params,
        primary_or_default(component.value.as_str(), "0"),
        is_voltage,
    );
    Some(format!(
        "{function} {} \u{2192} {} {}",
        levels.values[0], levels.values[1], levels.unit
    ))
}

/// The texts an instance letters its value in, when a drawing lettered it in
/// texts of its own that still say what the instance has now: that spell
/// its value, or that stand for its value and parameters as they are.
pub fn value_pieces(component: &Component) -> Option<&[ValuePiece]> {
    let pieces = component.value_pieces.as_slice();
    let current = if pieces.iter().any(|piece| piece.stands_for.is_some()) {
        let now = value_and_parameters(component);
        pieces
            .iter()
            .all(|piece| piece.stands_for.as_deref() == Some(now.as_str()))
    } else {
        pieces
            .iter()
            .flat_map(|piece| piece.text.split_whitespace())
            .eq(own_value(component).split_whitespace())
    };
    (!pieces.is_empty() && current).then_some(pieces)
}

/// An instance's value and parameters in one line, as a value piece that
/// letters both records them.
pub fn value_and_parameters(component: &Component) -> String {
    component
        .value
        .split_whitespace()
        .chain(component.params.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The value an instance of an authored cell symbol shows: the Touchstone
/// file it runs from, or its own value, else the cell it places. A long file
/// name is shortened, so that it ends before the part beside the instance.
pub fn cell_instance_value(component: &Component) -> Cow<'_, str> {
    if let Some(file) = super::nport_catalog::placed_file_name(component) {
        return Cow::Owned(short_file_name(file));
    }
    if !component.value.is_empty() {
        return Cow::Borrowed(component.value.as_str());
    }
    Cow::Borrowed(
        component
            .library_cell
            .as_ref()
            .map_or("", |binding| binding.cell.as_str()),
    )
}

/// `name` in no more than sixteen letters, with its middle left out: its
/// beginning says what was measured, and its end tells the files of one
/// series apart, `BFP420…2.5mA.s2p`.
fn short_file_name(name: String) -> String {
    const HEAD: usize = 6;
    const TAIL: usize = 9;
    let count = name.chars().count();
    if count <= HEAD + 1 + TAIL {
        return name;
    }
    let head = name.chars().take(HEAD).collect::<String>();
    let tail = name.chars().skip(count - TAIL).collect::<String>();
    format!("{head}\u{2026}{tail}")
}

fn format_source_label(component: &Component) -> String {
    let source = crate::stimulus_library::resolved::ResolvedSource::new(component);
    let params = &source.params;
    let primary = primary_or_default(source.primary(), "0");
    // The value as typed, for a type whose value stands for a field the
    // line does not fill with zero: an empty value there is the field's own
    // default (a three-point table, a 1 V pattern), not a level of zero.
    let stated = source.primary();

    match component.kind {
        ComponentType::VoltageSource => format_dc_source_label(params, primary, "V"),
        ComponentType::CurrentSource => format_dc_source_label(params, primary, "A"),
        ComponentType::VoltageSourceAc => format_ac_source_label(params, primary, "V"),
        ComponentType::CurrentSourceAc => format_ac_source_label(params, primary, "A"),
        ComponentType::VoltageSourcePulse => format_pulse_label(params, primary, true),
        ComponentType::CurrentSourcePulse => format_pulse_label(params, primary, false),
        ComponentType::VoltageSourceSin | ComponentType::CurrentSourceSin => {
            format_sin_label(params, primary, component.kind)
        }
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => {
            format_pwl_label(params, stated, component.kind)
        }
        ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => {
            format_pwl_file_label(params, stated)
        }
        ComponentType::VoltageSourceExp => format_exp_label(params, primary, true),
        ComponentType::CurrentSourceExp => format_exp_label(params, primary, false),
        ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm => {
            format_sffm_label(params, primary, component.kind)
        }
        ComponentType::VoltageSourceAm | ComponentType::CurrentSourceAm => {
            format_am_label(params, primary, component.kind)
        }
        ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => {
            format_pat_label(params, stated, component.kind)
        }
        ComponentType::VoltageSourceNoise => format_noise_label(params, stated, true),
        ComponentType::CurrentSourceNoise => format_noise_label(params, stated, false),
        ComponentType::VoltageSourceRandom => format_random_label(params, stated, true),
        ComponentType::CurrentSourceRandom => format_random_label(params, stated, false),
        ComponentType::VoltageSourcePrbs => format_prbs_label(params, primary, true),
        ComponentType::CurrentSourcePrbs => format_prbs_label(params, primary, false),
        ComponentType::VoltageSourceMultiTone => format_multi_tone_label(params, primary, true),
        ComponentType::CurrentSourceMultiTone => format_multi_tone_label(params, primary, false),
        ComponentType::ElectronicLoad => format_load_label(component),
        _ => component.value.trim().to_owned(),
    }
}

fn format_dc_source_label(params: &HashMap<String, String>, primary: &str, unit: &str) -> String {
    let mut lines = vec![format!("DC: {} {}", primary_or_default(primary, "0"), unit)];

    if let Some(ac) = get_param_optional(params, &["ac", "acmag", "ac_mag"])
        && !is_default_value(ac, "0")
    {
        lines.push(format!("AC: {} {}", ac, unit));
    }
    if let Some(phase) = get_param_optional(params, &["acphase", "phase"])
        && !is_default_value(phase, "0")
    {
        lines.push(format!("Phase: {} deg", phase));
    }

    push_parasitic_lines(&mut lines, params);
    lines.join("\n")
}

fn format_ac_source_label(params: &HashMap<String, String>, primary: &str, unit: &str) -> String {
    let mut lines = vec![format!("AC: {primary} {unit}")];

    if let Some(phase) = get_param_optional(params, &["acphase", "phase"])
        && !is_default_value(phase, "0")
    {
        lines.push(format!("Phase: {} deg", phase));
    }
    if let Some(dc) = get_param_optional(params, &["dc"])
        && !is_default_value(dc, "0")
    {
        lines.push(format!("DC: {} {}", dc, unit));
    }

    push_parasitic_lines(&mut lines, params);
    lines.join("\n")
}

/// The two levels a PULSE or EXP source moves between: V1 (I1) it starts
/// at, V2 (I2) it goes to. Either may be the greater, so they are never
/// lettered low and high, and never V1 and V2 either, which read as the
/// default part names beside them.
struct Levels<'a> {
    values: [&'a str; 2],
    unit: &'static str,
}

fn levels<'a>(
    params: &'a HashMap<String, String>,
    primary: &'a str,
    is_voltage: bool,
) -> Levels<'a> {
    let (keys, unit, pulsed_default) = if is_voltage {
        ([["v1"], ["v2"]], "V", "1")
    } else {
        ([["i1"], ["i2"]], "A", "1m")
    };
    Levels {
        values: [
            get_param_with_aliases(params, &keys[0], primary, "0"),
            get_param_with_aliases(params, &keys[1], "", pulsed_default),
        ],
        unit,
    }
}

impl Levels<'_> {
    /// One annotation line per level, in the words the Inspector names
    /// them by: "Initial: 5 V".
    fn lines(&self, names: [&str; 2]) -> [String; 2] {
        [0, 1].map(|index| format!("{}: {} {}", names[index], self.values[index], self.unit))
    }
}

fn format_pulse_label(params: &HashMap<String, String>, primary: &str, is_voltage: bool) -> String {
    let [initial, pulsed] = levels(params, primary, is_voltage).lines(["Initial", "Pulsed"]);
    let width = get_param_with_aliases(params, &["pw"], "", "1u");

    let mut lines = vec![
        "PULSE".to_string(),
        initial,
        pulsed,
        format!("PW: {}", width),
    ];
    // A pulse with no period fires once, and says no period.
    if let Some(period) = get_param_optional(params, &["per", "period"]) {
        lines.push(format!("PER: {}", period));
    }

    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }
    if let Some(tr) = get_param_optional(params, &["tr"])
        && !is_default_value(tr, "1n")
    {
        lines.push(format!("TR: {}", tr));
    }
    if let Some(tf) = get_param_optional(params, &["tf"])
        && !is_default_value(tf, "1n")
    {
        lines.push(format!("TF: {}", tf));
    }

    lines.join("\n")
}

/// What an empty `field` of a `kind` source plays: the value the netlister
/// writes into its line, so a label never names a value the line does not.
fn line_default(kind: ComponentType, field: &str) -> &'static str {
    crate::stimulus_library::defaults::field_default_or_empty(kind, field)
}

fn format_sin_label(
    params: &HashMap<String, String>,
    primary: &str,
    kind: ComponentType,
) -> String {
    let (offset_keys, amp_keys, unit) = if kind == ComponentType::VoltageSourceSin {
        (&["vo"][..], &["va"][..], "V")
    } else {
        (&["io"][..], &["ia"][..], "A")
    };

    let offset = get_param_with_aliases(params, offset_keys, primary, "0");
    let amp = get_param_with_aliases(params, amp_keys, "", line_default(kind, amp_keys[0]));
    let freq = get_param_with_aliases(params, &["freq", "f"], "", line_default(kind, "freq"));

    let mut lines = vec![
        "SIN".to_string(),
        format!("Amp: {} {}", amp, unit),
        format!("Freq: {}", freq),
    ];

    if !is_default_value(offset, "0") {
        lines.push(format!("Offset: {} {}", offset, unit));
    }
    if let Some(phase) = get_param_optional(params, &["phase"])
        && !is_default_value(phase, "0")
    {
        lines.push(format!("Phase: {} deg", phase));
    }
    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }
    if let Some(theta) = get_param_optional(params, &["theta"])
        && !is_default_value(theta, "0")
    {
        lines.push(format!("Theta: {}", theta));
    }

    lines.join("\n")
}

fn format_pwl_label(
    params: &HashMap<String, String>,
    primary: &str,
    kind: ComponentType,
) -> String {
    let data = get_param_with_aliases(
        params,
        &["pwl_data"],
        primary,
        line_default(kind, "pwl_data"),
    );
    let (points, t0, tn) = summarize_pwl(data);

    let mut lines = vec![
        "PWL".to_string(),
        format!("Pts: {}", points),
        format!("T0: {}", t0),
        format!("Tn: {}", tn),
    ];

    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }
    if let Some(repeat) = get_param_optional(params, &["r"])
        && !repeat.trim().is_empty()
    {
        lines.push(format!("R: {}", repeat));
    }

    lines.join("\n")
}

fn format_pwl_file_label(params: &HashMap<String, String>, primary: &str) -> String {
    let path = get_param_with_aliases(params, &["file"], primary, "");

    // A data file can sit arbitrarily deep under the project; only its name
    // tells one source from another at canvas zoom, and the full path is a
    // glance away in the inspector.
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path).trim();
    let mut lines = vec![
        "PWL FILE".to_string(),
        if name.is_empty() {
            "(no file)".to_string()
        } else {
            name.to_string()
        },
    ];

    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }
    if let Some(repeat) = get_param_optional(params, &["r"])
        && !repeat.trim().is_empty()
    {
        lines.push(format!("R: {}", repeat));
    }
    // Scaling is silent in the file, so an applied factor has to show here or
    // the label describes a waveform the source is not producing.
    for (key, prefix, unset) in [
        ("tscale", "Tscale", "1"),
        ("vscale", "Vscale", "1"),
        ("toffset", "Toffset", "0"),
        ("voffset", "Voffset", "0"),
    ] {
        if let Some(value) = get_param_optional(params, &[key])
            && !is_default_value(value, unset)
        {
            lines.push(format!("{}: {}", prefix, value));
        }
    }

    lines.join("\n")
}

fn format_exp_label(params: &HashMap<String, String>, primary: &str, is_voltage: bool) -> String {
    let [initial, peak] = levels(params, primary, is_voltage).lines(["Initial", "Peak"]);
    let td1 = get_param_with_aliases(params, &["td1"], "", "0");
    let tau1 = get_param_with_aliases(params, &["tau1"], "", "1u");
    let mut lines = vec![
        "EXP".to_string(),
        initial,
        peak,
        format!("TD1: {}", td1),
        format!("TAU1: {}", tau1),
    ];
    // An exponential with no fall delay only rises, and names no fall.
    if let Some(td2) = get_param_optional(params, &["td2"]) {
        let tau2 = get_param_with_aliases(params, &["tau2"], "", "1u");
        lines.push(format!("TD2: {}", td2));
        lines.push(format!("TAU2: {}", tau2));
    }
    lines.join("\n")
}

fn format_sffm_label(
    params: &HashMap<String, String>,
    primary: &str,
    kind: ComponentType,
) -> String {
    let unit = if kind == ComponentType::VoltageSourceSffm {
        "V"
    } else {
        "A"
    };
    let offset = get_param_with_aliases(params, &["vo"], primary, "0");
    let [amp, fc, mdi, fm] = ["va", "fc", "mdi", "fm"]
        .map(|field| get_param_with_aliases(params, &[field], "", line_default(kind, field)));

    let mut lines = vec![
        "SFFM".to_string(),
        format!("Amp: {} {}", amp, unit),
        format!("Fc: {}", fc),
        format!("Fm: {}", fm),
        format!("Mdi: {}", mdi),
    ];

    if !is_default_value(offset, "0") {
        lines.push(format!("Offset: {} {}", offset, unit));
    }
    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }

    lines.join("\n")
}

/// AM(VO VMO VMA FM FC TD PHASEM PHASEC): the carrier sits at FC and the
/// envelope swings by VMA about VMO at FM, so the label leads with the two
/// frequencies an engineer scans a schematic for.
fn format_am_label(params: &HashMap<String, String>, primary: &str, kind: ComponentType) -> String {
    let unit = if kind == ComponentType::VoltageSourceAm {
        "V"
    } else {
        "A"
    };
    let offset = get_param_with_aliases(params, &["vo"], primary, "0");
    let [mod_offset, mod_amplitude, fm, fc] = ["vmo", "vma", "fm", "fc"]
        .map(|field| get_param_with_aliases(params, &[field], "", line_default(kind, field)));

    let mut lines = vec![
        "AM".to_string(),
        format!("Mod amp: {} {}", mod_amplitude, unit),
        format!("Fc: {}", fc),
        format!("Fm: {}", fm),
    ];

    if !is_default_value(mod_offset, "0") {
        lines.push(format!("Mod offset: {} {}", mod_offset, unit));
    }
    if !is_default_value(offset, "0") {
        lines.push(format!("Offset: {} {}", offset, unit));
    }
    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }

    lines.join("\n")
}

/// PAT(VHI VLO TD TR TF TSAMPLE DATA [R=n]): the bit string is the point of
/// the device, so it leads — truncated, because a long pattern would push the
/// rest of the annotation off the sheet.
fn format_pat_label(
    params: &HashMap<String, String>,
    primary: &str,
    kind: ComponentType,
) -> String {
    let unit = if kind == ComponentType::VoltageSourcePat {
        "V"
    } else {
        "A"
    };
    let high = get_param_with_aliases(params, &["vhi"], primary, line_default(kind, "vhi"));
    let [low, sample, data] = ["vlo", "tsample", "data"]
        .map(|field| get_param_with_aliases(params, &[field], "", line_default(kind, field)));

    let mut lines = vec!["PAT".to_string(), format!("Data: {}", truncate_bits(data))];
    lines.push(format!("High: {} {}", high, unit));
    lines.push(format!("Low: {} {}", low, unit));
    lines.push(format!("Tsample: {}", sample));

    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }
    if let Some(repeat) = get_param_optional(params, &["repeat_count", "r"])
        && !is_default_value(repeat, "0")
    {
        lines.push(format!("R: {}", repeat));
    }

    lines.join("\n")
}

/// A pattern can be hundreds of bits; the schematic annotation shows the head
/// and the length rather than letting one device overrun the whole sheet.
fn truncate_bits(data: &str) -> String {
    const VISIBLE: usize = 12;
    let count = data.chars().count();
    if count <= VISIBLE {
        return data.to_string();
    }
    let head: String = data.chars().take(VISIBLE).collect();
    format!("{head}… ({count})")
}

/// TRNOISE(NA NT NALPHA NAMP): white noise of RMS amplitude NA sampled every
/// NT, plus optional 1/f^NALPHA noise of amplitude NAMP. The flicker pair only
/// appears once it is armed, because NAMP=0 disables it outright.
fn format_noise_label(params: &HashMap<String, String>, primary: &str, is_voltage: bool) -> String {
    let unit = if is_voltage { "V" } else { "A" };
    let na = get_param_with_aliases(params, &["na"], primary, "1n");
    let nt = get_param_with_aliases(params, &["nt"], "", "1u");
    let namp = get_param_with_aliases(params, &["namp"], "", "0");
    let dc = get_param_with_aliases(params, &["dc"], "", "0");

    let mut lines = vec![
        "TRNOISE".to_string(),
        format!("NA: {} {}", na, unit),
        format!("NT: {}", nt),
    ];

    if !is_default_value(namp, "0") {
        lines.push(format!("NAMP: {} {}", namp, unit));
        lines.push(format!(
            "NALPHA: {}",
            get_param_with_aliases(params, &["nalpha"], "", "0")
        ));
    }
    if !is_default_value(dc, "0") {
        lines.push(format!("DC: {} {}", dc, unit));
    }

    lines.join("\n")
}

/// `TRRANDOM(TYPE TS TD PARAM1 PARAM2)`, led by the distribution.
///
/// The distribution is the first thing to know about a random source, because
/// it decides what PARAM1 and PARAM2 mean; the label prints its name rather
/// than the integer the card carries, which is what the property sheet shows.
/// TD is printed only when it delays the draw, and PARAM2 only when it moves
/// the level — the same rule the other source labels follow for their tails.
fn format_random_label(
    params: &HashMap<String, String>,
    primary: &str,
    is_voltage: bool,
) -> String {
    let unit = if is_voltage { "V" } else { "A" };
    let distribution = get_param_with_aliases(params, &["type"], "", "uniform");
    let ts = get_param_with_aliases(params, &["ts"], primary, "1u");
    let td = get_param_with_aliases(params, &["td"], "", "0");
    let param1 = get_param_with_aliases(params, &["param1"], "", "1");
    let param2 = get_param_with_aliases(params, &["param2"], "", "0");

    let mut lines = vec![
        "TRRANDOM".to_string(),
        format!("Type: {}", distribution),
        format!("TS: {}", ts),
        format!("Param1: {}", param1),
    ];

    if !is_default_value(param2, "0") {
        lines.push(format!("Param2: {} {}", param2, unit));
    }
    if !is_default_value(td, "0") {
        lines.push(format!("TD: {}", td));
    }

    lines.join("\n")
}

/// `LFSR`: the bit rate, the two levels, and the register as it was stated,
/// by its taps or by its length.
fn format_prbs_label(params: &HashMap<String, String>, primary: &str, is_voltage: bool) -> String {
    let unit = if is_voltage { "V" } else { "A" };
    let low = get_param_with_aliases(params, &["vlow"], primary, "0");
    let high = get_param_with_aliases(params, &["vhigh"], "", if is_voltage { "1" } else { "1m" });
    let rate = get_param_with_aliases(params, &["rate"], "", "100Meg");
    let mut lines = vec![
        "LFSR".to_string(),
        format!("Rate: {}", rate),
        format!("High: {} {}", high, unit),
        format!("Low: {} {}", low, unit),
    ];
    match get_param_optional(params, &["taps"]) {
        Some(taps) => lines.push(format!("Taps: {}", taps)),
        None => lines.push(format!(
            "Length: {}",
            get_param_with_aliases(params, &["length"], "", "7")
        )),
    }
    if let Some(td) = get_param_optional(params, &["td"])
        && !is_default_value(td, "0")
    {
        lines.push(format!("TD: {}", td));
    }
    lines.join("\n")
}

/// `SIN … TONE`: the first tone's frequency and how many tones are added.
fn format_multi_tone_label(
    params: &HashMap<String, String>,
    primary: &str,
    is_voltage: bool,
) -> String {
    let (offset_keys, amp_keys, unit) = if is_voltage {
        (&["vo"][..], &["va"][..], "V")
    } else {
        (&["io"][..], &["ia"][..], "A")
    };
    let offset = get_param_with_aliases(params, offset_keys, primary, "0");
    let amp = get_param_with_aliases(params, amp_keys, "", if is_voltage { "1" } else { "1m" });
    let freq = get_param_with_aliases(params, &["freq"], "", "1Meg");
    let added = get_param_optional(params, &["tones"])
        .map_or(0, |tones| crate::properties::tone_rows(tones).len());
    let mut lines = vec![
        "SIN … TONE".to_string(),
        format!("Amp: {} {}", amp, unit),
        format!("Freq: {}", freq),
        format!("Tones: {}", added + 1),
    ];
    if !is_default_value(offset, "0") {
        lines.push(format!("Offset: {} {}", offset, unit));
    }
    lines.join("\n")
}

/// A load's mode in words over its function's lines, in the source label's
/// words: "Constant current" over "DC: 2 A", a pulse's levels and width, a
/// table's points. A current limit, an AC excitation and the parasitics follow
/// when set.
fn format_load_label(component: &Component) -> String {
    use super::electronic_load::{FILE, LoadFunction, LoadSetting, PWL_DATA, field_default};
    let setting = LoadSetting::of(component);
    let mode = match setting.mode() {
        Ok(mode) => mode,
        Err(token) => return format!("LOAD={token}"),
    };
    let unit = mode.unit();
    let mut lines = vec![mode.words().to_owned()];
    match setting.function() {
        Ok(LoadFunction::Dc) => {
            lines.push(format!("DC: {} {unit}", setting.value(mode.dc_field())));
        }
        Ok(LoadFunction::Pulse) => {
            let [initial, pulsed] = mode.pulse_fields();
            lines.push("PULSE".to_owned());
            lines.push(format!("Initial: {} {unit}", setting.value(initial)));
            lines.push(format!("Pulsed: {} {unit}", setting.value(pulsed)));
            lines.push(format!("PW: {}", setting.value("pw")));
            // A pulse with no period fires once, and says no period.
            if let Some(period) = setting.set("per") {
                lines.push(format!("PER: {period}"));
            }
            for (field, name) in [("td", "TD"), ("tr", "TR"), ("tf", "TF")] {
                let value = setting.value(field);
                if !is_default_value(value, field_default(field)) {
                    lines.push(format!("{name}: {value}"));
                }
            }
        }
        Ok(LoadFunction::Pwl) => {
            let (points, t0, tn) = summarize_pwl(setting.value(PWL_DATA));
            lines.push("PWL".to_owned());
            lines.push(format!("Pts: {points}"));
            lines.push(format!("T0: {t0}"));
            lines.push(format!("Tn: {tn}"));
        }
        Ok(LoadFunction::PwlFile) => {
            let path = setting.value(FILE);
            let name = path.rsplit(['/', '\\']).next().unwrap_or(path).trim();
            lines.push("PWL FILE".to_owned());
            lines.push(if name.is_empty() {
                "(no file)".to_owned()
            } else {
                name.to_owned()
            });
        }
        Err(token) => lines.push(token.to_owned()),
    }
    if let Some(limit) = mode.limit_field().and_then(|field| setting.set(field)) {
        lines.push(format!("Limit: {limit} A"));
    }
    if let Some(ac) = setting.set("ac")
        && !is_default_value(ac, "0")
    {
        lines.push(format!("AC: {ac} A"));
    }
    push_parasitic_lines(&mut lines, setting.params());
    lines.join("\n")
}

fn push_parasitic_lines(lines: &mut Vec<String>, params: &HashMap<String, String>) {
    if let Some(rs) = get_param_optional(params, &["rs"])
        && !is_default_value(rs, "0")
    {
        lines.push(format!("Rs: {} ohm", rs));
    }
    if let Some(rp) = get_param_optional(params, &["rp"])
        && !is_default_value(rp, "inf")
        && !is_default_value(rp, "infinity")
        && !is_default_value(rp, "1e309")
    {
        lines.push(format!("Rp: {} ohm", rp));
    }
    if let Some(cpar) = get_param_optional(params, &["cpar"])
        && !is_default_value(cpar, "0")
    {
        lines.push(format!("Cpar: {} F", cpar));
    }
}

fn summarize_pwl(data: &str) -> (usize, String, String) {
    let tokens = crate::properties::pwl_table::tokens(data);
    if tokens.len() < 2 || !tokens.len().is_multiple_of(2) {
        return (0, "-".to_string(), "-".to_string());
    }
    let points = tokens.len() / 2;
    let t0 = tokens[0].clone();
    let t_last = tokens[tokens.len() - 2].clone();
    (points, t0, t_last)
}

fn get_param_optional<'a>(params: &'a HashMap<String, String>, keys: &[&str]) -> Option<&'a str> {
    for key in keys {
        if let Some(value) = params.get(*key).map(String::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() && !looks_like_placeholder(trimmed) {
                return Some(trimmed);
            }
        }
    }
    None
}

fn get_param_with_aliases<'a>(
    params: &'a HashMap<String, String>,
    keys: &[&str],
    primary_fallback: &'a str,
    default: &'a str,
) -> &'a str {
    if let Some(value) = get_param_optional(params, keys) {
        return value;
    }

    let trimmed_primary = primary_fallback.trim();
    if !trimmed_primary.is_empty() && !looks_like_placeholder(trimmed_primary) {
        trimmed_primary
    } else {
        default
    }
}

fn primary_or_default<'a>(value: &'a str, default: &'a str) -> &'a str {
    let trimmed = value.trim();
    if trimmed.is_empty() || looks_like_placeholder(trimmed) {
        default
    } else {
        trimmed
    }
}

fn is_default_value(value: &str, default: &str) -> bool {
    let v = value.trim();
    let d = default.trim();
    if v.eq_ignore_ascii_case(d) {
        return true;
    }

    match (parse_numeric(v), parse_numeric(d)) {
        (Some(a), Some(b)) => {
            if !a.is_finite() || !b.is_finite() {
                return a == b;
            }
            let scale = a.abs().max(b.abs());
            let abs_tol = 1e-30;
            let rel_tol = 1e-12;
            (a - b).abs() <= abs_tol + rel_tol * scale
        }
        _ => false,
    }
}

fn parse_numeric(value: &str) -> Option<f64> {
    rspice_vocabulary::quantity::parse_engineering_value(value)
        .ok()
        .or_else(|| value.parse::<f64>().ok())
}

fn looks_like_placeholder(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "value"
            | "dc"
            | "dcoffset"
            | "offset"
            | "initial"
            | "amplitude"
            | "frequency"
            | "freq"
            | "vo"
            | "io"
            | "v1"
            | "i1"
            | "ac"
            | "acmag"
            | "ac_mag"
            | "pwl_data"
            | "na"
            | "vhi"
    )
}

#[cfg(test)]
mod tests {
    use super::component_value_label;
    use crate::schematic::{component::Component, component_type::ComponentType};
    use rspice_design_model::Point;

    /// A label leaves out the lines that only repeat a default, and it decides
    /// that by parsing. An `ac=0V` — the AC default, written the way a reader
    /// writes it — used to read as unparseable and therefore as a magnitude
    /// worth a second line, so the symbol carried an AC row for a source with
    /// no AC excitation at all.
    #[test]
    fn a_default_written_with_its_unit_no_longer_earns_a_line() {
        let mut component = Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("V1", "5");
        component.params = "ac=0V".to_owned();

        let label = component_value_label(&component);

        assert!(
            !label.contains("AC:"),
            "an AC default written with its unit must not earn a line: {label}"
        );
    }

    /// The sheet writes a long file name of an S-parameter block with its
    /// middle left out, and a short one whole.
    #[test]
    fn a_long_s_parameter_file_name_is_shortened_in_its_middle() {
        let shown = |file: &str| {
            let mut block = Component::new(1, ComponentType::CellInstance, Point::origin())
                .with_library_cell(crate::schematic::nport_catalog::nport_file_binding(file, 2));
            block.params = format!("file=\"{file}\"");
            super::cell_instance_value(&block).into_owned()
        };
        assert_eq!(
            shown("data/BFP420_VCE_2.0V_IC_2.5mA.s2p"),
            "BFP420\u{2026}2.5mA.s2p"
        );
        assert_eq!(shown("data/amplifier_01.s2p"), "amplifier_01.s2p");
    }

    /// The other half of the same decision: an AC magnitude that is not the
    /// default still earns its line, unit or no unit.
    #[test]
    fn an_ac_magnitude_that_is_not_the_default_still_earns_its_line() {
        let mut component = Component::new(1, ComponentType::VoltageSource, Point::origin())
            .with_name_value("V1", "5");
        component.params = "ac=1V".to_owned();

        let label = component_value_label(&component);

        assert!(label.contains("AC:"), "{label}");
    }

    /// A line and a port letter their impedance, the one the netlist writes
    /// where none is typed, and never a value left in them.
    #[test]
    fn a_line_and_a_port_letter_their_impedance() {
        for kind in [ComponentType::TransmissionLine, ComponentType::RfPort] {
            let mut part = Component::new(1, kind, Point::origin()).with_name_value("X1", "75");
            assert_eq!(component_value_label(&part), "Z0: 50");
            part.params = "z0=75 td=2n".to_owned();
            part.value.clear();
            assert_eq!(component_value_label(&part), "Z0: 75");
        }
    }

    /// A label names what the line plays: an empty field is labelled with
    /// the value the netlister writes for it. A source following a new sine
    /// stimulus said "Freq: 1k" while it played 1 MHz, and a current sine
    /// said "Amp: 1 A" while it played 1 mA.
    #[test]
    fn an_empty_field_is_labelled_with_the_value_the_line_writes() {
        use crate::stimulus_library::defaults::field_default_or_empty;
        for (kind, fields) in [
            (ComponentType::VoltageSourceSin, &["va", "freq"][..]),
            (ComponentType::CurrentSourceSin, &["ia", "freq"]),
            (ComponentType::VoltageSourcePwl, &["pwl_data"]),
            (ComponentType::CurrentSourcePwl, &["pwl_data"]),
            (ComponentType::VoltageSourceSffm, &["va", "fc", "mdi", "fm"]),
            (ComponentType::CurrentSourceSffm, &["va", "fc", "mdi", "fm"]),
            (ComponentType::VoltageSourceAm, &["vma", "fm", "fc"]),
            (ComponentType::CurrentSourceAm, &["vma", "fm", "fc"]),
            (
                ComponentType::VoltageSourcePat,
                &["vhi", "vlo", "tsample", "data"],
            ),
            (
                ComponentType::CurrentSourcePat,
                &["vhi", "vlo", "tsample", "data"],
            ),
            (ComponentType::VoltageSourceNoise, &["na", "nt"]),
            (
                ComponentType::CurrentSourceRandom,
                &["type", "ts", "param1"],
            ),
        ] {
            let empty = Component::new(1, kind, Point::origin());
            let mut stated = empty.clone();
            stated.params = crate::parameters::format_params_string(
                &fields
                    .iter()
                    .map(|field| {
                        (
                            (*field).to_owned(),
                            field_default_or_empty(kind, field).to_owned(),
                        )
                    })
                    .collect(),
            );
            assert_eq!(
                component_value_label(&empty),
                component_value_label(&stated),
                "{kind:?}"
            );
        }
    }
}
