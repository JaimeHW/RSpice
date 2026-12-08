//! Property sheets for time-varying voltage sources: pulse, sine, PWL, and
//! exponential. The families that exist identically for both quantities — SFFM,
//! AM, PAT, TRNOISE — are built in `shared_waveforms`.

use super::*;

impl PropertyCatalog {
    /// Register Pulse Voltage Source with all SPICE PULSE parameters
    pub(super) fn register_vsource_pulse(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("V1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        // PULSE(V1 V2 TD TR TF PW PER)
        sheet.add(
            PropertyDefinition::new("v1")
                .with_display_name("Initial value (V1)")
                .with_description("Initial voltage before pulse")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("V")
                .with_order(10)
                .with_category("Pulse")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("v2")
                .with_display_name("Pulsed value (V2)")
                .with_description("Voltage during pulse")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_unit("V")
                .with_order(11)
                .with_category("Pulse")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("Time delay before first pulse")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(12)
                .with_category("Pulse"),
        );
        sheet.add(
            PropertyDefinition::new("tr")
                .with_display_name("Rise time (TR)")
                .with_description("Rise time from V1 to V2")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-9))
                .with_unit("s")
                .with_order(13)
                .with_category("Pulse"),
        );
        sheet.add(
            PropertyDefinition::new("tf")
                .with_display_name("Fall time (TF)")
                .with_description("Fall time from V2 to V1")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-9))
                .with_unit("s")
                .with_order(14)
                .with_category("Pulse"),
        );
        sheet.add(
            PropertyDefinition::new("pw")
                .with_display_name("Pulse width (PW)")
                .with_description("Duration at V2")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-6))
                .with_unit("s")
                .with_order(15)
                .with_category("Pulse"),
        );
        sheet.add(
            PropertyDefinition::new("per")
                .with_display_name("Period (PER)")
                .with_description("Period of the pulse train; blank fires one pulse")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("s")
                .with_order(16)
                .with_category("Pulse"),
        );
        sheet.add(
            PropertyDefinition::new("np")
                .with_display_name("Pulse count (NP)")
                .with_description(
                    "How many periods the train runs for; 0 runs for the whole analysis",
                )
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_range(0.0, 1e9)
                .with_order(17)
                .with_category("Pulse"),
        );

        // Spectre-parity categories: DC level, AC, Distortion, Parasitics, Noise
        Self::add_dc_level(&mut sheet, "V");
        Self::add_ac_params(&mut sheet, "V", 0.0);
        Self::add_distortion_params(&mut sheet, "V");
        Self::add_parasitics_params(&mut sheet, true);
        Self::add_noise_params(&mut sheet);

        self.sheets.insert(ComponentType::VoltageSourcePulse, sheet);
    }

    /// Register Sinusoidal Voltage Source with all SPICE SIN parameters
    pub(super) fn register_vsource_sin(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("V1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        // SIN(VO VA FREQ TD THETA PHASE)
        sheet.add(
            PropertyDefinition::new("vo")
                .with_display_name("DC offset (VO)")
                .with_description("DC offset voltage")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("V")
                .with_order(10)
                .with_category("Sinusoid")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("va")
                .with_display_name("Amplitude (VA)")
                .with_description("Peak amplitude")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_unit("V")
                .with_order(11)
                .with_category("Sinusoid")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("freq")
                .with_display_name("Frequency (FREQ)")
                .with_description("Frequency in Hz")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e6))
                .with_unit("Hz")
                .with_order(12)
                .with_category("Sinusoid")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("Time delay before sinusoid starts")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(13)
                .with_category("Sinusoid"),
        );
        sheet.add(
            PropertyDefinition::new("theta")
                .with_display_name("Damping (THETA)")
                .with_description("Damping factor (1/tau)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("1/s")
                .with_order(14)
                .with_category("Sinusoid"),
        );
        sheet.add(
            PropertyDefinition::new("phase")
                .with_display_name("Phase (PHASE)")
                .with_description("Phase offset in degrees")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("°")
                .with_order(15)
                .with_category("Sinusoid"),
        );
        sheet.add(
            PropertyDefinition::new("ncycles")
                .with_display_name("Burst cycles (NCYCLES)")
                .with_description(
                    "How many cycles the sine runs before it stops; blank runs for the whole analysis",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("cycles")
                .with_order(16)
                .with_category("Sinusoid"),
        );

        // Spectre-parity categories: DC level, AC, Distortion, Parasitics, Noise
        Self::add_dc_level(&mut sheet, "V");
        Self::add_ac_params(&mut sheet, "V", 0.0);
        Self::add_distortion_params(&mut sheet, "V");
        Self::add_parasitics_params(&mut sheet, true);
        Self::add_noise_params(&mut sheet);

        self.sheets.insert(ComponentType::VoltageSourceSin, sheet);
    }

    /// Register PWL (Piecewise Linear) Voltage Source
    pub(super) fn register_vsource_pwl(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("V1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        // PWL data string (time-value pairs)
        sheet.add(
            PropertyDefinition::new("pwl_data")
                .with_display_name("PWL data")
                .with_description("Time-value pairs: t1 v1 t2 v2 ...")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("0 0 1u 1 2u 0"))
                .with_order(10)
                .with_category("PWL")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("Time delay before PWL starts")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(11)
                .with_category("PWL"),
        );
        sheet.add(
            PropertyDefinition::new("r")
                .with_display_name("Repeat from (R)")
                .with_description(
                    "Time in the point list the waveform repeats from after its last point; 0 repeats the whole list, blank never repeats",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::Expression(String::new()))
                .with_unit("s")
                .with_order(12)
                .with_category("PWL"),
        );

        // Spectre-parity categories: DC level, AC, Distortion, Parasitics, Noise
        Self::add_dc_level(&mut sheet, "V");
        Self::add_ac_params(&mut sheet, "V", 0.0);
        Self::add_distortion_params(&mut sheet, "V");
        Self::add_parasitics_params(&mut sheet, true);
        Self::add_noise_params(&mut sheet);

        self.sheets.insert(ComponentType::VoltageSourcePwl, sheet);
    }

    /// Register Exponential Voltage Source
    pub(super) fn register_vsource_exp(&mut self) {
        let mut sheet = PropertySheet::new();

        sheet.add(
            PropertyDefinition::new("name")
                .with_display_name("Instance name")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("V1"))
                .with_order(0)
                .with_category("Instance")
                .required(),
        );

        // EXP(V1 V2 TD1 TAU1 TD2 TAU2)
        sheet.add(
            PropertyDefinition::new("v1")
                .with_display_name("Initial value (V1)")
                .with_description("Initial voltage")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("V")
                .with_order(10)
                .with_category("Exponential")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("v2")
                .with_display_name("Peak value (V2)")
                .with_description("Target voltage of first exponential")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_unit("V")
                .with_order(11)
                .with_category("Exponential")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td1")
                .with_display_name("Rise delay (TD1)")
                .with_description("Time delay for rising exponential")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(12)
                .with_category("Exponential"),
        );
        sheet.add(
            PropertyDefinition::new("tau1")
                .with_display_name("Rise time const (TAU1)")
                .with_description("Time constant for rising exponential")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-6))
                .with_unit("s")
                .with_order(13)
                .with_category("Exponential"),
        );
        sheet.add(
            PropertyDefinition::new("td2")
                .with_display_name("Fall delay (TD2)")
                .with_description(
                    "Time delay for falling exponential; blank has no fall, so the source only rises",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("s")
                .with_order(14)
                .with_category("Exponential"),
        );
        sheet.add(
            PropertyDefinition::new("tau2")
                .with_display_name("Fall time const (TAU2)")
                .with_description("Time constant for falling exponential")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-6))
                .with_unit("s")
                .with_order(15)
                .with_category("Exponential"),
        );
        sheet.add(
            PropertyDefinition::new("period")
                .with_display_name("Repeat period (PERIOD)")
                .with_description(
                    "Time from one pulse's start to the next; blank fires the pulse once",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("s")
                .with_order(16)
                .with_category("Exponential"),
        );
        sheet.add(
            PropertyDefinition::new("count")
                .with_display_name("Pulse count (N)")
                .with_description(
                    "How many pulses the repeat fires; blank repeats for the whole analysis",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("pulses")
                .with_order(17)
                .with_category("Exponential"),
        );

        // Spectre-parity categories: DC level, AC, Distortion, Parasitics, Noise
        Self::add_dc_level(&mut sheet, "V");
        Self::add_ac_params(&mut sheet, "V", 0.0);
        Self::add_distortion_params(&mut sheet, "V");
        Self::add_parasitics_params(&mut sheet, true);
        Self::add_noise_params(&mut sheet);

        self.sheets.insert(ComponentType::VoltageSourceExp, sheet);
    }
}
