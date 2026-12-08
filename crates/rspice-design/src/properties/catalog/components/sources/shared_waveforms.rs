//! Waveform families whose voltage and current sheets differ only in unit and
//! default instance name.
//!
//! SFFM, AM, PAT, TRNOISE and TRRANDOM all take the same arguments whichever
//! quantity they drive — ngspice even keeps the `V`-prefixed spellings (VO, VA,
//! VHI) on current sources — so each family is built once here and stamped
//! twice. That is the only way the two sheets cannot drift apart.

use super::*;

use crate::properties::TRRANDOM_DISTRIBUTIONS;

/// The quantity a source drives. Only the unit, the default instance name, and
/// the current-source amplitude defaults depend on it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Driven {
    Voltage,
    Current,
}

impl Driven {
    fn unit(self) -> &'static str {
        match self {
            Driven::Voltage => "V",
            Driven::Current => "A",
        }
    }

    fn default_name(self) -> &'static str {
        match self {
            Driven::Voltage => "V1",
            Driven::Current => "I1",
        }
    }

    /// A 1 V swing is a sensible placeholder; 1 A is not.
    fn full_scale(self) -> f64 {
        match self {
            Driven::Voltage => 1.0,
            Driven::Current => 1e-3,
        }
    }

    fn has_series_resistance(self) -> bool {
        self == Driven::Voltage
    }

    /// A level's label in this quantity's words: "Offset (VO)" on a voltage
    /// source, "Offset (IO)" on a current one. The card keeps ngspice's
    /// V-spelled argument either way; only the label follows the quantity.
    fn level(self, voltage: &'static str, current: &'static str) -> &'static str {
        match self {
            Driven::Voltage => voltage,
            Driven::Current => current,
        }
    }
}

fn instance_name(driven: Driven) -> PropertyDefinition {
    PropertyDefinition::new("name")
        .with_display_name("Instance name")
        .with_type(PropertyType::String)
        .with_default(PropertyValue::string(driven.default_name()))
        .with_order(0)
        .with_category("Instance")
        .required()
}

impl PropertyCatalog {
    /// SFFM(VO VA FC MDI FM TD PHASEM PHASEC).
    ///
    /// The fifth field is `fm`, which is what `SourceSpec::Sffm` and ngspice
    /// both call the modulating frequency. This sheet called it `FS` until the
    /// app was reconciled with the engine; a card authored under the old
    /// spelling is renamed as its component loads, so nothing downstream has
    /// two names to accept.
    ///
    /// FC and FM carry explicit defaults rather than ngspice's tstop-derived
    /// ones: a source placed on a schematic has to mean the same thing under
    /// every `.tran` stop time it is ever swept with.
    pub(super) fn create_sffm_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("vo")
                .with_display_name(driven.level("Offset (VO)", "Offset (IO)"))
                .with_description("Output offset")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(10)
                .with_category("SFFM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("va")
                .with_display_name(driven.level("Amplitude (VA)", "Amplitude (IA)"))
                .with_description("Carrier amplitude")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(driven.full_scale()))
                .with_unit(unit)
                .with_order(11)
                .with_category("SFFM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("fc")
                .with_display_name("Carrier freq (FC)")
                .with_description("Carrier frequency")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e6))
                .with_unit("Hz")
                .with_order(12)
                .with_category("SFFM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("mdi")
                .with_display_name("Mod index (MDI)")
                .with_description("Modulation index")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_order(13)
                .with_category("SFFM"),
        );
        sheet.add(
            PropertyDefinition::new("fm")
                .with_display_name("Modulating freq (FM)")
                .with_description("Signal (modulating) frequency")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e3))
                .with_unit("Hz")
                .with_order(14)
                .with_category("SFFM"),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("ngspice dialect only: output is exactly zero before this time")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(15)
                .with_category("SFFM"),
        );
        sheet.add(
            PropertyDefinition::new("phasem")
                .with_display_name("Mod phase (PHASEM)")
                .with_description("ngspice dialect only: modulation phase in degrees")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("°")
                .with_range(-360.0, 360.0)
                .with_order(16)
                .with_category("SFFM"),
        );
        sheet.add(
            PropertyDefinition::new("phasec")
                .with_display_name("Carrier phase (PHASEC)")
                .with_description("ngspice dialect only: carrier phase in degrees")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("°")
                .with_range(-360.0, 360.0)
                .with_order(17)
                .with_category("SFFM"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// AM(VO VMO VMA FM FC TD PHASEM PHASEC).
    ///
    /// The envelope is `VMO + VMA*sin(2*pi*FM*t + PHASEM)`, so leaving VMO at 0
    /// gives full (100 %) modulation with carrier suppression at the envelope
    /// zero crossings; raise it above VMA for an ordinary broadcast-style AM.
    pub(super) fn create_am_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("vo")
                .with_display_name(driven.level("Offset (VO)", "Offset (IO)"))
                .with_description("Overall output offset")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(10)
                .with_category("AM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("vmo")
                .with_display_name(driven.level("Mod offset (VMO)", "Mod offset (IMO)"))
                .with_description("Envelope offset; 0 gives full-depth modulation")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(11)
                .with_category("AM"),
        );
        sheet.add(
            PropertyDefinition::new("vma")
                .with_display_name(driven.level("Mod amplitude (VMA)", "Mod amplitude (IMA)"))
                .with_description("Envelope swing about the modulation offset")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(driven.full_scale()))
                .with_unit(unit)
                .with_order(12)
                .with_category("AM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("fm")
                .with_display_name("Mod freq (FM)")
                .with_description("Modulating frequency")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e3))
                .with_unit("Hz")
                .with_order(13)
                .with_category("AM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("fc")
                .with_display_name("Carrier freq (FC)")
                .with_description("Carrier frequency")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e6))
                .with_unit("Hz")
                .with_order(14)
                .with_category("AM")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("Output is exactly zero before this time")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(15)
                .with_category("AM"),
        );
        sheet.add(
            PropertyDefinition::new("phasem")
                .with_display_name("Mod phase (PHASEM)")
                .with_description("Modulation phase in degrees")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("°")
                .with_range(-360.0, 360.0)
                .with_order(16)
                .with_category("AM"),
        );
        sheet.add(
            PropertyDefinition::new("phasec")
                .with_display_name("Carrier phase (PHASEC)")
                .with_description("Carrier phase in degrees")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_unit("°")
                .with_range(-360.0, 360.0)
                .with_order(17)
                .with_category("AM"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// PAT(VHI VLO TD TR TF TSAMPLE DATA [R=n]).
    ///
    /// TR, TF, and TSAMPLE must all be strictly positive and DATA must be a
    /// B-prefixed bit string; the engine rejects the deck otherwise, so the
    /// defaults here are already valid.
    pub(super) fn create_pat_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("vhi")
                .with_display_name(driven.level("High level (VHI)", "High level (IHI)"))
                .with_description("Output for a 1 bit")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(driven.full_scale()))
                .with_unit(unit)
                .with_order(10)
                .with_category("Pattern")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("vlo")
                .with_display_name(driven.level("Low level (VLO)", "Low level (ILO)"))
                .with_description("Output for a 0 bit")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(11)
                .with_category("Pattern")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("data")
                .with_display_name("Bit pattern (DATA)")
                .with_description("B-prefixed bit string, for example b0101")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string("b0101"))
                .with_order(12)
                .with_category("Pattern")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("tsample")
                .with_display_name("Bit interval (TSAMPLE)")
                .with_description("Time held per bit; must be greater than zero")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-6))
                .with_unit("s")
                .with_order(13)
                .with_category("Pattern")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("Delay before the first bit; may be negative")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(14)
                .with_category("Pattern"),
        );
        sheet.add(
            PropertyDefinition::new("tr")
                .with_display_name("Rise time (TR)")
                .with_description("Low-to-high edge duration; must be greater than zero")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-9))
                .with_unit("s")
                .with_order(15)
                .with_category("Pattern"),
        );
        sheet.add(
            PropertyDefinition::new("tf")
                .with_display_name("Fall time (TF)")
                .with_description("High-to-low edge duration; must be greater than zero")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-9))
                .with_unit("s")
                .with_order(16)
                .with_category("Pattern"),
        );
        sheet.add(
            PropertyDefinition::new("repeat_count")
                .with_display_name("Repeat count (R)")
                .with_description("Extra pattern repetitions; -1 repeats forever")
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_range(-1.0, 1e9)
                .with_order(17)
                .with_category("Pattern"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// TRNOISE(NA NT NALPHA NAMP RTSAM RTSCAPT RTSEMT).
    ///
    /// The parser reads all seven positionally and defaults every omitted one
    /// to zero (`netlist/parser/source_specs.rs` `parse_trnoise_spec`, lines
    /// 562-626). NT must be positive whenever NA or NAMP is nonzero, 1/f
    /// injection needs 0 <= NALPHA < 2, and the RTS triple is all-or-nothing.
    pub(super) fn create_trnoise_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("dc")
                .with_display_name(match driven {
                    Driven::Voltage => "DC Voltage",
                    Driven::Current => "DC Current",
                })
                .with_description("Operating-point value; the noise itself is zero-mean")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(1)
                .with_category("DC"),
        );
        sheet.add(
            PropertyDefinition::new("na")
                .with_display_name("White RMS amplitude")
                .with_description("Gaussian white-noise RMS amplitude (0 disables)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1n"))
                .with_unit(unit)
                .with_order(10)
                .with_category("Noise"),
        );
        sheet.add(
            PropertyDefinition::new("nt")
                .with_display_name("Sample interval")
                .with_description("Noise sample timestep (must be > 0 when noise is enabled)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1u"))
                .with_unit("s")
                .with_order(11)
                .with_category("Noise"),
        );
        sheet.add(
            PropertyDefinition::new("nalpha")
                .with_display_name("1/f exponent")
                .with_description(
                    "Flicker-noise exponent, at least 0 and less than 2; 0 turns the 1/f noise off",
                )
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(0.0))
                .with_order(12)
                .with_category("Noise"),
        );
        sheet.add(
            PropertyDefinition::new("namp")
                .with_display_name("1/f amplitude")
                .with_description("Flicker-noise amplitude (0 disables the 1/f term)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(13)
                .with_category("Noise"),
        );
        // RTSAM/RTSCAPT/RTSEMT, the positional tail of the same card. The
        // engine synthesizes a real two-state telegraph from them
        // (`engine/transient/noise.rs` `add_rts_points`, lines 213-281): the
        // amplitude is the step height, and the two means are the dwell in the
        // low and high states respectively (`noise.rs:247-252`). They are an
        // all-or-nothing group — see `source_contract::trnoise_findings`.
        sheet.add(
            PropertyDefinition::new("rtsam")
                .with_display_name("RTS amplitude")
                .with_description("Random-telegraph step height (0 disables the RTS term)")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(14)
                .with_category("Random telegraph"),
        );
        sheet.add(
            PropertyDefinition::new("rtscapt")
                .with_display_name("Capture mean time")
                .with_description("Mean dwell in the low state; must pair with the emission time")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(15)
                .with_category("Random telegraph"),
        );
        sheet.add(
            PropertyDefinition::new("rtsemt")
                .with_display_name("Emission mean time")
                .with_description("Mean dwell in the high state; must pair with the capture time")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(16)
                .with_category("Random telegraph"),
        );

        Self::add_ac_params(&mut sheet, unit, 0.0);
        Self::add_distortion_params(&mut sheet, unit);
        Self::add_parasitics_params(&mut sheet, driven.has_series_resistance());
        sheet
    }

    /// TRRANDOM(TYPE TS TD PARAM1 PARAM2).
    ///
    /// The parser requires TYPE and TS and defaults TD to 0, PARAM1 to 1.0 and
    /// PARAM2 to 0 (`netlist/parser/source_specs.rs` `parse_trrandom_spec`,
    /// lines 663-728). TYPE is the one field that changes what the other two
    /// mean, so it leads the sheet and names its four distributions rather than
    /// asking anyone to remember which integer the card carries; the emitter
    /// writes the integer.
    ///
    /// PARAM1 carries no unit on purpose. It is an amplitude in the driven
    /// quantity under three of the four distributions and a mean count under
    /// Poisson, so a declared unit would be wrong a quarter of the time; the
    /// description names all four meanings instead.
    pub(super) fn create_trrandom_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("type")
                .with_display_name("Distribution (TYPE)")
                .with_description("Which distribution every sample is drawn from")
                .with_type(PropertyType::Enum)
                .with_default(PropertyValue::enumeration(
                    TRRANDOM_DISTRIBUTIONS[0],
                    TRRANDOM_DISTRIBUTIONS
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect(),
                ))
                .with_order(10)
                .with_category("Random")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("ts")
                .with_display_name("Sample interval (TS)")
                .with_description("How long each drawn value is held; must be greater than zero")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::expression("1u"))
                .with_unit("s")
                .with_order(11)
                .with_category("Random")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description("Drawing starts here; the output holds PARAM2 until then")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(12)
                .with_category("Random"),
        );
        sheet.add(
            PropertyDefinition::new("param1")
                .with_display_name("Spread (PARAM1)")
                .with_description(
                    "Half-range (uniform), standard deviation (Gaussian), mean (exponential) or \
                     the mean count lambda (Poisson)",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_order(13)
                .with_category("Random"),
        );
        sheet.add(
            PropertyDefinition::new("param2")
                .with_display_name("Offset (PARAM2)")
                .with_description("The level every draw is measured from, and the output before TD")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(14)
                .with_category("Random"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// File-backed PWL: `PWL FILE="path"` with the reader's scaling modifiers.
    ///
    /// The waveform itself lives in a CSV or WAV file rather than in the deck,
    /// so this sheet carries no point table — only the reference and the
    /// transforms applied to what the file contains. Every field here is one
    /// the netlist reader accepts, spelled the way it accepts it.
    pub(super) fn create_pwl_file_sheet(driven: Driven) -> PropertySheet {
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("file")
                .with_display_name("Data file")
                .with_description("CSV (time,value rows) or WAV file holding the waveform")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(10)
                .with_category("Data file")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time")
                .with_description(
                    "Time delay before the waveform starts; the source holds the file's first value until then",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(11)
                .with_category("Data file"),
        );
        sheet.add(
            PropertyDefinition::new("r")
                .with_display_name("Repeat from")
                .with_description(
                    "Source time the waveform repeats from after its last point; 0 repeats the whole file, blank never repeats",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::Expression(String::new()))
                .with_unit("s")
                .with_order(12)
                .with_category("Data file"),
        );

        // Scaling is applied to the file's own columns as it is read. The
        // engine rejects a non-positive or non-finite TSCALE, so the range is
        // the reader's, not a guess.
        sheet.add(
            PropertyDefinition::new("tscale")
                .with_display_name("Time scale")
                .with_description("Multiplies every time in the file")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_order(20)
                .with_category("Scaling"),
        );
        sheet.add(
            PropertyDefinition::new("vscale")
                .with_display_name("Value scale")
                .with_description("Multiplies every value in the file")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1.0))
                .with_order(21)
                .with_category("Scaling"),
        );
        sheet.add(
            PropertyDefinition::new("toffset")
                .with_display_name("Time offset")
                .with_description("Added to every time after scaling")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(22)
                .with_category("Scaling"),
        );
        sheet.add(
            PropertyDefinition::new("voffset")
                .with_display_name("Value offset")
                .with_description("Added to every value after scaling")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(driven.unit())
                .with_order(23)
                .with_category("Scaling"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// `LFSR(VLOW VHIGH TDELAY TRISE TFALL RATE SEED [TAPS])`, HSPICE's
    /// pseudo-random bit sequence, with Spectre's jitter names inside it.
    ///
    /// The register is stated by its length, whose standard maximal taps the
    /// netlister writes, or by explicit taps, which win; ADS's PRBS source
    /// offers the same two. The edge and delay fields share PULSE's names, so
    /// a change of type keeps them. The jitter is a group of its own, which
    /// the editor keeps under "More".
    pub(super) fn create_prbs_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new("vlow")
                .with_display_name(driven.level("Low level (VLOW)", "Low level (ILOW)"))
                .with_description("Output for a 0 bit")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(10)
                .with_category("PRBS")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("vhigh")
                .with_display_name(driven.level("High level (VHIGH)", "High level (IHIGH)"))
                .with_description("Output for a 1 bit")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(driven.full_scale()))
                .with_unit(unit)
                .with_order(11)
                .with_category("PRBS")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("rate")
                .with_display_name("Bit rate (RATE)")
                .with_description("Bits per second; each bit lasts 1 / RATE")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(100e6))
                .with_unit("bit/s")
                .with_order(12)
                .with_category("PRBS")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TDELAY)")
                .with_description(
                    "When the first bit starts; the output holds its level until then",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(13)
                .with_category("PRBS"),
        );
        sheet.add(
            PropertyDefinition::new("tr")
                .with_display_name("Rise time (TRISE)")
                .with_description("Low-to-high edge duration; must be greater than zero")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-9))
                .with_unit("s")
                .with_order(14)
                .with_category("PRBS"),
        );
        sheet.add(
            PropertyDefinition::new("tf")
                .with_display_name("Fall time (TFALL)")
                .with_description("High-to-low edge duration; must be greater than zero")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e-9))
                .with_unit("s")
                .with_order(15)
                .with_category("PRBS"),
        );
        sheet.add(
            PropertyDefinition::new("length")
                .with_display_name("Register length")
                .with_description(
                    "Stages of the shift register, 2 to 32; the netlist carries the standard \
                     maximal taps for this length unless taps are given",
                )
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(7.0))
                .with_range(2.0, 32.0)
                .with_unit("stages")
                .with_order(16)
                .with_category("PRBS"),
        );
        sheet.add(
            PropertyDefinition::new("seed")
                .with_display_name("Seed (SEED)")
                .with_description(
                    "The register's starting content as a whole number; its low bits must not \
                     all be zero",
                )
                .with_type(PropertyType::Number)
                .with_default(PropertyValue::number(1.0))
                .with_min(0.0, false)
                .with_order(17)
                .with_category("PRBS"),
        );
        sheet.add(
            PropertyDefinition::new("taps")
                .with_display_name("Feedback taps")
                .with_description(
                    "Explicit taps, such as 7 6; the largest is the register length. Leave it \
                     empty for the standard taps of the register length",
                )
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(18)
                .with_category("PRBS"),
        );

        // Jitter moves the edges, never the bits: Spectre's names, which the
        // HSPICE card accepts inside its parentheses.
        sheet.add(
            PropertyDefinition::new("rjrms")
                .with_display_name("Random jitter (RJRMS)")
                .with_description("RMS of a random shift of every edge")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("s")
                .with_order(20)
                .with_category("Jitter"),
        );
        sheet.add(
            PropertyDefinition::new("rjseed")
                .with_display_name("Jitter seed (RJSEED)")
                .with_description("Seed of the random jitter, a whole number")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_order(21)
                .with_category("Jitter"),
        );
        sheet.add(
            PropertyDefinition::new("pjamp")
                .with_display_name("Periodic jitter (PJAMP)")
                .with_description("Peak shift of every edge by the periodic jitter")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("s")
                .with_order(22)
                .with_category("Jitter"),
        );
        sheet.add(
            PropertyDefinition::new("pjfreq")
                .with_display_name("Jitter frequency (PJFREQ)")
                .with_description("Frequency of the periodic jitter")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::string(""))
                .with_unit("Hz")
                .with_order(23)
                .with_category("Jitter"),
        );
        sheet.add(
            PropertyDefinition::new("pjtype")
                .with_display_name("Jitter shape (PJTYPE)")
                .with_description("Shape of the periodic jitter")
                .with_type(PropertyType::Enum)
                .with_default(PropertyValue::enumeration(
                    "sine",
                    vec![
                        "sine".to_owned(),
                        "square".to_owned(),
                        "sawtooth".to_owned(),
                    ],
                ))
                .with_order(24)
                .with_category("Jitter"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// `SIN(VO VA FREQ TD THETA PHASE) TONE(VA FREQ PHASE) …`: one offset,
    /// delay and damping shared by the sine and every tone added to it.
    ///
    /// The added tones are one field, an amplitude, a frequency and a phase in
    /// degrees per tone, which the editor shows as a table. The sine's own
    /// fields keep SIN's names on each quantity, so a change of type between
    /// the two keeps them.
    pub(super) fn create_multi_tone_sheet(driven: Driven) -> PropertySheet {
        let unit = driven.unit();
        let (offset, amplitude) = match driven {
            Driven::Voltage => ("vo", "va"),
            Driven::Current => ("io", "ia"),
        };
        let mut sheet = PropertySheet::new();
        sheet.add(instance_name(driven));

        sheet.add(
            PropertyDefinition::new(offset)
                .with_display_name(driven.level("Offset (VO)", "Offset (IO)"))
                .with_description("The level every tone rides on")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit(unit)
                .with_order(10)
                .with_category("Multi-tone")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new(amplitude)
                .with_display_name(driven.level("Amplitude (VA)", "Amplitude (IA)"))
                .with_description("Peak amplitude of the first tone")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(driven.full_scale()))
                .with_unit(unit)
                .with_order(11)
                .with_category("Multi-tone")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("freq")
                .with_display_name("Frequency (FREQ)")
                .with_description("Frequency of the first tone")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(1e6))
                .with_unit("Hz")
                .with_order(12)
                .with_category("Multi-tone")
                .required(),
        );
        sheet.add(
            PropertyDefinition::new("td")
                .with_display_name("Delay time (TD)")
                .with_description(
                    "When the tones start; the output holds its value at TD until then",
                )
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("s")
                .with_order(13)
                .with_category("Multi-tone"),
        );
        sheet.add(
            PropertyDefinition::new("theta")
                .with_display_name("Damping (THETA)")
                .with_description("Damping factor every tone shares")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("1/s")
                .with_order(14)
                .with_category("Multi-tone"),
        );
        sheet.add(
            PropertyDefinition::new("phase")
                .with_display_name("Phase (PHASE)")
                .with_description("Phase of the first tone at TD")
                .with_type(PropertyType::Expression)
                .with_default(PropertyValue::number(0.0))
                .with_unit("deg")
                .with_order(15)
                .with_category("Multi-tone"),
        );
        sheet.add(
            PropertyDefinition::new("tones")
                .with_display_name("Added tones")
                .with_description("An amplitude, a frequency and a phase in degrees per added tone")
                .with_type(PropertyType::String)
                .with_default(PropertyValue::string(""))
                .with_order(16)
                .with_category("Multi-tone"),
        );

        Self::finish_source_sheet(&mut sheet, driven);
        sheet
    }

    /// The DC level, AC, distortion, parasitic, and noise blocks every
    /// source carries.
    fn finish_source_sheet(sheet: &mut PropertySheet, driven: Driven) {
        Self::add_dc_level(sheet, driven.unit());
        Self::add_ac_params(sheet, driven.unit(), 0.0);
        Self::add_distortion_params(sheet, driven.unit());
        Self::add_parasitics_params(sheet, driven.has_series_resistance());
        Self::add_noise_params(sheet);
    }
}
