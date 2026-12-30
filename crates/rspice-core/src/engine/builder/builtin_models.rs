use super::*;

use crate::library::GenericDeviceFamily;

/// The empty card a generic type name stands for when the deck defines no
/// `.MODEL` of that name: its type, the level that selects its law where the
/// type alone does not, and no parameter, so the device's own standard SPICE
/// defaults apply. See [`GenericDeviceFamily`].
pub(in crate::engine::builder) struct GenericModelCard {
    pub model_type: String,
    pub params: HashMap<String, f64>,
}

/// The generic card `name` stands for, keyed case-insensitively.
pub(in crate::engine::builder) fn generic_model_card(
    name: &str,
) -> Option<&'static GenericModelCard> {
    static CARDS: OnceLock<HashMap<String, GenericModelCard>> = OnceLock::new();
    CARDS
        .get_or_init(|| {
            GenericDeviceFamily::ALL
                .iter()
                .map(|family| {
                    let params = family
                        .level()
                        .map(|level| ("LEVEL".to_owned(), f64::from(level)))
                        .into_iter()
                        .collect();
                    (
                        family.model_name().to_ascii_uppercase(),
                        GenericModelCard {
                            model_type: family.model_type().to_owned(),
                            params,
                        },
                    )
                })
                .collect()
        })
        .get(&name.to_ascii_uppercase())
}

/// Whether a generic card is the diode's.
pub(in crate::engine::builder) fn is_diode_card(card: &GenericModelCard) -> bool {
    card.model_type.eq_ignore_ascii_case("D") || card.model_type.eq_ignore_ascii_case("DIODE")
}

/// Say, once per run and once per name rather than once per device, that a
/// generic name ran on the standard SPICE defaults because the deck defines
/// no `.MODEL` of that name. Informational: it is how a bare placement is
/// meant to run, as LTspice's default devices do.
pub(in crate::engine::builder) fn note_generic_model(model: &str) {
    let line = format!(
        "The deck defines no .MODEL {model}, so the devices that name it use the standard SPICE \
         defaults"
    );
    if crate::log_scope::first_saying(&line) {
        log::info!("{line}");
    }
}

/// Refuse a circuit whose instances were placed from the RSpice library's
/// device of a name that a Verilog-A module of the deck turns out to have.
/// The deck's module goes first, but unless the line that reads its file
/// names it, only the file does, once the hierarchy is laid out.
#[cfg(feature = "veriloga")]
pub(in crate::engine::builder) fn refuse_device_of_a_module(
    netlist: &Netlist,
    part_cards: &[String],
    include: &crate::netlist::VerilogAInclude,
    entry: &veriloga_cache::CachedVerilogAModel,
) -> Result<(), SimulationError> {
    let module = entry.model.name.as_str();
    let is_it = |name: &str| name.eq_ignore_ascii_case(module);
    if part_cards.iter().any(|name| is_it(name))
        && (netlist.library_models().iter()).any(|model| is_it(&model.name))
    {
        return Err(SimulationError::Circuit(format!(
            "{} defines a module {module}, and the RSpice library has a device of that name. To \
             run the module, add module={module} to the line that reads the file.",
            include.file_path.display()
        )));
    }
    Ok(())
}

/// Say, once per run and once per name, which models the circuit's devices run
/// from the RSpice library because the deck defines none of those names.
/// `part_cards` names the cards of functional parts its instances were placed
/// from.
pub(in crate::engine::builder) fn note_library_models(
    netlist: &Netlist,
    elements: &[Element],
    part_cards: &[String],
) {
    for model in netlist.library_models() {
        let is_it = |name: &str| name.eq_ignore_ascii_case(&model.name);
        let runs = model.starts_a_card
            || part_cards.iter().any(|name| is_it(name))
            || elements
                .iter()
                .any(|element| element_model_name(&element.kind).is_some_and(is_it));
        let line = format!("Model {} comes from the RSpice library.", model.name);
        if runs && crate::log_scope::first_saying(&line) {
            log::info!("{line}");
        }
    }
}

pub(in crate::engine::builder) fn model_params_upper_map(
    params: &[(String, f64)],
) -> HashMap<String, f64> {
    params
        .iter()
        .map(|(name, value)| (name.to_ascii_uppercase(), *value))
        .collect()
}

pub(in crate::engine::builder) fn is_bsimsoi_level(level: i32) -> bool {
    matches!(level, 10 | 55..=57)
}

const B3SOI_DEFAULT_L: f64 = 5.0e-6;
const B3SOI_DEFAULT_W: f64 = 5.0e-6;
const B3SOI_DEFAULT_NPEAK: f64 = 1.7e17;
const B3SOI_DEFAULT_NLX: f64 = 1.74e-7;
const B3SOI_DEFAULT_TSI: f64 = 1.0e-7;
const B3SOI_DEFAULT_VBS0PD: f64 = 0.0;
const B3SOI_DEFAULT_VBS0FD: f64 = 0.5;
const B3SOI_DEFAULT_VBSA: f64 = 0.0;
const B3SOI_EPS_SI: f64 = 1.03594e-10;

/// A BSIMSOI instance's channel length: its own `L`, else the model's, else
/// 5 um. ngspice opens every SOI family at `l = w = 5e-6`
/// (b3soipdset.c:1086-1095, b3soiddset.c:910-919, b3soifdset.c:911-920).
/// Xyce takes the model's L and W for an instance without them
/// (N_DEV_MOSFET_B3SOI.C:3503-3507), and those default to 5 um
/// (N_DEV_MOSFET_B3SOI.C:3279-3284).
pub(in crate::engine::builder) fn bsimsoi_instance_length(
    params: &HashMap<String, f64>,
    instance_params: &[(String, f64)],
) -> f64 {
    instance_param(instance_params, &["L"])
        .or_else(|| params.get("L").copied())
        .unwrap_or(B3SOI_DEFAULT_L)
}

/// A BSIMSOI instance's channel width, defaulted as
/// [`bsimsoi_instance_length`] defaults its length.
pub(in crate::engine::builder) fn bsimsoi_instance_width(
    params: &HashMap<String, f64>,
    instance_params: &[(String, f64)],
) -> f64 {
    instance_param(instance_params, &["W"])
        .or_else(|| params.get("W").copied())
        .unwrap_or(B3SOI_DEFAULT_W)
}

pub(in crate::engine::builder) fn native_bsimsoi_level_for(
    level: i32,
    params: &HashMap<String, f64>,
    instance_params: &[(String, f64)],
) -> Result<Option<i32>, String> {
    if matches!(level, 55..=57) {
        return Ok(Some(level));
    }
    if level != 10 {
        return Ok(None);
    }

    let soi_mod = instance_param(instance_params, &["SOIMOD"])
        .or_else(|| params.get("SOIMOD").copied())
        .unwrap_or(0.0);
    if !soi_mod.is_finite() || (soi_mod - soi_mod.round()).abs() > 1.0e-12 {
        return Err(format!(
            "requests Xyce BSIMSOI3 LEVEL=10 with invalid SOIMOD={soi_mod}; supported native mappings are SOIMOD=0/1/2/3"
        ));
    }

    match soi_mod.round() as i32 {
        0 => Ok(Some(57)),
        1 => Ok(Some(56)),
        2 => Ok(Some(55)),
        3 => bsimsoi_auto_selected_level(params, instance_params).map(Some),
        value => Err(format!(
            "requests Xyce BSIMSOI3 LEVEL=10 with unsupported SOIMOD={value}; supported native mappings are SOIMOD=0/1/2/3"
        )),
    }
}

fn bsimsoi_model_param(params: &HashMap<String, f64>, key: &str, default: f64) -> f64 {
    params.get(key).copied().unwrap_or(default)
}

fn bsimsoi_auto_selected_level(
    params: &HashMap<String, f64>,
    instance_params: &[(String, f64)],
) -> Result<i32, String> {
    let l = bsimsoi_instance_length(params, instance_params);
    let npeak = bsimsoi_model_param(params, "NCH", B3SOI_DEFAULT_NPEAK);
    let nlx = bsimsoi_model_param(params, "NLX", B3SOI_DEFAULT_NLX);
    let tsi = bsimsoi_model_param(params, "TSI", B3SOI_DEFAULT_TSI);
    let vbsa = bsimsoi_model_param(params, "VBSA", B3SOI_DEFAULT_VBSA);
    let vbs0pd = bsimsoi_model_param(params, "VBS0PD", B3SOI_DEFAULT_VBS0PD);
    let vbs0fd = bsimsoi_model_param(params, "VBS0FD", B3SOI_DEFAULT_VBS0FD);

    if !l.is_finite() || l <= 0.0 {
        return Err(format!(
            "requests Xyce BSIMSOI3 LEVEL=10 SOIMOD=3 auto-selection with invalid L={l}; L must be finite and positive"
        ));
    }
    if !npeak.is_finite()
        || !nlx.is_finite()
        || !tsi.is_finite()
        || tsi <= 0.0
        || !vbsa.is_finite()
        || !vbs0pd.is_finite()
        || !vbs0fd.is_finite()
    {
        return Err(
            "requests Xyce BSIMSOI3 LEVEL=10 SOIMOD=3 auto-selection with non-finite selector parameters"
                .to_string(),
        );
    }

    let csi = B3SOI_EPS_SI / tsi;
    let qsi =
        crate::device::mosfet::b3soi::common::CHARGE_Q * npeak * (1.0 + nlx / l) * 1.0e6 * tsi;
    let vbs0t = 0.8 - 0.5 * qsi / csi + vbsa;

    if vbs0t > vbs0fd {
        Ok(55)
    } else if vbs0t < vbs0pd {
        Ok(57)
    } else {
        Ok(56)
    }
}

pub(in crate::engine::builder) fn positive_or_one(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

pub(in crate::engine::builder) fn jfet_extrinsic_resistance_scale(
    jfet: &crate::device::Jfet,
) -> f64 {
    let multiplier = positive_or_one(jfet.m);
    let area = if matches!(jfet.params.channel_model, JfetChannelModel::Hfet1) {
        1.0
    } else {
        positive_or_one(jfet.area)
    };
    area * multiplier
}

pub(in crate::engine::builder) fn scaled_extrinsic_resistance(resistance: f64, scale: f64) -> f64 {
    if resistance.is_finite() && resistance > 0.0 {
        resistance / positive_or_one(scale)
    } else {
        0.0
    }
}
