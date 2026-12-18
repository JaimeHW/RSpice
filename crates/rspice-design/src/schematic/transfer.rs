//! The E and G sources' transfer modes: a gain, a Laplace transfer
//! function of s, or a measured frequency table.

use super::component::Component;

/// The setting that chooses the mode.
pub const MODE: &str = "mode";
pub const GAIN: &str = "Gain";
pub const LAPLACE: &str = "Laplace";
pub const FREQUENCY_TABLE: &str = "Frequency table";
/// The transfer function a Laplace source applies, and its default.
pub const LAPLACE_FIELD: &str = "laplace";
pub const DEFAULT_LAPLACE: &str = "1/(1+s*1m)";
/// The table a frequency-table source applies, its default, how its entries
/// state the response, and the delay its phase includes.
pub const TABLE_FIELD: &str = "freq_table";
pub const DEFAULT_TABLE: &str = "(0, 0, 0) (1k, -3, -45) (10k, -20, -84)";
pub const TABLE_UNITS_FIELD: &str = "freq_units";
pub const TABLE_UNITS: [&str; 3] = [
    "dB and degrees",
    "Magnitude and degrees",
    "Real and imaginary",
];
pub const TABLE_DELAY_FIELD: &str = "freq_delay";

/// The mode a source's parameters choose, as the sheet names it.
pub fn mode(params: &str) -> &'static str {
    let params = crate::parameters::parse_params_string(params);
    let chosen = params
        .get(MODE)
        .map(|value| value.trim().trim_matches(['"', '\'']))
        .unwrap_or(GAIN);
    [LAPLACE, FREQUENCY_TABLE]
        .into_iter()
        .find(|mode| mode.eq_ignore_ascii_case(chosen))
        .unwrap_or(GAIN)
}

/// What a source in a Laplace or frequency-table mode shows as its value:
/// its transfer function, or its table's size. None in the Gain mode, whose
/// value is its gain.
pub fn value_label(component: &Component) -> Option<String> {
    let params = crate::parameters::parse_params_string(&component.params);
    let field = |name: &str, default: &str| {
        params
            .get(name)
            .map(|value| value.trim().trim_matches(['"', '\'']).to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    match mode(&component.params) {
        LAPLACE => Some(format!("H(s) = {}", field(LAPLACE_FIELD, DEFAULT_LAPLACE))),
        FREQUENCY_TABLE => {
            let entries = field(TABLE_FIELD, DEFAULT_TABLE).matches('(').count();
            Some(match entries {
                1 => "Frequency table, 1 entry".to_owned(),
                count => format!("Frequency table, {count} entries"),
            })
        }
        _ => None,
    }
}
