//! The vocabulary of labels a device operating-point report may carry.
//!
//! A `circuit::DeviceOpEntry` names its device family,
//! its operating region and each reported quantity with a `&'static str`.
//! Frontends persist those reports and read them back by interning the stored
//! text into the same `&'static str`, so a reader can only restore a label it
//! already knows. That makes the emitter's label set part of the file format
//! rather than an internal detail: a family that reports a quantity nobody
//! listed writes a project that cannot be read, and refusing the write is the
//! only honest outcome left.
//!
//! `OpLabel` is that set, expressed as a type. It has no constructor from an
//! arbitrary string, so the report emitter cannot name a quantity the reader
//! would fail to resolve.
//!
//! A vocabulary of names is data, so this is a leaf: the device families that
//! emit a label and the circuit store that assembles the report both read
//! down into it. The reader's half lives in
//! `circuit::resolve_op_label` instead, because it also answers for
//! the labels a compiled Verilog-A catalog contributes and so has to reach the
//! device layer this module sits below.

/// A label that may appear in a persisted operating-point report.
///
/// Copy-cheap: the value is the interned text itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpLabel(&'static str);

impl OpLabel {
    /// The interned text this label is written as.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        self.0
    }

    /// Whether a fixed native observation names a physical intrinsic voltage.
    pub fn is_intrinsic_voltage_name(text: &str) -> bool {
        matches!(
            text,
            "vgs_intrinsic"
                | "vds_intrinsic"
                | "vgd_intrinsic"
                | "vbs_intrinsic"
                | "vbd_intrinsic"
                | "vgb_intrinsic"
                | "ves_intrinsic"
                | "ved_intrinsic"
                | "vge_intrinsic"
                | "vbody_backgate_intrinsic"
                | "vbe_intrinsic"
                | "vce_intrinsic"
                | "vbc_intrinsic"
                | "vcsub_intrinsic"
                | "vbsub_intrinsic"
                | "vesub_intrinsic"
                | "vak_intrinsic"
        )
    }

    /// A label supplied by the compiled Verilog-A catalog.
    ///
    /// Only the engine's circuit introspection, which holds that catalog, may
    /// call this: the catalog is the only authority that can vouch for such a
    /// label, `circuit::resolve_op_label` resolves it by asking the same
    /// catalog, and any other caller has nothing to check against. It is
    /// hidden rather than restricted only because the catalog lives in a
    /// crate above this one.
    #[cfg(feature = "veriloga-builtins-base")]
    #[inline]
    #[doc(hidden)]
    pub const fn generated(text: &'static str) -> Self {
        Self(text)
    }
}

impl std::fmt::Display for OpLabel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl PartialEq<str> for OpLabel {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for OpLabel {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<OpLabel> for str {
    fn eq(&self, other: &OpLabel) -> bool {
        self == other.0
    }
}

impl PartialEq<OpLabel> for &str {
    fn eq(&self, other: &OpLabel) -> bool {
        *self == other.0
    }
}

/// Declare the vocabulary once: the constants the emitter writes, the listing
/// a consumer checks itself against, and the reader's lookup are all the same
/// table, so none of them can be extended without the others.
macro_rules! op_labels {
    ($($(#[$attr:meta])* $name:ident = $text:literal,)+) => {
        impl OpLabel {
            $($(#[$attr])* pub const $name: Self = Self($text);)+
        }

        /// Every label this build's emitters can produce, apart from those a
        /// generated Verilog-A catalog contributes.
        pub const OP_LABELS: &[OpLabel] = &[$(OpLabel::$name,)+];

        /// The fixed half of the vocabulary, which every build resolves
        /// identically. `crate::circuit` composes the catalog's half onto it.
        #[doc(hidden)]
        pub fn declared_op_label(text: &str) -> Option<&'static str> {
            match text {
                $($text => Some($text),)+
                _ => None,
            }
        }
    };
}

op_labels! {
    // Device families.
    MOSFET = "MOSFET",
    MOS9 = "MOS9",
    BSIM3 = "BSIM3",
    BSIM4 = "BSIM4",
    B3SOIFD = "B3SOIFD",
    B3SOIDD = "B3SOIDD",
    B3SOIPD = "B3SOIPD",
    VDMOS = "VDMOS",
    BJT = "BJT",
    DIODE = "DIODE",
    RESISTOR = "RESISTOR",
    CAPACITOR = "CAPACITOR",
    JFET = "JFET",
    JFET2 = "JFET2",
    JFET2_XYCE = "JFET2_XYCE",
    MESFET = "MESFET",
    HFET1 = "HFET1",
    HFET2 = "HFET2",
    NONLINEAR_CORE = "NONLINEAR_CORE",
    ELECTRONIC_LOAD = "ELECTRONIC_LOAD",
    NPORT = "NPORT",
    /// A runtime-compiled Verilog-A module, whose own names label its report.
    VERILOGA = "VERILOGA",
    /// The multi-bit converters, by their code models.
    ADC = "adc",
    DAC = "dac",

    // Operating regions.
    CUTOFF = "cutoff",
    LINEAR = "linear",
    TRIODE = "triode",
    SATURATION = "saturation",
    QUASI_SATURATION = "quasi-saturation",
    SUBTHRESHOLD = "subthreshold",
    BODY_DIODE = "body-diode",
    ACTIVE = "active",
    REVERSE = "reverse",
    FORWARD = "forward",
    // An electronic load holding its setpoint, bending at its knee, bent
    // onto its current limit, or waiting for its turn-on voltage.
    REGULATING = "regulating",
    BELOW_KNEE = "below the knee",
    CURRENT_LIMITED = "current-limited",
    BELOW_TURN_ON = "off below turn-on",

    // Reported quantities.
    /// A converter's word as a number: signed in two's complement.
    CODE = "code",
    /// An ADC's over-range flag, 1 while high.
    OVR = "ovr",
    /// An ADC's analog input, in volts.
    IN = "in",
    /// A DAC's voltage output, in volts.
    OUT = "out",
    /// A DAC's current output, in amperes.
    IOUT = "iout",
    ID = "id",
    IG = "ig",
    IS = "is",
    IC = "ic",
    IB = "ib",
    IE = "ie",
    IGS = "igs",
    IGD = "igd",
    IDIODE = "idiode",
    VD = "vd",
    VGS = "vgs",
    VDS = "vds",
    VBS = "vbs",
    VBE = "vbe",
    VCE = "vce",
    // Physical, signed differences at intrinsic electrical nodes (no type folding).
    INTRINSIC_VGS = "vgs_intrinsic",
    INTRINSIC_VDS = "vds_intrinsic",
    INTRINSIC_VGD = "vgd_intrinsic",
    INTRINSIC_VBS = "vbs_intrinsic",
    INTRINSIC_VBD = "vbd_intrinsic",
    INTRINSIC_VGB = "vgb_intrinsic",
    INTRINSIC_VES = "ves_intrinsic",
    INTRINSIC_VED = "ved_intrinsic",
    INTRINSIC_VGE = "vge_intrinsic",
    INTRINSIC_VBODY_BACKGATE = "vbody_backgate_intrinsic",
    INTRINSIC_VBE = "vbe_intrinsic",
    INTRINSIC_VCE = "vce_intrinsic",
    INTRINSIC_VBC = "vbc_intrinsic",
    INTRINSIC_VCSUB = "vcsub_intrinsic",
    INTRINSIC_VBSUB = "vbsub_intrinsic",
    INTRINSIC_VESUB = "vesub_intrinsic",
    INTRINSIC_VAK = "vak_intrinsic",
    VTH = "vth",
    VDSAT = "vdsat",
    OUTPUT_VDSAT = "output_vdsat",
    GM = "gm",
    GDS = "gds",
    GD = "gd",
    CD = "cd",
    QD = "qd",
    // Sidewall junction of a diode whose RSW gives it a node of its own.
    VDSW = "vdsw",
    IDSW = "idsw",
    GDSW = "gdsw",
    CDSW = "cdsw",
    GMB = "gmb",
    GMBS = "gmbs",
    GPI = "gpi",
    GMU = "gmu",
    GO = "go",
    CPI = "cpi",
    CMU = "cmu",
    QBE = "qbe",
    QBC = "qbc",
    BETA = "beta",
    POWER = "power",
    // A two-terminal load's current, voltage and conductance.
    I = "i",
    V = "v",
    G = "g",
    R = "r",
    C = "c",
    TEMP = "temp",
    M = "m",
    H = "h",
    B = "b",
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_declared_label_resolves_to_itself() {
        for label in OP_LABELS {
            assert_eq!(
                declared_op_label(label.as_str()),
                Some(label.as_str()),
                "{label} is declared but does not resolve"
            );
        }
    }

    #[test]
    fn the_vocabulary_has_no_duplicate_text() {
        let mut seen = std::collections::HashSet::new();
        for label in OP_LABELS {
            assert!(
                seen.insert(label.as_str()),
                "{label} is declared twice; the reader would resolve only the first"
            );
        }
    }

    #[test]
    fn text_outside_the_vocabulary_does_not_resolve() {
        assert_eq!(declared_op_label("not-a-reported-quantity"), None);
        assert_eq!(declared_op_label("ID"), None, "labels are case-sensitive");
    }
}
