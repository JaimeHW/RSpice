//! Portable display-quantity policy and interactive quantity parsing.
//!
//! This policy is separate from the simulator's deck lexer. It never
//! rewrites stored result values.

mod axis_caption;
mod elapsed;
pub mod engineering;
mod format;
mod parse;
mod preferences;
mod standard_series;
mod stated_unit;
mod typed;

pub use axis_caption::{axis_caption, axis_caption_read_in};
pub use elapsed::format_elapsed;
pub use engineering::{
    EngineeringPrecision, exact_engineering_value, format_engineering_display,
    format_engineering_display_with, format_engineering_value, format_engineering_value_with,
    parse_engineering_value, parse_typed_value,
};
pub use parse::{QuantityInputError, QuantityInputKind, UiNumberLocale, parse_ui_quantity};
pub use preferences::{
    AngleDisplay, CopiedValueFormat, DecimalSeparatorInput, EngineeringSuffixPolicy,
    FrequencyDisplay, QuantityPresentationPolicy, TemperatureDisplay, TimeFrequencyInput,
    UnitsPreferences,
};
pub use standard_series::ESeries;
pub use stated_unit::StatedUnit;
pub use typed::part_code_spelling;
