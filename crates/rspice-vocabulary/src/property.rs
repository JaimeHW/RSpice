//! Shared typed parameter values, constraints and property-sheet metadata.

use crate::quantity::EngineeringPrecision;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// =============================================================================
// Property Value Types
// =============================================================================

/// A typed property value.
///
/// Represents the different types of values a component property can hold,
/// matching Cadence CDF property types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PropertyValue {
    /// Numeric value with optional unit (e.g., 1000.0 Ohms)
    Number { value: f64, unit: Option<String> },

    /// String value (e.g., net names, labels)
    String(String),

    /// Expression that can reference other parameters (e.g., "2*vdd", "W/L")
    Expression(String),

    /// Enumerated value (e.g., "nmos" or "pmos" for transistor type)
    Enum {
        selected: String,
        options: Vec<String>,
    },

    /// Boolean flag (e.g., "include body diode")
    Boolean(bool),
}

impl Default for PropertyValue {
    fn default() -> Self {
        PropertyValue::String(String::new())
    }
}

impl PropertyValue {
    /// Create a new number property
    pub fn number(value: f64) -> Self {
        PropertyValue::Number { value, unit: None }
    }

    /// Create a new string property
    pub fn string(value: impl Into<String>) -> Self {
        PropertyValue::String(value.into())
    }

    /// Create a new expression property
    pub fn expression(expr: impl Into<String>) -> Self {
        PropertyValue::Expression(expr.into())
    }

    /// Create a new enum property
    pub fn enumeration(selected: impl Into<String>, options: Vec<String>) -> Self {
        PropertyValue::Enum {
            selected: selected.into(),
            options,
        }
    }

    /// Create a new boolean property
    pub fn boolean(value: bool) -> Self {
        PropertyValue::Boolean(value)
    }

    /// Get the value as a display string
    pub fn display_string(&self) -> String {
        match self {
            PropertyValue::Number { value, unit } => {
                if let Some(u) = unit {
                    format!("{}{}", format_engineering(*value), u)
                } else {
                    format_engineering(*value)
                }
            }
            PropertyValue::String(s) => s.clone(),
            // A formula a part stores has its braces already.
            PropertyValue::Expression(e) if e.starts_with('{') && e.ends_with('}') => e.clone(),
            PropertyValue::Expression(e) => format!("{{{}}}", e),
            PropertyValue::Enum { selected, .. } => selected.clone(),
            PropertyValue::Boolean(b) => if *b { "yes" } else { "no" }.to_string(),
        }
    }

    /// Get the raw numeric value if this is a Number
    pub fn as_number(&self) -> Option<f64> {
        match self {
            PropertyValue::Number { value, .. } => Some(*value),
            _ => None,
        }
    }
}

// =============================================================================
// Display Mode & Visibility Control
// =============================================================================

/// How a property should be displayed in the property dialog.
///
/// Matches Cadence CDF displayMode behavior for commercial-grade UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DisplayMode {
    /// Standard inline display in property dialog (default)
    #[default]
    Inline,
    /// Display as read-only (grayed out, not editable)
    Readonly,
    /// Hidden from the property dialog (internal use)
    Hidden,
    /// Only shown when "Show Advanced" is enabled
    Advanced,
}

/// Conditions for property visibility in the dialog.
///
/// Enables dynamic property visibility based on other property values,
/// matching Cadence CDF conditional visibility behavior.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub enum VisibilityCondition {
    /// Always visible (default)
    #[default]
    Always,
    /// Only visible when value differs from default
    WhenNonDefault,
    /// Visible when the specified property equals the given value
    WhenPropertyEquals { property: String, value: String },
    /// Visible when the specified property is non-empty
    WhenPropertySet(String),
    /// Visible when every one of the conditions holds
    WhenAll(Vec<VisibilityCondition>),
    /// Visible when any one of the conditions holds
    WhenAny(Vec<VisibilityCondition>),
}

// =============================================================================
// Property Definition
// =============================================================================

/// A field that takes one value per element of an array.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueList {
    /// How many values the list holds, when it is known before a run.
    pub length: Option<usize>,
}

/// The elements of a list written `[1 2 3]`, `[1, 2, 3]` or `'{1, 2, 3}'`;
/// `None` when the text is not a list or holds no element.
#[must_use]
pub fn list_elements(text: &str) -> Option<Vec<String>> {
    let text = text.trim();
    let inner = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .or_else(|| {
            text.strip_prefix("'{")
                .map(|rest| rest.strip_suffix('\'').unwrap_or(rest))
                .and_then(|rest| rest.strip_suffix('}'))
        })?;
    let elements: Vec<String> = inner
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|element| !element.is_empty())
        .map(str::to_owned)
        .collect();
    (!elements.is_empty()).then_some(elements)
}

/// What someone typed, spelled as a deck must: a bare `M` is mega to the one
/// who types it, in a field and in a module's source, and milli in a deck.
/// The same holds for each number inside a formula. A name (`gain1M`,
/// `2N7002M`), a unit (`10MHz`), an existing `Meg` and the node of a probe
/// (`V(1M)`) stay as they are.
#[must_use]
pub fn deck_number_spelling(text: &str) -> String {
    respell_bare_mega(text, "Meg")
}

/// A number of a deck as a field shows it: a bare `M`, milli in a deck, reads
/// as mega to everyone else, so it is shown as `m`.
#[must_use]
pub fn shown_number_spelling(text: &str) -> String {
    respell_bare_mega(text, "m")
}

/// `text` with each number's bare `M` written `scale`.
fn respell_bare_mega(text: &str, scale: &str) -> String {
    let text = text.trim();
    let mut spelled = String::with_capacity(text.len());
    let mut token_start = 0;
    // How many brackets deep the probe the walk is inside stands.
    let mut probe = 0_usize;
    for (index, ch) in text.char_indices() {
        let token = &text[token_start..index];
        let bare_mega = ch == 'M'
            && probe == 0
            && token.parse::<f64>().is_ok()
            && !text[index + 1..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
        if bare_mega {
            spelled.push_str(scale);
        } else {
            spelled.push(ch);
        }
        match ch {
            '(' if probe > 0 || is_probe(token) => probe += 1,
            ')' => probe = probe.saturating_sub(1),
            _ => {}
        }
        if !ch.is_alphanumeric() && !matches!(ch, '.' | '_' | '$') {
            token_start = index + ch.len_utf8();
        }
    }
    spelled
}

/// Whether `name` before a bracket reads a node or a device, so what the
/// bracket holds is a name: `V(out)`, `I(V1)`, `vdb(out)`.
fn is_probe(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let part = name.strip_prefix(['v', 'i']);
    part.is_some_and(|part| matches!(part, "" | "m" | "db" | "p" | "r" | "i"))
}

/// Normalize the accepted Verilog array spellings for a SPICE instance.
#[must_use]
pub fn deck_list_spelling(text: &str) -> String {
    list_elements(text).map_or_else(
        || text.to_owned(),
        |elements| {
            let spelled: Vec<String> = elements.iter().map(|s| deck_number_spelling(s)).collect();
            format!("[{}]", spelled.join(" "))
        },
    )
}

/// One side of a numeric parameter interval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RangeBound {
    Unbounded,
    Inclusive(RangeValue),
    Exclusive(RangeValue),
}

/// Only the model can evaluate a bound that names other parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RangeValue {
    Constant(f64),
    Dependent(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParameterInterval {
    pub lower: RangeBound,
    pub upper: RangeBound,
    pub excluded: bool,
}

/// Static checks can disprove membership in a dependent interval. They
/// can exclude a value only when both sides of the exclusion are known.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParameterIntervals {
    pub intervals: Vec<ParameterInterval>,
    #[serde(alias = "source_text")]
    pub summary: String,
}

impl ParameterIntervals {
    fn permits(&self, value: f64) -> bool {
        let accepts = |bound: &RangeBound, lower: bool| match bound {
            RangeBound::Unbounded => true,
            RangeBound::Inclusive(RangeValue::Constant(n)) => {
                if lower {
                    value >= *n
                } else {
                    value <= *n
                }
            }
            RangeBound::Exclusive(RangeValue::Constant(n)) => {
                if lower {
                    value > *n
                } else {
                    value < *n
                }
            }
            _ => true,
        };
        let mut has_from = false;
        let mut included = false;
        for interval in &self.intervals {
            let inside = accepts(&interval.lower, true) && accepts(&interval.upper, false);
            if interval.excluded {
                if inside && !interval.lower.dependent() && !interval.upper.dependent() {
                    return false;
                }
            } else {
                has_from = true;
                included |= inside;
            }
        }
        !has_from || included
    }
}

impl RangeBound {
    pub fn dependent(&self) -> bool {
        matches!(
            self,
            Self::Inclusive(RangeValue::Dependent(_)) | Self::Exclusive(RangeValue::Dependent(_))
        )
    }
}

/// Metadata for a property definition.
///
/// Defines the name, type, constraints, and display information for a property.
/// Extended with commercial-grade UI control fields matching Cadence CDF.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PropertyDefinition {
    /// Internal name (e.g., "w", "l", "r")
    pub name: String,

    /// Display name for UI (e.g., "Width", "Length", "Resistance")
    pub display_name: String,

    /// Description/tooltip
    pub description: String,

    /// Property type hint
    pub prop_type: PropertyType,

    /// Default value
    pub default_value: PropertyValue,

    /// The field takes one value per element of an array, as `[1 2 3]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_list: Option<ValueList>,

    /// The field holds a number a Verilog-A module declares: a bare `M` is
    /// mega, as the module's own source writes it, and the text typed stays.
    #[serde(default)]
    pub verilog_numbers: bool,

    /// Unit for numeric properties (e.g., "m", "Ω", "F")
    pub unit: Option<String>,

    /// Minimum value for numeric properties
    pub min_value: Option<f64>,

    /// Maximum value for numeric properties
    pub max_value: Option<f64>,

    /// Whether `min_value` itself is refused: the open end of `from (0:…`.
    #[serde(default)]
    pub min_exclusive: bool,

    /// Whether `max_value` itself is refused: the open end of `from …:1)`.
    #[serde(default)]
    pub max_exclusive: bool,

    /// Whether a number must be whole: a Verilog-A `integer` parameter.
    #[serde(default)]
    pub integer: bool,

    /// Numbers refused although they lie inside the range: a Verilog-A
    /// `exclude` clause.
    #[serde(default)]
    pub excluded_values: Vec<f64>,
    /// Present for disjoint intervals and interval exclusions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter_intervals: Option<Box<ParameterIntervals>>,

    /// What an empty field means when that is not a value the field could
    /// hold, such as `computed` for a parameter its module derives from others.
    #[serde(default)]
    pub default_hint: Option<String>,

    /// Maximum Unicode scalar count for string or expression properties.
    pub max_length: Option<usize>,

    /// Whether this property is required
    pub required: bool,

    /// Whether this property is read-only
    pub read_only: bool,

    /// Whether its field takes the form's full width, as a file's path does.
    #[serde(default)]
    pub wide: bool,

    /// Order in the property sheet (lower = higher in list)
    pub display_order: i32,

    /// Category for grouping in the property sheet (becomes tabs)
    pub category: String,

    // =========================================================================
    // Commercial-Grade UI Control Fields
    // =========================================================================
    /// How this property is displayed in the dialog
    pub display_mode: DisplayMode,

    /// Condition for visibility (dynamic show/hide)
    pub visibility_condition: VisibilityCondition,

    /// Whether to show this property's value on the schematic symbol
    pub show_on_schematic: bool,

    /// Whether this property can be edited directly on the schematic
    pub editable_on_schematic: bool,

    /// For an enum that is a preset: each setting with the values choosing it
    /// writes into the sheet's other fields, which stay editable afterwards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presets: Vec<(String, Vec<(String, PropertyValue)>)>,
}

impl Default for PropertyDefinition {
    fn default() -> Self {
        Self {
            name: String::new(),
            display_name: String::new(),
            description: String::new(),
            prop_type: PropertyType::String,
            default_value: PropertyValue::String(String::new()),
            unit: None,
            min_value: None,
            max_value: None,
            min_exclusive: false,
            max_exclusive: false,
            integer: false,
            excluded_values: Vec::new(),
            parameter_intervals: None,
            value_list: None,
            verilog_numbers: false,
            default_hint: None,
            max_length: None,
            required: false,
            read_only: false,
            wide: false,
            display_order: 0,
            category: "General".to_string(),
            // Commercial-grade UI control defaults
            display_mode: DisplayMode::default(),
            visibility_condition: VisibilityCondition::default(),
            show_on_schematic: false,
            editable_on_schematic: false,
            presets: Vec::new(),
        }
    }
}

impl PropertyDefinition {
    /// Create a new property definition builder
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            display_name: name.clone(),
            name,
            ..Default::default()
        }
    }

    /// Set the display name
    pub fn with_display_name(mut self, name: impl Into<String>) -> Self {
        self.display_name = name.into();
        self
    }

    /// Set the description
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    /// Set the property type
    pub fn with_type(mut self, prop_type: PropertyType) -> Self {
        self.prop_type = prop_type;
        self
    }

    /// Set the default value
    pub fn with_default(mut self, value: PropertyValue) -> Self {
        self.default_value = value;
        self
    }

    /// Set the unit
    pub fn with_unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }

    /// Set the numeric range
    pub fn with_range(mut self, min: f64, max: f64) -> Self {
        self.min_value = Some(min);
        self.max_value = Some(max);
        self
    }

    /// Set the lower bound, refusing the bound itself when `exclusive`.
    pub fn with_min(mut self, min: f64, exclusive: bool) -> Self {
        self.min_value = Some(min);
        self.min_exclusive = exclusive;
        self
    }

    /// Set the upper bound, refusing the bound itself when `exclusive`.
    pub fn with_max(mut self, max: f64, exclusive: bool) -> Self {
        self.max_value = Some(max);
        self.max_exclusive = exclusive;
        self
    }

    /// Accept whole numbers only.
    pub fn integer(mut self) -> Self {
        self.integer = true;
        self
    }

    /// Refuse `value` although it lies inside the range.
    pub fn excluding(mut self, value: f64) -> Self {
        self.excluded_values.push(value);
        self
    }

    /// Say what an empty field means when that is not a value.
    pub fn with_verilog_numbers(mut self) -> Self {
        self.verilog_numbers = true;
        self
    }

    pub fn with_value_list(mut self, length: Option<usize>) -> Self {
        self.value_list = Some(ValueList { length });
        self
    }

    pub fn with_default_hint(mut self, hint: impl Into<String>) -> Self {
        self.default_hint = Some(hint.into());
        self
    }

    /// What an empty field of this property shows in its value's place: the
    /// hint the sheet states, else the default as it would be typed.
    #[must_use]
    pub fn empty_reading(&self) -> String {
        self.default_hint
            .clone()
            .unwrap_or_else(|| match &self.default_value {
                PropertyValue::Expression(source) => source.clone(),
                value => value.display_string(),
            })
    }

    /// Set the maximum length for string or expression values.
    pub fn with_max_length(mut self, max_length: usize) -> Self {
        self.max_length = Some(max_length);
        self
    }

    /// Mark as required
    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// Mark as read-only
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Set display order
    pub fn with_order(mut self, order: i32) -> Self {
        self.display_order = order;
        self
    }

    /// Set category
    pub fn with_category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }

    /// Make an enum a preset: choosing a setting writes its values into the
    /// sheet's other fields.
    pub fn with_presets(mut self, presets: Vec<(String, Vec<(String, PropertyValue)>)>) -> Self {
        self.presets = presets;
        self
    }

    /// The values choosing `setting` of this preset writes; empty for a
    /// setting that fills nothing or a property that is no preset.
    pub fn preset_values(&self, setting: &PropertyValue) -> &[(String, PropertyValue)] {
        let PropertyValue::Enum { selected, .. } = setting else {
            return &[];
        };
        self.presets
            .iter()
            .find(|(label, _)| label == selected)
            .map_or(&[], |(_, values)| values.as_slice())
    }

    // =========================================================================
    // Commercial-Grade UI Control Builders
    // =========================================================================

    /// Set the display mode
    pub fn with_display_mode(mut self, mode: DisplayMode) -> Self {
        self.display_mode = mode;
        self
    }

    /// Give the field the form's full width.
    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }

    /// Mark as advanced (only shown in advanced mode)
    pub fn advanced(mut self) -> Self {
        self.display_mode = DisplayMode::Advanced;
        self
    }

    /// Set the condition under which this property appears in the editor.
    pub fn with_visibility(mut self, condition: VisibilityCondition) -> Self {
        self.visibility_condition = condition;
        self
    }

    /// Show this property only while another property carries a value.
    ///
    /// Instance parameters that a device only reads through a model card —
    /// sheet geometry, thermal material constants — stay hidden until the
    /// instance is actually bound to one. One the instance sets anyway is
    /// written with it, so it is shown and can be removed.
    pub fn when_set(self, property: impl Into<String>) -> Self {
        self.with_visibility(VisibilityCondition::WhenAny(vec![
            VisibilityCondition::WhenPropertySet(property.into()),
            VisibilityCondition::WhenNonDefault,
        ]))
    }

    /// Validate a value against this definition
    pub fn validate(&self, value: &PropertyValue) -> Result<(), String> {
        if let PropertyValue::Number { value, .. } = value
            && !value.is_finite()
        {
            return Err(format!("{} must be finite", self.display_name));
        }

        if let (Some(list), PropertyValue::String(text)) = (&self.value_list, value)
            && !text.is_empty()
        {
            let elements = list_elements(text).ok_or_else(|| {
                format!("{} takes a list of values, as [1 2 3]", self.display_name)
            })?;
            if let Some(length) = list.length.filter(|length| *length != elements.len()) {
                return Err(format!(
                    "{} takes {length} values; this has {}",
                    self.display_name,
                    elements.len()
                ));
            }
        }

        // Check required
        if self.required {
            match value {
                PropertyValue::String(s) if s.is_empty() => {
                    return Err(format!("{} is required", self.display_name));
                }
                PropertyValue::Number { value, .. } if value.is_nan() => {
                    return Err(format!("{} is required", self.display_name));
                }
                _ => {}
            }
        }

        // Check numeric range
        if let PropertyValue::Number { value: v, .. } = value {
            if self.integer && v.fract() != 0.0 {
                return Err(format!("{} must be a whole number", self.display_name));
            }
            if let Some(set) = &self.parameter_intervals
                && !set.permits(*v)
            {
                return Err(format!("Choose {} in {}.", self.display_name, set.summary));
            }
            if let Some(min) = self.min_value {
                if self.min_exclusive && *v <= min {
                    return Err(format!(
                        "{} must be greater than {}",
                        self.display_name,
                        self.format_bound(min)
                    ));
                }
                if *v < min {
                    return Err(format!(
                        "{} must be at least {}",
                        self.display_name,
                        self.format_bound(min)
                    ));
                }
            }
            if let Some(max) = self.max_value {
                if self.max_exclusive && *v >= max {
                    return Err(format!(
                        "{} must be less than {}",
                        self.display_name,
                        self.format_bound(max)
                    ));
                }
                if *v > max {
                    return Err(format!(
                        "{} must be at most {}",
                        self.display_name,
                        self.format_bound(max)
                    ));
                }
            }
            if let Some(excluded) = self
                .excluded_values
                .iter()
                .find(|excluded| **excluded == *v)
            {
                return Err(format!(
                    "{} cannot be {}: that value is excluded",
                    self.display_name,
                    self.format_bound(*excluded)
                ));
            }
        }

        // Check enum value is valid
        if let PropertyValue::Enum { selected, options } = value
            && !options.contains(selected)
        {
            return Err(format!(
                "{} must be one of: {}",
                self.display_name,
                options.join(", ")
            ));
        }

        if let Some(max_length) = self.max_length {
            let observed = match value {
                PropertyValue::String(value) | PropertyValue::Expression(value) => {
                    Some(value.chars().count())
                }
                _ => None,
            };
            if let Some(observed) = observed
                && observed > max_length
            {
                return Err(format!(
                    "{} must contain at most {max_length} characters",
                    self.display_name
                ));
            }
        }

        Ok(())
    }

    /// A bound or excluded value as a refusal states it: a whole-number
    /// property's as the integer it is (`1000`, not `1k`), any other in
    /// engineering notation.
    fn format_bound(&self, value: f64) -> String {
        if self.integer && value.fract() == 0.0 && value.abs() < 1e15 {
            format!("{}", value as i64)
        } else {
            format_engineering(value)
        }
    }
}

/// Property type hint for UI rendering
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PropertyType {
    /// Numeric value
    Number,
    /// Text string
    #[default]
    String,
    /// Expression (can contain variables)
    Expression,
    /// Enumerated list
    Enum,
    /// Boolean flag
    Boolean,
}

// =============================================================================
// Property Sheet
// =============================================================================

/// A collection of property definitions for a component type.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PropertySheet {
    /// Property definitions indexed by name
    definitions: HashMap<String, PropertyDefinition>,

    /// Ordered list of property names for display
    order: Vec<String>,
}

impl PropertySheet {
    /// Create a new empty property sheet
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a property definition
    pub fn add(&mut self, def: PropertyDefinition) {
        let name = def.name.clone();
        if !self.order.contains(&name) {
            self.order.push(name.clone());
        }
        self.definitions.insert(name, def);
    }

    /// Get a property definition by name
    pub fn get(&self, name: &str) -> Option<&PropertyDefinition> {
        self.definitions.get(name)
    }

    /// Iterate over all property definitions in display order
    pub fn iter(&self) -> impl Iterator<Item = &PropertyDefinition> {
        let mut sorted: Vec<_> = self.definitions.values().collect();
        sorted.sort_by_key(|d| d.display_order);
        sorted.into_iter()
    }
}

/// Format a property value with engineering notation (SI prefixes).
///
/// Three decimals, so a field's text does not change width as the value
/// behind it changes, and `Meg` rather than the `M` a SPICE-compatible
/// parser reads back as milli.
pub fn format_engineering(value: f64) -> String {
    crate::quantity::format_engineering_value_with(value, EngineeringPrecision::Fixed(3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_read_in_every_spelling_and_held_to_its_length() {
        for text in [
            "[4 5 6]",
            "[4, 5, 6]",
            "'{4, 5, 6}'",
            "'{4,5,6}",
            " [ 4  5,6 ] ",
        ] {
            assert_eq!(list_elements(text).unwrap(), ["4", "5", "6"], "{text}");
        }
        for text in ["4 5 6", "[]", "'{}'", "[4 5", ""] {
            assert_eq!(list_elements(text), None, "{text}");
        }
        let definition = PropertyDefinition::new("pa")
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(""))
            .with_value_list(Some(2));
        assert!(definition.validate(&PropertyValue::string("[1 2]")).is_ok());
        assert!(definition.validate(&PropertyValue::string("")).is_ok());
        assert_eq!(
            definition.validate(&PropertyValue::string("[1 2 3]")),
            Err("pa takes 2 values; this has 3".to_owned())
        );
        assert_eq!(
            definition.validate(&PropertyValue::string("1 2")),
            Err("pa takes a list of values, as [1 2 3]".to_owned())
        );
    }

    #[test]
    fn a_bare_mega_is_spelled_so_a_deck_reads_mega() {
        for (typed, spelled) in [
            ("10M", "10Meg"),
            (" 2.5M ", "2.5Meg"),
            ("3.M", "3.Meg"),
            ("10m", "10m"),
            ("10Meg", "10Meg"),
            ("VM", "VM"),
            ("2N7002M", "2N7002M"),
            ("1e-3M", "1e-3Meg"),
            ("{gain1M * 10M + 2m}", "{gain1M * 10Meg + 2m}"),
            ("0,25M", "0,25Meg"),
            ("1e5", "1e5"),
            ("10MHz", "10MHz"),
            ("V(1M) * 2M", "V(1M) * 2Meg"),
            ("max(1M, 2)", "max(1Meg, 2)"),
        ] {
            assert_eq!(deck_number_spelling(typed), spelled);
        }
        for (stored, shown) in [("1M", "1m"), ("1Meg", "1Meg"), ("{10M*g}", "{10m*g}")] {
            assert_eq!(shown_number_spelling(stored), shown);
        }
    }
    use crate::quantity::format_engineering_display;

    /// Fractional values keep three decimals in the property editor.
    #[test]
    fn property_text_keeps_its_three_decimals() {
        for (value, expected) in [(3.3e6, "3.300Meg"), (2.2e-3, "2.200m"), (1e-18, "1e-18")] {
            assert_eq!(format_engineering(value), expected);
        }
    }

    #[test]
    fn engineering_display_uses_unambiguous_mega_for_editor_round_trip() {
        let displayed = format_engineering(3.3e6);
        assert_eq!(displayed, "3.300Meg");
        assert_eq!(
            crate::quantity::parse_engineering_value(&displayed).unwrap(),
            3.3e6
        );
        assert_eq!(
            crate::quantity::parse_engineering_value("3.3M").unwrap(),
            3.3e-3
        );
    }

    /// The display spelling differs from the deck spelling in exactly two
    /// places, and agrees with it everywhere else.
    ///
    /// The two are the ones that would otherwise be read wrong beside a unit:
    /// `Meg`, which reads as a word rather than a prefix, and `u`, which is
    /// the ASCII stand-in for a prefix the bundled face can actually paint.
    /// Every other decade has to come through untouched, because a display
    /// formatter that quietly rounded differently from the deck one would put
    /// two numbers for one value on two surfaces.
    #[test]
    fn the_display_spelling_changes_the_prefix_and_never_the_number() {
        assert_eq!(format_engineering_display(1.0e6), "1M");
        assert_eq!(format_engineering_display(1.5e3), "1.500k");
        assert_eq!(format_engineering_display(2.5e-3), "2.500m");
        assert_eq!(format_engineering_display(4.7e-6), "4.700µ");
        assert_eq!(format_engineering_display(-3.3e6), "-3.300M");

        // Every decade the deck formatter can reach, walked: the digits are
        // its digits, and only a `Meg` or a `u` is allowed to move.
        for exponent in -18..=13 {
            for mantissa in [1.0_f64, 1.5, -4.7] {
                let value = mantissa * 10.0_f64.powi(exponent);
                let deck = format_engineering(value);
                let display = format_engineering_display(value);
                let expected = deck
                    .strip_suffix("Meg")
                    .map(|digits| format!("{digits}M"))
                    .or_else(|| deck.strip_suffix('u').map(|digits| format!("{digits}µ")))
                    .unwrap_or_else(|| deck.clone());
                assert_eq!(display, expected, "{value:e} deck `{deck}`");
                assert!(
                    !display.contains("Meg"),
                    "{value:e} still reads as a word beside a unit: {display}"
                );
                assert!(
                    !display.ends_with('u'),
                    "{value:e} still uses the ASCII stand-in: {display}"
                );
            }
        }
    }

    #[test]
    fn property_schema_rejects_every_non_finite_number() {
        let definition = PropertyDefinition::new("value").with_display_name("Value");

        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                definition.validate(&PropertyValue::number(value)),
                Err("Value must be finite".to_owned())
            );
        }
    }

    /// A Verilog-A range is open or closed at each end, and may exclude
    /// single values; a refusal names the bound or the value it refused.
    #[test]
    fn open_ends_whole_numbers_and_excluded_values_are_refused_by_name() {
        let ratio = PropertyDefinition::new("ratio")
            .with_min(0.0, true)
            .with_max(1.0, false)
            .excluding(0.5);
        let check = |definition: &PropertyDefinition, value: f64| {
            definition.validate(&PropertyValue::number(value))
        };
        assert_eq!(
            check(&ratio, 0.0),
            Err("ratio must be greater than 0".to_owned())
        );
        assert!(check(&ratio, 1e-12).is_ok());
        assert!(check(&ratio, 1.0).is_ok(), "the closed end is accepted");
        assert_eq!(
            check(&ratio, 0.5),
            Err("ratio cannot be 500m: that value is excluded".to_owned())
        );

        let below_one = PropertyDefinition::new("vt").with_max(1.0, true);
        assert_eq!(
            check(&below_one, 1.0),
            Err("vt must be less than 1".to_owned())
        );
        assert!(check(&below_one, 0.999).is_ok());

        let stages = PropertyDefinition::new("stages")
            .integer()
            .with_min(1.0, false)
            .excluding(4.0);
        assert_eq!(
            check(&stages, 1.5),
            Err("stages must be a whole number".to_owned())
        );
        assert_eq!(
            check(&stages, 0.0),
            Err("stages must be at least 1".to_owned())
        );
        assert_eq!(
            check(&stages, 4.0),
            Err("stages cannot be 4: that value is excluded".to_owned())
        );
        assert!(check(&stages, 3.0).is_ok());
    }
}
