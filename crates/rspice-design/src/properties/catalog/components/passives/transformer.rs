//! Property sheet for the transformer: turns ratio and coupling.

use super::*;

impl PropertyCatalog {
    /// Register schematic transformer properties.
    ///
    /// Transformers are authored as a single 4-pin schematic component and
    /// synthesized into two winding inductors plus a coupling statement during
    /// netlist generation.
    pub(super) fn register_transformer(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_description("Unique identifier for this transformer")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("T1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        sheet.add(
            PropertyDefinition::new("lp")
                .with_display_name("Primary inductance")
                .with_description("Primary winding inductance in Henries")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1m"))
                .with_unit("H")
                .with_range(0.0, 1e9)
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("turns_ratio")
                .with_display_name("Turns ratio")
                .with_description("Secondary-to-primary turns ratio (Ns/Np) used when secondary inductance is not specified")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1"))
                .with_order(11)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("ls")
                .with_display_name("Secondary inductance")
                .with_description("Optional explicit secondary inductance override; leave empty to derive from turns ratio")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("H")
                .with_range(0.0, 1e9)
                .with_order(12)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("k")
                .with_display_name("Coupling factor")
                .with_description(
                    "Signed magnetic coupling (-1 to 1); negative values reverse mutual polarity",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("0.999"))
                .with_range(-1.0, 1.0)
                .with_order(13)
                .with_category("Electrical")
                .required(),
        );

        sheet.add(
            PropertyDefinition::new("rp")
                .with_display_name("Primary series resistance")
                .with_description("Primary winding series resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("0"))
                .with_unit("Ω")
                .with_order(20)
                .with_category("Primary"),
        );
        sheet.add(
            PropertyDefinition::new("icp")
                .with_display_name("Primary initial current")
                .with_description("Initial primary winding current for transient analysis")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("A")
                .with_order(21)
                .with_category("Primary"),
        );
        sheet.add(
            PropertyDefinition::new("rs")
                .with_display_name("Secondary series resistance")
                .with_description("Secondary winding series resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("0"))
                .with_unit("Ω")
                .with_order(30)
                .with_category("Secondary"),
        );
        sheet.add(
            PropertyDefinition::new("ics")
                .with_display_name("Secondary initial current")
                .with_description("Initial secondary winding current for transient analysis")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("A")
                .with_order(31)
                .with_category("Secondary"),
        );

        self.sheets.insert(ComponentType::Transformer, sheet);
    }

    /// Register Coupled Inductor / transformer coupling statement.
    pub(super) fn register_coupled_inductor(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_description("Coupling statement instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("K1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("k")
                .with_display_name("Coupling coefficient")
                .with_description(
                    "Signed mutual coupling (-1 to 1); zero leaves the windings uncoupled",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("0.99"))
                .with_range(-1.0, 1.0)
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("inductors")
                .with_display_name("Windings")
                .with_description(
                    "Space- or comma-separated inductor instance names (for example: L1 L2)",
                )
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("L1 L2"))
                .with_order(11)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new(COUPLING_CORE)
                .with_display_name("Core")
                .with_description(
                    "None couples the windings linearly by the coupling coefficient. A Jiles-Atherton core links them through a saturating core with hysteresis: Turns gives each winding's turns on the core, and the windings' own inductances are not used.",
                )
                .with_type(PropertyType::Enum)
                .with_default(PropertyValue::enumeration(
                    NO_CORE,
                    vec![NO_CORE.to_owned(), JILES_ATHERTON_CORE.to_owned()],
                ))
                .with_order(12)
                .with_category("Electrical"),
        );
        let with_core = VisibilityCondition::WhenPropertyEquals {
            property: COUPLING_CORE.to_owned(),
            value: JILES_ATHERTON_CORE.to_owned(),
        };
        sheet.add(
            PropertyDefinition::new("core_model")
                .with_display_name("Core model")
                .with_description(
                    "A CORE model from a library; left blank, the core takes the parameters below",
                )
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(13)
                .with_category("Electrical")
                .with_visibility(with_core.clone()),
        );
        sheet.add(
            PropertyDefinition::new("core_turns")
                .with_display_name("Turns")
                .with_description(
                    "Each winding's number of turns on the core, in the order Windings lists them (for example: 100 50)",
                )
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("100 100"))
                .with_order(14)
                .with_category("Electrical")
                .with_visibility(with_core.clone()),
        );
        let core_fields: [(&str, &str, &str, f64, &str, i32); 8] = [
            (
                "core_ms",
                "Saturation magnetization",
                "Magnetization the core saturates at",
                1e6,
                "A/m",
                20,
            ),
            (
                "core_a",
                "Anhysteretic shape",
                "Field that shapes the anhysteretic magnetization curve",
                1000.0,
                "A/m",
                21,
            ),
            (
                "core_k",
                "Pinning",
                "Domain-wall pinning: the half-width of the hysteresis loop in field",
                500.0,
                "A/m",
                22,
            ),
            (
                "core_c",
                "Reversibility",
                "Share of the magnetization that changes reversibly, from 0 to 1",
                0.2,
                "",
                23,
            ),
            (
                "core_alpha",
                "Inter-domain coupling",
                "Mean-field coupling between the domains",
                5e-5,
                "",
                24,
            ),
            (
                "core_area",
                "Core area",
                "Effective cross-section of the core, Ae on a core's data sheet",
                10.0,
                "mm²",
                30,
            ),
            (
                "core_path",
                "Path length",
                "Effective magnetic path length around the core, le on a core's data sheet",
                10.0,
                "mm",
                31,
            ),
            (
                "core_gap",
                "Air gap",
                "Length of the air gap in the magnetic path",
                0.0,
                "mm",
                32,
            ),
        ];
        for (name, caption, description, default, unit, order) in core_fields {
            let category = if order < 30 { "Core" } else { "Geometry" };
            let mut field = PropertyDefinition::new(name)
                .with_display_name(caption)
                .with_description(description)
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(default))
                .with_order(order)
                .with_category(category)
                .with_visibility(with_core.clone());
            if !unit.is_empty() {
                field = field.with_unit(unit);
            }
            sheet.add(field);
        }

        self.sheets.insert(ComponentType::CoupledInductor, sheet);
    }
}

/// The coupling's Core setting and its two settings.
pub const COUPLING_CORE: &str = "core";
pub const NO_CORE: &str = "None";
pub const JILES_ATHERTON_CORE: &str = "Jiles-Atherton";
