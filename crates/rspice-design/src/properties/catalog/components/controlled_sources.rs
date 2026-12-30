//! Property sheets for the four controlled sources: VCVS, VCCS, CCVS, and
//! CCCS.

use super::*;

use crate::schematic::transfer::{
    DEFAULT_LAPLACE, DEFAULT_TABLE, FREQUENCY_TABLE as FREQUENCY_TABLE_MODE, GAIN as GAIN_MODE,
    LAPLACE as LAPLACE_MODE, LAPLACE_FIELD, MODE as TRANSFER_MODE, TABLE_DELAY_FIELD, TABLE_FIELD,
    TABLE_UNITS as FREQUENCY_TABLE_UNITS, TABLE_UNITS_FIELD,
};

/// The switch transition-steepness control, shared by all three switch
/// families. Left blank the engine keeps its own default; the netlister only
/// writes SMOOTH onto the model card when it carries a value.
fn smoothness_property(order: i32) -> PropertyDefinition {
    PropertyDefinition::new("smooth")
        .with_display_name("Transition smoothness")
        .with_description(
            "Width of the smoothed on/off transition; smaller is steeper and harder to converge",
        )
        .with_type(PropertyType::Expression)
        .with_default(PropertyValue::expression(""))
        .with_order(order)
        .with_category("Electrical")
        .advanced()
}

/// The state a switch starts the operating point in, shared by all three
/// switch families: written as ON or OFF after the switch's model, where the
/// engine reads it; auto writes nothing and leaves the engine to decide. It
/// stands with the thresholds and resistances it qualifies.
fn initial_state_property() -> PropertyDefinition {
    PropertyDefinition::new("state")
        .with_display_name("Initial state")
        .with_description("DC operating-point starting state hint")
        .with_type(PropertyType::Enum)
        .with_default(PropertyValue::enumeration(
            "auto",
            vec!["auto".to_owned(), "on".to_owned(), "off".to_owned()],
        ))
        .with_order(20)
        .with_category("Electrical")
}

/// The model card a switch runs on, common to the switch families.
fn switch_model_property() -> PropertyDefinition {
    PropertyDefinition::new("model")
        .with_display_name("Model")
        .with_description(
            "The switch's model card. Left empty, the switch takes the values set here.",
        )
        .with_type(PropertyType::String)
        .with_default(PropertyValue::string(""))
        .with_order(30)
        .with_category("Model")
}

/// What a transfer source's output is.
#[derive(Clone, Copy)]
enum Transfer {
    Voltage,
    Current,
}

/// Shown while the Mode is `mode`.
fn in_mode(mode: &str) -> VisibilityCondition {
    VisibilityCondition::WhenPropertyEquals {
        property: TRANSFER_MODE.to_owned(),
        value: mode.to_owned(),
    }
}

/// Add the Mode setting and the Laplace and frequency-table fields to an E
/// or G source's sheet.
fn add_transfer_modes(sheet: &mut PropertySheet, output: Transfer) {
    let (gain, unit) = match output {
        Transfer::Voltage => ("output voltage over control voltage", ""),
        Transfer::Current => ("output current over control voltage, in siemens", "S"),
    };
    sheet.add(
        PropertyDefinition::new(TRANSFER_MODE)
            .with_display_name("Mode")
            .with_description(
                "Gain multiplies the control voltage. Laplace applies a transfer function of s. A frequency table applies a measured response.",
            )
            .with_type(PropertyType::Enum)
            .with_default(PropertyValue::enumeration(
                GAIN_MODE,
                vec![
                    GAIN_MODE.to_owned(),
                    LAPLACE_MODE.to_owned(),
                    FREQUENCY_TABLE_MODE.to_owned(),
                ],
            ))
            .with_order(5)
            .with_category("Electrical"),
    );
    sheet.add(
        PropertyDefinition::new(LAPLACE_FIELD)
            .with_display_name("Transfer function H(s)")
            .with_description(format!(
                "The {gain} as a rational function of s, such as 1/(1+s*1m); a factor exp(-s*T) adds a delay of T"
            ))
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(DEFAULT_LAPLACE))
            .with_unit(unit)
            .with_order(10)
            .with_category("Electrical")
            .with_visibility(in_mode(LAPLACE_MODE)),
    );
    sheet.add(
        PropertyDefinition::new(TABLE_FIELD)
            .with_display_name("Frequency table")
            .with_description(format!(
                "The {gain} at each frequency, one (frequency, gain, phase) entry per point, read between entries"
            ))
            .with_type(PropertyType::String)
            .with_default(PropertyValue::string(DEFAULT_TABLE))
            .with_order(10)
            .with_category("Electrical")
            .with_visibility(in_mode(FREQUENCY_TABLE_MODE)),
    );
    sheet.add(
        PropertyDefinition::new(TABLE_UNITS_FIELD)
            .with_display_name("Table units")
            .with_description("How each entry states the response after its frequency")
            .with_type(PropertyType::Enum)
            .with_default(PropertyValue::enumeration(
                FREQUENCY_TABLE_UNITS[0],
                FREQUENCY_TABLE_UNITS.map(str::to_owned).to_vec(),
            ))
            .with_order(6)
            .with_category("Electrical")
            .with_visibility(in_mode(FREQUENCY_TABLE_MODE)),
    );
    sheet.add(
        PropertyDefinition::new(TABLE_DELAY_FIELD)
            .with_display_name("Delay in the table")
            .with_description(
                "A transport delay the table's phase includes; a transient run fits the table without it and adds it back exactly",
            )
            .with_type(PropertyType::Expression)
            .with_default(PropertyValue::expression(""))
            .with_unit("s")
            .with_order(7)
            .with_category("Electrical")
            .with_visibility(in_mode(FREQUENCY_TABLE_MODE)),
    );
}

impl PropertyCatalog {
    pub(in super::super) fn register_controlled_sources(&mut self) {
        self.register_vcvs();
        self.register_vccs();
        self.register_ccvs();
        self.register_cccs();
        self.register_opamp();
        self.register_behavioral_source();
        self.register_vswitch();
        self.register_iswitch();
        self.register_generic_switch();
    }

    /// Register the two-terminal expression-controlled switch.
    pub(in super::super) fn register_generic_switch(&mut self) {
        let mut sheet = PropertySheet::new();
        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("S1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("control")
                .with_display_name("Control expression")
                .with_description("Expression whose value selects the on/off state")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("0"))
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        // The expression switch is bounded by the two control values that
        // close and open it, not by a threshold and a hysteresis width: those
        // are the voltage switch's spelling, and the generic-switch model
        // contract the engine reads is ON/OFF/ONH/OFFH/RON/ROFF.
        sheet.add(
            PropertyDefinition::new("on")
                .with_display_name("On value")
                .with_description("Control-expression value at which the switch is fully closed")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_order(11)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("off")
                .with_display_name("Off value")
                .with_description("Control-expression value at which the switch is fully open")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_order(12)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("ron")
                .with_display_name("On resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_unit("Ω")
                .with_order(13)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("roff")
                .with_display_name("Off resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1e12"))
                .with_unit("Ω")
                .with_order(14)
                .with_category("Electrical"),
        );
        // Hysteresis: giving either bound switches the device onto its
        // hysteretic path, so both stay blank until the user opts in.
        sheet.add(
            PropertyDefinition::new("onh")
                .with_display_name("On value (falling)")
                .with_description(
                    "Control value that closes the switch while the control is falling; enables hysteresis",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_order(15)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("offh")
                .with_display_name("Off value (falling)")
                .with_description(
                    "Control value that opens the switch while the control is falling; enables hysteresis",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_order(16)
                .with_category("Electrical"),
        );
        sheet.add(initial_state_property());
        sheet.add(switch_model_property().advanced());
        self.sheets.insert(ComponentType::GenericSwitch, sheet);
    }

    /// Register the current-controlled switch (W element + CSW model card).
    /// The sense-coil pins are wired in series with the monitored branch;
    /// the netlister synthesizes the 0 V sense source across them.
    pub(in super::super) fn register_iswitch(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("W1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("it")
                .with_display_name("Threshold current")
                .with_description("Control current at which the switch toggles")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1m"))
                .with_unit("A")
                .with_order(11)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("ih")
                .with_display_name("Hysteresis current")
                .with_description("Half-width of the hysteresis band around the threshold")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("A")
                .with_order(12)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("ron")
                .with_display_name("On resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_unit("Ω")
                .with_order(13)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("roff")
                .with_display_name("Off resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1meg"))
                .with_unit("Ω")
                .with_order(14)
                .with_category("Electrical"),
        );
        sheet.add(smoothness_property(15));
        sheet.add(initial_state_property());
        sheet.add(switch_model_property());

        self.sheets.insert(ComponentType::ISwitch, sheet);
    }

    /// Register the ideal op-amp (ground-referenced VCVS behind a triangle).
    pub(in super::super) fn register_opamp(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("E1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("gain")
                .with_display_name("Open-loop gain")
                .with_description("Output voltage / differential input voltage (linear)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(100_000.0))
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        // Output rails. An ideal op-amp with no rails slams to gain times the
        // differential input, which is rarely the circuit anyone means; the
        // netlist generator lowers a limited op-amp to the same behavioral
        // `limit()` form the VCVS uses, so these carry the identical contract.
        sheet.add(
            PropertyDefinition::new("vmax")
                .with_display_name("Max output")
                .with_description("Positive output rail; left blank, the output has none")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("V")
                .with_order(40)
                .with_category("Limits"),
        );
        sheet.add(
            PropertyDefinition::new("vmin")
                .with_display_name("Min output")
                .with_description("Negative output rail; left blank, the output has none")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("V")
                .with_order(41)
                .with_category("Limits"),
        );

        self.sheets.insert(ComponentType::OpAmp, sheet);
    }

    /// Register the behavioral source (arbitrary V=/I= expression, B element).
    pub(in super::super) fn register_behavioral_source(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("B1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("value")
                .with_display_name("Expression")
                .with_description(
                    "V=<expr> makes a voltage output, I=<expr> a current output, \
                     e.g. V=V(a)*sqrt(V(b)) or I=1m+V(in)/100",
                )
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("V=0"))
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("m")
                .with_display_name("Multiplicity")
                .with_description(
                    "Parallel device count; applies to the I= form only, matching Xyce",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_range(0.0, 1e9)
                .with_order(11)
                .with_category("Electrical"),
        );
        // TC1/TC2 are the only other instance parameters a B line accepts; the
        // parser rejects the whole deck on anything else.
        sheet.add(
            PropertyDefinition::new("tc1")
                .with_display_name("Linear temp coefficient")
                .with_description("First-order temperature coefficient of the output")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("1/°C")
                .with_order(20)
                .with_category("Temperature"),
        );
        sheet.add(
            PropertyDefinition::new("tc2")
                .with_display_name("Quadratic temp coefficient")
                .with_description("Second-order temperature coefficient of the output")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("1/°C²")
                .with_order(21)
                .with_category("Temperature"),
        );

        self.sheets.insert(ComponentType::BehavioralSource, sheet);
    }

    /// Register the voltage-controlled switch (S element + SW model card).
    pub(in super::super) fn register_vswitch(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("S1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("vt")
                .with_display_name("Threshold voltage")
                .with_description("Control voltage at which the switch toggles")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("V")
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("vh")
                .with_display_name("Hysteresis voltage")
                .with_description("Half-width of the hysteresis band around the threshold")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("V")
                .with_order(11)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("ron")
                .with_display_name("On resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_unit("Ω")
                .with_order(12)
                .with_category("Electrical"),
        );
        sheet.add(
            PropertyDefinition::new("roff")
                .with_display_name("Off resistance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e12))
                .with_unit("Ω")
                .with_order(13)
                .with_category("Electrical"),
        );
        sheet.add(smoothness_property(14));
        sheet.add(initial_state_property());
        sheet.add(switch_model_property());

        self.sheets.insert(ComponentType::VSwitch, sheet);
    }

    /// Register VCVS (Voltage-Controlled Voltage Source) with commercial parameters
    pub(in super::super) fn register_vcvs(&mut self) {
        let mut sheet = PropertySheet::new();

        // Instance
        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("E1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        // Electrical - Gain
        sheet.add(
            PropertyDefinition::new("gain")
                .with_display_name("Voltage gain")
                .with_description("Output voltage / Input voltage (linear multiplier)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("m")
                .with_display_name("Multiplier")
                .with_description("Number of parallel sources")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(1.0))
                .with_range(1.0, 10000.0)
                .with_order(11)
                .with_category("Electrical"),
        );

        // Polynomial coefficients (for nonlinear behavior)
        sheet.add(
            PropertyDefinition::new("poly")
                .with_display_name("Poly coefficients")
                .with_description("Polynomial coefficients: output = c0 + c1*v + c2*v² + ...")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(20)
                .with_category("Polynomial"),
        );

        // AC/Small-signal parameters
        sheet.add(
            PropertyDefinition::new("ac_gain")
                .with_display_name("AC gain")
                .with_description("AC analysis gain (if different from DC)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(30)
                .with_category("AC"),
        );
        sheet.add(
            PropertyDefinition::new("ac_phase")
                .with_display_name("AC phase")
                .with_description("AC phase shift")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("°")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(31)
                .with_category("AC"),
        );

        // Limiting parameters
        sheet.add(
            PropertyDefinition::new("vmax")
                .with_display_name("Max output")
                .with_description("Highest output voltage; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("V")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(40)
                .with_category("Limits"),
        );
        sheet.add(
            PropertyDefinition::new("vmin")
                .with_display_name("Min output")
                .with_description("Lowest output voltage; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("V")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(41)
                .with_category("Limits"),
        );

        add_transfer_modes(&mut sheet, Transfer::Voltage);
        self.sheets.insert(ComponentType::Vcvs, sheet);
    }

    /// Register VCCS (Voltage-Controlled Current Source) with commercial parameters
    pub(in super::super) fn register_vccs(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("G1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        sheet.add(
            PropertyDefinition::new("gm")
                .with_display_name("Transconductance")
                .with_description("Output current / Input voltage")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-3))
                .with_unit("S")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("m")
                .with_display_name("Multiplier")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(1.0))
                .with_range(1.0, 10000.0)
                .with_order(11)
                .with_category("Electrical"),
        );

        // Polynomial
        sheet.add(
            PropertyDefinition::new("poly")
                .with_display_name("Poly coefficients")
                .with_description("Polynomial: output = c0 + c1*v + c2*v² ...")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(20)
                .with_category("Polynomial"),
        );

        // AC parameters
        sheet.add(
            PropertyDefinition::new("ac_gm")
                .with_display_name("AC transconductance")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("S")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(30)
                .with_category("AC"),
        );

        // Limiting
        sheet.add(
            PropertyDefinition::new("imax")
                .with_display_name("Max output")
                .with_description("Highest output current; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("A")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(40)
                .with_category("Limits"),
        );
        sheet.add(
            PropertyDefinition::new("imin")
                .with_display_name("Min output")
                .with_description("Lowest output current; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("A")
                .with_visibility(in_mode(GAIN_MODE))
                .with_order(41)
                .with_category("Limits"),
        );

        add_transfer_modes(&mut sheet, Transfer::Current);
        self.sheets.insert(ComponentType::Vccs, sheet);
    }

    /// Register CCVS (Current-Controlled Voltage Source) with commercial parameters
    pub(in super::super) fn register_ccvs(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("H1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        sheet.add(
            PropertyDefinition::new("rm")
                .with_display_name("Transresistance")
                .with_description("Output voltage / Input current")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1000.0))
                .with_unit("Ω")
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("m")
                .with_display_name("Multiplier")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(1.0))
                .with_range(1.0, 10000.0)
                .with_order(11)
                .with_category("Electrical"),
        );

        sheet.add(
            PropertyDefinition::new("vref")
                .with_display_name("Sensing branch")
                .with_description("Name of voltage source sensing control current")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(12)
                .with_category("Electrical"),
        );

        // Polynomial
        sheet.add(
            PropertyDefinition::new("poly")
                .with_display_name("Poly coefficients")
                .with_description("Polynomial: output = c0 + c1*i + c2*i² ...")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(20)
                .with_category("Polynomial"),
        );

        // Limiting
        sheet.add(
            PropertyDefinition::new("vmax")
                .with_display_name("Max output")
                .with_description("Highest output voltage; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("V")
                .with_order(40)
                .with_category("Limits"),
        );
        sheet.add(
            PropertyDefinition::new("vmin")
                .with_display_name("Min output")
                .with_description("Lowest output voltage; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("V")
                .with_order(41)
                .with_category("Limits"),
        );

        self.sheets.insert(ComponentType::Ccvs, sheet);
    }

    /// Register CCCS (Current-Controlled Current Source) with commercial parameters
    pub(in super::super) fn register_cccs(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("F1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        sheet.add(
            PropertyDefinition::new("gain")
                .with_display_name("Current gain")
                .with_description("Output current / Input current")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_order(10)
                .with_category("Electrical")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("m")
                .with_display_name("Multiplier")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(1.0))
                .with_range(1.0, 10000.0)
                .with_order(11)
                .with_category("Electrical"),
        );

        sheet.add(
            PropertyDefinition::new("vref")
                .with_display_name("Sensing branch")
                .with_description("Name of voltage source sensing control current")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(12)
                .with_category("Electrical"),
        );

        // Polynomial
        sheet.add(
            PropertyDefinition::new("poly")
                .with_display_name("Poly coefficients")
                .with_description("Polynomial: output = c0 + c1*i + c2*i² ...")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(20)
                .with_category("Polynomial"),
        );

        // Limiting
        sheet.add(
            PropertyDefinition::new("imax")
                .with_display_name("Max output")
                .with_description("Highest output current; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("A")
                .with_order(40)
                .with_category("Limits"),
        );
        sheet.add(
            PropertyDefinition::new("imin")
                .with_display_name("Min output")
                .with_description("Lowest output current; left blank, the output is not limited")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression(""))
                .with_unit("A")
                .with_order(41)
                .with_category("Limits"),
        );

        self.sheets.insert(ComponentType::Cccs, sheet);
    }
}
