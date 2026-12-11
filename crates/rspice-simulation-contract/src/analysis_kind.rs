//! Analysis kinds and their availability.
//!
//! Which analyses exist, and whether each is available for the current
//! design and license. An unavailable analysis is shown with its reason
//! rather than hidden, so the product does not silently omit capability.

use serde::{Deserialize, Serialize};

/// Re-exported so the plan layer keeps naming the tier it reads, while the tier
/// itself lives beside the execution tag that a sealed receipt retains.
pub use rspice_results::analysis_tag::AnalysisAvailability;
use rspice_results::analysis_tag::CanonicalAnalysisKind;

/// Canonical identity of an analysis kind supported by the current engine.
///
/// Serialized names are stable product IDs. Numeric indices exist only for
/// deterministic migration from the current singleton setup model; they are
/// never analysis-instance identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AnalysisKind {
    #[serde(rename = "op")]
    OperatingPoint,
    #[serde(rename = "tran")]
    Transient,
    #[serde(rename = "ac")]
    Ac,
    #[serde(rename = "dc")]
    DcSweep,
    #[serde(rename = "noise")]
    Noise,
    #[serde(rename = "pz")]
    PoleZero,
    #[serde(rename = "sens")]
    Sensitivity,
    #[serde(rename = "pss")]
    Pss,
    #[serde(rename = "stb")]
    Stb,
    #[serde(rename = "hb")]
    HarmonicBalance,
    #[serde(rename = "sp")]
    SParameter,
    #[serde(rename = "pac")]
    Pac,
    #[serde(rename = "pnoise")]
    Pnoise,
    #[serde(rename = "pxf")]
    Pxf,
    #[serde(rename = "pstb")]
    Pstb,
    #[serde(rename = "xf")]
    TransferFunction,
    #[serde(rename = "envelope")]
    Envelope,
    #[serde(rename = "fourier")]
    Fourier,
    #[serde(rename = "disto")]
    Disto,
    #[serde(rename = "qpss")]
    Qpss,
    #[serde(rename = "hbsp")]
    Hbsp,
    #[serde(rename = "hbnoise")]
    Hbnoise,
    #[serde(rename = "psp")]
    Psp,
    #[serde(rename = "qpac")]
    Qpac,
    #[serde(rename = "qpnoise")]
    Qpnoise,
    #[serde(rename = "qpxf")]
    Qpxf,
    #[serde(rename = "dcmatch")]
    DcMismatch,
    #[serde(rename = "acmatch")]
    AcMismatch,
    #[serde(rename = "acdata")]
    AcData,
    #[serde(rename = "fft")]
    Fft,
    #[serde(rename = "hbac")]
    Hbac,
    #[serde(rename = "qpsp")]
    Qpsp,
    #[serde(rename = "hbstb")]
    Hbstb,
}

impl AnalysisKind {
    /// All plan-recognized kinds in the stable historical-index order.
    pub const ALL: [Self; 33] = [
        Self::OperatingPoint,
        Self::Transient,
        Self::Ac,
        Self::DcSweep,
        Self::Noise,
        Self::PoleZero,
        Self::Sensitivity,
        Self::Pss,
        Self::Stb,
        Self::HarmonicBalance,
        Self::SParameter,
        Self::Pac,
        Self::Pnoise,
        Self::Pxf,
        Self::Pstb,
        Self::TransferFunction,
        Self::Envelope,
        Self::Fourier,
        Self::Disto,
        Self::Qpss,
        Self::Hbsp,
        Self::Hbnoise,
        Self::Psp,
        Self::Qpac,
        Self::Qpnoise,
        Self::Qpxf,
        Self::DcMismatch,
        Self::AcData,
        Self::Fft,
        Self::Hbac,
        Self::AcMismatch,
        Self::Qpsp,
        Self::Hbstb,
    ];

    /// The catalogue's order: group by group, in [`Self::group`]'s order, and
    /// within a group the order a designer reaches for them. This is separate
    /// from [`Self::ALL`] so the historical singleton indices remain stable.
    ///
    /// Monte Carlo is not offered: it is a run mode of Corners & sweeps, where
    /// every analysis of the plan runs per trial.
    pub const MANIFEST_ORDER: [Self; 33] = [
        // Core
        Self::OperatingPoint,
        Self::DcSweep,
        Self::Transient,
        Self::Ac,
        Self::Noise,
        // Small-signal
        Self::Stb,
        Self::PoleZero,
        Self::TransferFunction,
        Self::Sensitivity,
        Self::DcMismatch,
        Self::AcMismatch,
        Self::SParameter,
        Self::Disto,
        Self::AcData,
        // Periodic
        Self::Pss,
        Self::HarmonicBalance,
        Self::Pac,
        Self::Hbac,
        Self::Hbstb,
        Self::Pnoise,
        Self::Pxf,
        Self::Psp,
        Self::Pstb,
        Self::Hbsp,
        Self::Hbnoise,
        Self::Envelope,
        // Quasi-periodic
        Self::Qpss,
        Self::Qpac,
        Self::Qpnoise,
        Self::Qpxf,
        Self::Qpsp,
        // On another analysis
        Self::Fourier,
        Self::Fft,
    ];

    /// Stable canonical manifest ID.
    pub const fn stable_id(self) -> &'static str {
        match self {
            Self::OperatingPoint => "op",
            Self::Transient => "tran",
            Self::Ac => "ac",
            Self::DcSweep => "dc",
            Self::Noise => "noise",
            Self::PoleZero => "pz",
            Self::Sensitivity => "sens",
            Self::Pss => "pss",
            Self::Stb => "stb",
            Self::HarmonicBalance => "hb",
            Self::SParameter => "sp",
            Self::Pac => "pac",
            Self::Pnoise => "pnoise",
            Self::Pxf => "pxf",
            Self::Pstb => "pstb",
            Self::TransferFunction => "xf",
            Self::Envelope => "envelope",
            Self::Fourier => "fourier",
            Self::Disto => "disto",
            Self::Qpss => "qpss",
            Self::Hbsp => "hbsp",
            Self::Hbnoise => "hbnoise",
            Self::Psp => "psp",
            Self::Qpac => "qpac",
            Self::Qpnoise => "qpnoise",
            Self::Qpxf => "qpxf",
            Self::DcMismatch => "dcmatch",
            Self::AcMismatch => "acmatch",
            Self::AcData => "acdata",
            Self::Fft => "fft",
            Self::Hbac => "hbac",
            Self::Qpsp => "qpsp",
            Self::Hbstb => "hbstb",
        }
    }

    /// Index of this kind in [`Self::ALL`], which the singleton setup
    /// projection and the analysis pickers use.
    pub const fn singleton_index(self) -> usize {
        match self {
            Self::OperatingPoint => 0,
            Self::Transient => 1,
            Self::Ac => 2,
            Self::DcSweep => 3,
            Self::Noise => 4,
            Self::PoleZero => 5,
            Self::Sensitivity => 6,
            Self::Pss => 7,
            Self::Stb => 8,
            Self::HarmonicBalance => 9,
            Self::SParameter => 10,
            Self::Pac => 11,
            Self::Pnoise => 12,
            Self::Pxf => 13,
            Self::Pstb => 14,
            Self::TransferFunction => 15,
            Self::Envelope => 16,
            Self::Fourier => 17,
            Self::Disto => 18,
            Self::Qpss => 19,
            Self::Hbsp => 20,
            Self::Hbnoise => 21,
            Self::Psp => 22,
            Self::Qpac => 23,
            Self::Qpnoise => 24,
            Self::Qpxf => 25,
            Self::DcMismatch => 26,
            Self::AcData => 27,
            Self::Fft => 28,
            Self::Hbac => 29,
            Self::AcMismatch => 30,
            Self::Qpsp => 31,
            Self::Hbstb => 32,
        }
    }

    /// The kind's name, as the catalogue and the analysis list show it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::OperatingPoint => "Operating point",
            Self::Transient => "Transient",
            Self::Ac => "AC",
            Self::DcSweep => "DC sweep",
            Self::Noise => "Noise",
            Self::PoleZero => "Pole-zero",
            Self::Sensitivity => "Sensitivity",
            Self::Pss => "Periodic steady state",
            Self::Stb => "Stability",
            Self::HarmonicBalance => "Harmonic balance",
            Self::SParameter => "S-parameters",
            Self::Pac => "Periodic AC",
            Self::Pnoise => "Periodic noise",
            Self::Pxf => "Periodic transfer",
            Self::Pstb => "Periodic loop gain",
            Self::TransferFunction => "Transfer function",
            Self::Envelope => "Envelope",
            Self::Fourier => "Fourier",
            Self::Disto => "Distortion",
            Self::Qpss => "Quasi-periodic steady state",
            Self::Hbsp => "Large-signal S-parameters",
            Self::Hbnoise => "Harmonic-balance noise",
            Self::Psp => "Periodic S-parameters",
            Self::Qpac => "Quasi-periodic AC",
            Self::Qpnoise => "Quasi-periodic noise",
            Self::Qpxf => "Quasi-periodic transfer",
            Self::DcMismatch => "DC mismatch",
            Self::AcMismatch => "AC mismatch",
            Self::AcData => "AC at listed frequencies",
            Self::Fft => "FFT spectrum",
            Self::Hbac => "Harmonic-balance AC",
            Self::Qpsp => "Quasi-periodic S-parameters",
            Self::Hbstb => "Harmonic-balance loop gain",
        }
    }

    /// The card this kind writes into the deck, as the netlist spells it, or
    /// `None` for a kind the deck carries only as a comment the runner reads:
    /// the network and noise analyses taken around a
    /// periodic or harmonic-balance steady state.
    ///
    /// Stated rather than derived because the catalogue names it before any
    /// draft exists; `directive_parse_ratchet` holds every kind's emitted
    /// directive to it, so the two cannot drift.
    pub const fn card(self) -> Option<&'static str> {
        Some(match self {
            Self::OperatingPoint => ".op",
            Self::Transient => ".tran",
            Self::Ac | Self::AcData => ".ac",
            Self::DcSweep => ".dc",
            Self::Noise => ".noise",
            Self::PoleZero => ".pz",
            Self::Sensitivity => ".sens",
            Self::Pss => ".pss",
            Self::Stb | Self::Hbstb => ".stb",
            Self::HarmonicBalance => ".hb",
            Self::SParameter => ".sp",
            Self::Pac | Self::Hbac => ".pac",
            Self::Pnoise => ".pnoise",
            Self::Pxf => ".pxf",
            Self::Pstb => ".pstb",
            Self::TransferFunction => ".tf",
            Self::Envelope => ".envlp",
            Self::Fourier => ".four",
            Self::Disto => ".disto",
            Self::Qpss => ".qpss",
            Self::Hbsp | Self::Hbnoise | Self::Psp => return None,
            Self::Qpac => ".qpac",
            Self::Qpnoise => ".qpnoise",
            Self::Qpxf => ".qpxf",
            Self::Qpsp => ".qpsp",
            Self::DcMismatch => ".dcmatch",
            Self::AcMismatch => ".acmatch",
            Self::Fft => ".fft",
        })
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::OperatingPoint => "OP",
            Self::Transient => "TRAN",
            Self::Ac => "AC",
            Self::DcSweep => "DC",
            Self::Noise => "NOISE",
            Self::PoleZero => "PZ",
            Self::Sensitivity => "SENS",
            Self::Stb => "STB",
            Self::TransferFunction => "XF",
            Self::Pss => "PSS",
            Self::Qpss => "QPSS",
            Self::HarmonicBalance => "HB",
            Self::SParameter => "SP",
            Self::Hbsp => "HBSP",
            Self::Hbnoise => "HBNOISE",
            Self::Envelope => "ENV",
            Self::Pac => "PAC",
            Self::Pnoise => "PNOISE",
            Self::Pxf => "PXF",
            Self::Pstb => "PSTB",
            Self::Psp => "PSP",
            Self::Qpac => "QPAC",
            Self::Qpnoise => "QPNOISE",
            Self::Qpxf => "QPXF",
            Self::Qpsp => "QPSP",
            Self::DcMismatch => "DCMATCH",
            Self::AcMismatch => "ACMATCH",
            Self::Fourier => "FOUR",
            Self::Disto => "DISTO",
            Self::AcData => "ACTAB",
            Self::Fft => "FFT",
            Self::Hbac => "HBAC",
            Self::Hbstb => "HBSTB",
        }
    }

    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Transient => "TR",
            Self::Noise => "N",
            Self::Sensitivity => "SE",
            Self::Qpss => "QPSS",
            Self::Hbsp => "HSP",
            Self::Hbnoise => "HN",
            Self::Envelope => "ENV",
            Self::Pnoise => "PN",
            Self::Pstb => "PST",
            Self::Qpnoise => "QPN",
            Self::DcMismatch => "DM",
            Self::AcMismatch => "AM",
            Self::Fourier => "FO",
            Self::Disto => "DI",
            Self::AcData => "ACT",
            Self::Fft => "FFT",
            other => other.code(),
        }
    }

    /// What a designer reads the kind for, in one line.
    pub const fn detail(self) -> &'static str {
        match self {
            Self::OperatingPoint => "DC solution and every device's operating point",
            Self::Transient => "Response over time; transient noise is a block of its form",
            Self::Ac => "Small-signal response over frequency",
            Self::AcData => "Small-signal response at frequencies you list",
            Self::DcSweep => "Sweep a source, the temperature, a variable or a device parameter",
            Self::Noise => "Output and input-referred noise over frequency",
            Self::PoleZero => "Poles and zeros of one transfer function",
            Self::Sensitivity => {
                "How one output moves with each device, model and design parameter"
            }
            Self::Stb => "Loop gain, phase margin and gain margin at a probe",
            Self::TransferFunction => {
                "DC gain from one source to one output, with input and output resistance"
            }
            Self::Pss => "Large-signal periodic operating point, driven or free-running",
            Self::Qpss => "Operating point under two or more unrelated tones",
            Self::HarmonicBalance => "Periodic steady state solved in frequency, one tone or many",
            Self::SParameter => "Network parameters at the ports, with Touchstone export",
            Self::Hbsp => "Network parameters around a harmonic-balance steady state",
            Self::Hbnoise => "Noise around a harmonic-balance steady state, with folding",
            Self::Envelope => "A modulated carrier followed over many periods",
            Self::Pac => "Small-signal response around a periodic steady state",
            Self::Hbac => "Small-signal response around a harmonic-balance steady state",
            Self::Hbstb => {
                "Loop gain, phase margin and gain margin at a probe, around a harmonic-balance \
                 steady state"
            }
            Self::Pnoise => "Noise of a periodically driven circuit, with folding",
            Self::Pxf => "Gain from one input to one output, sideband to sideband, around a PSS",
            Self::Pstb => {
                "Loop gain, phase margin and gain margin at a probe, around a periodic steady \
                 state"
            }
            Self::Psp => "Network parameters around a periodic steady state",
            Self::Qpac => "Small-signal response around a QPSS",
            Self::Qpnoise => "Noise around a quasi-periodic steady state",
            Self::Qpxf => "Gain from one input to one output around a QPSS",
            Self::Qpsp => "Network parameters between the sidebands of a QPSS",
            Self::DcMismatch => "Output offset from device mismatch, by contributor",
            Self::AcMismatch => {
                "Response spread from device mismatch over frequency, by contributor"
            }
            Self::Fourier => "Harmonics and distortion of a transient's waveform",
            Self::Fft => "Spectrum of a transient's waveform",
            Self::Disto => "Second- and third-order distortion over a band, from one tone or two",
        }
    }

    /// The catalogue group the kind is listed under. Every group holds more
    /// than one kind: a group of one is folded into its neighbour.
    pub const fn group(self) -> &'static str {
        match self {
            Self::OperatingPoint | Self::DcSweep | Self::Transient | Self::Ac | Self::Noise => {
                "Core"
            }
            Self::Stb
            | Self::PoleZero
            | Self::TransferFunction
            | Self::Sensitivity
            | Self::DcMismatch
            | Self::AcMismatch
            | Self::SParameter
            | Self::Disto
            | Self::AcData => "Small-signal",
            Self::Pss
            | Self::HarmonicBalance
            | Self::Pac
            | Self::Hbac
            | Self::Hbstb
            | Self::Pnoise
            | Self::Pxf
            | Self::Psp
            | Self::Pstb
            | Self::Hbsp
            | Self::Hbnoise
            | Self::Envelope => "Periodic",
            Self::Qpss | Self::Qpac | Self::Qpnoise | Self::Qpxf | Self::Qpsp => "Quasi-periodic",
            Self::Fourier | Self::Fft => "On another analysis",
        }
    }

    /// The catalogue's groups, in order.
    pub const GROUPS: [&'static str; 5] = [
        "Core",
        "Small-signal",
        "Periodic",
        "Quasi-periodic",
        "On another analysis",
    ];

    /// The canonical execution-tag kind a task of this analysis carries.
    ///
    /// A plan kind and an execution specification are not the same vocabulary:
    /// a PSS spectrum is a projection of a PSS solve rather than a kind anyone
    /// catalogs. The correspondence is therefore stated rather than assumed,
    /// and stating it here — against the tag table instead of against a second
    /// list of numbers — is what lets persisted receipt validation and live
    /// dispatch agree on one tag per analysis.
    ///
    /// This is also why the table-driven AC sweep is its own catalog kind
    /// rather than a fourth mode on [`Self::Ac`]: this function is of the kind
    /// alone, a kind therefore names exactly one tag, and the tag a `.AC DATA=`
    /// run carries is [`CanonicalAnalysisKind::AcData`], not
    /// [`CanonicalAnalysisKind::Ac`]. One kind cannot answer with both.
    pub const fn canonical_kind(self) -> CanonicalAnalysisKind {
        match self {
            Self::OperatingPoint => CanonicalAnalysisKind::DcOp,
            Self::DcSweep => CanonicalAnalysisKind::DcSweep,
            Self::Ac => CanonicalAnalysisKind::Ac,
            Self::AcData => CanonicalAnalysisKind::AcData,
            Self::Fft => CanonicalAnalysisKind::Fft,
            Self::Disto => CanonicalAnalysisKind::Disto,
            Self::Transient => CanonicalAnalysisKind::Transient,
            Self::Noise => CanonicalAnalysisKind::Noise,
            Self::Pss => CanonicalAnalysisKind::Pss,
            Self::HarmonicBalance => CanonicalAnalysisKind::HarmonicBalance,
            Self::TransferFunction => CanonicalAnalysisKind::Tf,
            Self::Sensitivity => CanonicalAnalysisKind::Sensitivity,
            Self::PoleZero => CanonicalAnalysisKind::PoleZero,
            Self::Pac => CanonicalAnalysisKind::Pac,
            Self::Pnoise => CanonicalAnalysisKind::Pnoise,
            Self::Pxf => CanonicalAnalysisKind::Pxf,
            Self::Pstb => CanonicalAnalysisKind::Pstb,
            Self::Stb => CanonicalAnalysisKind::Stb,
            Self::SParameter => CanonicalAnalysisKind::SParameter,
            Self::Envelope => CanonicalAnalysisKind::Envelope,
            Self::Fourier => CanonicalAnalysisKind::Fourier,
            Self::Qpss => CanonicalAnalysisKind::Qpss,
            Self::Hbsp => CanonicalAnalysisKind::Hbsp,
            Self::Hbnoise => CanonicalAnalysisKind::Hbnoise,
            Self::Psp => CanonicalAnalysisKind::Psp,
            Self::Qpac => CanonicalAnalysisKind::Qpac,
            Self::Qpnoise => CanonicalAnalysisKind::Qpnoise,
            Self::Qpxf => CanonicalAnalysisKind::Qpxf,
            Self::Qpsp => CanonicalAnalysisKind::Qpsp,
            Self::DcMismatch => CanonicalAnalysisKind::DcMismatch,
            Self::Hbac => CanonicalAnalysisKind::Hbac,
            Self::AcMismatch => CanonicalAnalysisKind::AcMismatch,
            Self::Hbstb => CanonicalAnalysisKind::Hbstb,
        }
    }

    /// Whether a task this kind prepared may carry the tag `tag`.
    ///
    /// A kind names its own tag, with two exceptions: a transient with its
    /// noise block on is the engine's transient-noise request, and an AC swept
    /// over a variable at one frequency is the engine's frequency-table
    /// request, so a transient instance answers for either tag and an AC
    /// instance for either of AC's.
    pub const fn prepares_tag(self, tag: u8) -> bool {
        self.canonical_kind().tag() == tag
            || (matches!(self, Self::Transient)
                && tag == CanonicalAnalysisKind::TransientNoise.tag())
            || (matches!(self, Self::Ac) && tag == CanonicalAnalysisKind::AcData.tag())
    }

    /// What a run of this kind may be cited for.
    ///
    /// Delegated to the execution tag rather than restated here, because the
    /// same question is asked of a *finished* run, where only the tag survives:
    /// `PreparedRunReceipt::sign_off_blocker` reads it off the tasks it
    /// authenticated. Two tables would let the studio's catalog offer an
    /// analysis as production-grade while the receipt stamped its results
    /// preview, or the reverse.
    pub const fn availability(self) -> AnalysisAvailability {
        self.canonical_kind().availability()
    }

    /// Whether this kind's solve can advance time.
    ///
    /// This is the domain gate for every time-integration control: a bound on
    /// the step controller reaches a solve only if that solve takes steps. The
    /// list includes studies whose selected base or stress window can run a
    /// transient.
    pub const fn advances_time(self) -> bool {
        matches!(self, Self::Transient | Self::Pss | Self::Envelope)
    }

    /// These analyses linearize the exact retained periodic circuit. Its deck
    /// options belong to the carrier; response tolerances remain in each
    /// consumer's own analysis configuration.
    pub const fn inherits_periodic_solver_options(self) -> bool {
        matches!(
            self,
            Self::Pac
                | Self::Hbac
                | Self::Hbstb
                | Self::Pxf
                | Self::Pnoise
                | Self::Pstb
                | Self::Psp
                | Self::Hbsp
                | Self::Hbnoise
                | Self::Qpac
                | Self::Qpxf
                | Self::Qpnoise
                | Self::Qpsp
        )
    }

    /// The analyses whose result this kind reads, which a test therefore runs
    /// before it and hands over: the periodic steady state a periodic
    /// small-signal analysis linearizes about, and the transient a Fourier or
    /// FFT analysis reads. Every other kind solves its own operating point, as
    /// Spectre's do, so an AC, noise or transfer-function analysis needs
    /// nothing before it.
    pub const fn prerequisites(self) -> &'static [Self] {
        const TRAN: &[AnalysisKind] = &[AnalysisKind::Transient];
        const PSS: &[AnalysisKind] = &[AnalysisKind::Pss];
        const HB: &[AnalysisKind] = &[AnalysisKind::HarmonicBalance];
        const QPSS: &[AnalysisKind] = &[AnalysisKind::Qpss];
        const NONE: &[AnalysisKind] = &[];

        match self {
            Self::Pac | Self::Pnoise | Self::Pxf | Self::Pstb | Self::Psp => PSS,
            Self::Hbsp | Self::Hbnoise | Self::Hbac | Self::Hbstb => HB,
            Self::Qpac | Self::Qpnoise | Self::Qpxf | Self::Qpsp => QPSS,
            Self::Fourier | Self::Fft => TRAN,
            Self::OperatingPoint
            | Self::Transient
            | Self::Ac
            | Self::AcData
            | Self::DcSweep
            | Self::Noise
            | Self::PoleZero
            | Self::Sensitivity
            | Self::Stb
            | Self::SParameter
            | Self::TransferFunction
            | Self::Envelope
            | Self::Disto
            | Self::DcMismatch
            | Self::AcMismatch
            | Self::Pss
            | Self::HarmonicBalance
            | Self::Qpss => NONE,
        }
    }

    /// The analyses this kind may start from without needing one: PSS, HB and
    /// QPSS seed their solve with the DC solution of an operating point the
    /// test chose, and solve their own DC point when it chose none.
    pub const fn optional_prerequisites(self) -> &'static [Self] {
        const OP: &[AnalysisKind] = &[AnalysisKind::OperatingPoint];
        const NONE: &[AnalysisKind] = &[];

        match self {
            Self::Pss | Self::HarmonicBalance | Self::Qpss => OP,
            _ => NONE,
        }
    }

    /// Resolve a singleton index without inventing a fallback kind.
    pub const fn from_singleton_index(index: usize) -> Option<Self> {
        if index < Self::ALL.len() {
            Some(Self::ALL[index])
        } else {
            None
        }
    }

    /// Resolve an exact canonical stable ID.
    #[cfg(test)]
    pub fn from_stable_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.stable_id() == id)
    }
}

impl std::fmt::Display for AnalysisKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.stable_id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tier a plan kind advertises and the tier its execution tag carries
    /// have to be the same value, because the studio's catalog reads the first
    /// before a run and a sealed receipt reads the second after one.
    #[test]
    fn every_kind_advertises_the_tier_its_execution_tag_carries() {
        for kind in AnalysisKind::ALL {
            assert_eq!(
                kind.availability(),
                kind.canonical_kind().availability(),
                "{}",
                kind.label()
            );
        }
        let preview = AnalysisKind::ALL
            .into_iter()
            .filter(|kind| kind.availability() == AnalysisAvailability::Preview)
            .collect::<Vec<_>>();
        assert_eq!(
            preview,
            vec![
                AnalysisKind::Envelope,
                AnalysisKind::Qpss,
                AnalysisKind::Hbsp,
                AnalysisKind::Hbnoise,
                AnalysisKind::Psp,
                AnalysisKind::Qpac,
                AnalysisKind::Qpnoise,
                AnalysisKind::Qpxf,
                AnalysisKind::DcMismatch,
                AnalysisKind::AcMismatch,
                AnalysisKind::Qpsp,
            ],
            "the preview set moved; a kind leaving it must also leave the \
             receipt's sign-off blocker"
        );
    }

    #[test]
    fn exact_periodic_and_nonlinear_disto_paths_are_cataloged_as_production() {
        for kind in [
            AnalysisKind::Pac,
            AnalysisKind::Hbac,
            AnalysisKind::Hbstb,
            AnalysisKind::Pnoise,
            AnalysisKind::Pxf,
            AnalysisKind::Pstb,
            AnalysisKind::Disto,
        ] {
            assert_eq!(kind.availability(), AnalysisAvailability::Production);
        }
    }

    #[test]
    fn stable_ids_indices_and_serde_are_bijective() {
        let mut ids = std::collections::HashSet::new();
        for (index, kind) in AnalysisKind::ALL.into_iter().enumerate() {
            assert_eq!(kind.singleton_index(), index);
            assert_eq!(AnalysisKind::from_singleton_index(index), Some(kind));
            assert_eq!(AnalysisKind::from_stable_id(kind.stable_id()), Some(kind));
            assert!(ids.insert(kind.stable_id()));
            assert_eq!(
                serde_json::to_string(&kind).expect("kind serializes"),
                format!("\"{}\"", kind.stable_id())
            );
        }
        assert_eq!(ids.len(), AnalysisKind::ALL.len());
        assert_eq!(
            AnalysisKind::from_singleton_index(AnalysisKind::ALL.len()),
            None
        );
        // Temperature and corners are run-set axes, never an analysis.
        assert!(serde_json::from_str::<AnalysisKind>(r#""temp""#).is_err());
        assert!(serde_json::from_str::<AnalysisKind>(r#""corner""#).is_err());
        assert_eq!(AnalysisKind::from_stable_id("AC"), None);
        assert_eq!(AnalysisKind::from_stable_id("reliability"), None);
        assert!(serde_json::from_str::<AnalysisKind>(r#""reliability""#).is_err());
    }

    #[test]
    fn only_an_analysis_that_reads_another_ones_result_needs_it() {
        let expected = [
            (AnalysisKind::Pac, AnalysisKind::Pss),
            (AnalysisKind::Pnoise, AnalysisKind::Pss),
            (AnalysisKind::Pxf, AnalysisKind::Pss),
            (AnalysisKind::Pstb, AnalysisKind::Pss),
            (AnalysisKind::Psp, AnalysisKind::Pss),
            (AnalysisKind::Hbsp, AnalysisKind::HarmonicBalance),
            (AnalysisKind::Hbnoise, AnalysisKind::HarmonicBalance),
            (AnalysisKind::Hbac, AnalysisKind::HarmonicBalance),
            (AnalysisKind::Hbstb, AnalysisKind::HarmonicBalance),
            (AnalysisKind::Qpac, AnalysisKind::Qpss),
            (AnalysisKind::Qpnoise, AnalysisKind::Qpss),
            (AnalysisKind::Qpxf, AnalysisKind::Qpss),
            (AnalysisKind::Qpsp, AnalysisKind::Qpss),
            (AnalysisKind::Fourier, AnalysisKind::Transient),
            (AnalysisKind::Fft, AnalysisKind::Transient),
        ];
        for (kind, prerequisite) in expected {
            assert_eq!(kind.prerequisites(), &[prerequisite], "{kind}");
        }
        assert_eq!(
            AnalysisKind::ALL
                .into_iter()
                .filter(|kind| !kind.prerequisites().is_empty())
                .count(),
            expected.len()
        );
        for kind in [
            AnalysisKind::Ac,
            AnalysisKind::AcData,
            AnalysisKind::Noise,
            AnalysisKind::PoleZero,
            AnalysisKind::Sensitivity,
            AnalysisKind::Stb,
            AnalysisKind::SParameter,
            AnalysisKind::TransferFunction,
            AnalysisKind::DcMismatch,
            AnalysisKind::AcMismatch,
            AnalysisKind::Disto,
            AnalysisKind::Pss,
            AnalysisKind::HarmonicBalance,
            AnalysisKind::Qpss,
        ] {
            assert!(kind.prerequisites().is_empty(), "{kind} needs nothing");
        }
    }

    #[test]
    fn periodic_solves_may_start_from_an_operating_point() {
        for kind in AnalysisKind::ALL {
            let expected: &[AnalysisKind] = match kind {
                AnalysisKind::Pss | AnalysisKind::HarmonicBalance | AnalysisKind::Qpss => {
                    &[AnalysisKind::OperatingPoint]
                }
                _ => &[],
            };
            assert_eq!(kind.optional_prerequisites(), expected, "{kind}");
        }
    }

    #[test]
    fn canonical_manifest_order_and_metadata_are_complete() {
        let manifest = AnalysisKind::MANIFEST_ORDER;
        assert_eq!(manifest.len(), AnalysisKind::ALL.len());
        assert_eq!(manifest[0], AnalysisKind::OperatingPoint);
        assert_eq!(manifest[10], AnalysisKind::AcMismatch);
        assert_eq!(manifest[13], AnalysisKind::AcData);
        assert_eq!(manifest[17], AnalysisKind::Hbac);
        assert_eq!(manifest[18], AnalysisKind::Hbstb);
        assert_eq!(manifest[25], AnalysisKind::Envelope);
        assert_eq!(manifest[29], AnalysisKind::Qpxf);
        assert_eq!(manifest[30], AnalysisKind::Qpsp);
        assert_eq!(manifest[32], AnalysisKind::Fft);
        let identities = manifest
            .into_iter()
            .map(AnalysisKind::stable_id)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(identities.len(), manifest.len());
        for kind in manifest {
            assert!(!kind.code().is_empty());
            assert!(!kind.glyph().is_empty());
            assert!(!kind.label().is_empty());
            assert!(!kind.detail().is_empty());
        }
    }

    /// The catalogue draws its groups in [`AnalysisKind::GROUPS`] order and
    /// each group's kinds in manifest order, so the manifest has to run group
    /// by group; and a group of one is folded into its neighbour, so none is
    /// left holding a single kind.
    #[test]
    fn the_manifest_runs_group_by_group_and_no_group_holds_one_kind() {
        let groups = AnalysisKind::MANIFEST_ORDER
            .into_iter()
            .map(AnalysisKind::group)
            .fold(Vec::<(&str, usize)>::new(), |mut runs, group| {
                match runs.last_mut() {
                    Some((last, count)) if *last == group => *count += 1,
                    _ => runs.push((group, 1)),
                }
                runs
            });
        assert_eq!(
            groups.iter().map(|(group, _)| *group).collect::<Vec<_>>(),
            AnalysisKind::GROUPS,
            "each group is one run, in the catalogue's order"
        );
        assert!(
            groups.iter().all(|(_, count)| *count > 1),
            "a group of one: {groups:?}"
        );
    }

    /// Whoever adds a kind decides whether it steps time, because a wrong
    /// answer either refuses a legitimate step bound or accepts one that
    /// silently does nothing. Pinning the exact set forces that decision to be
    /// made here rather than defaulted.
    #[test]
    fn the_time_stepping_domain_names_exactly_the_kinds_that_integrate() {
        let stepping = AnalysisKind::ALL
            .into_iter()
            .filter(|kind| kind.advances_time())
            .map(AnalysisKind::stable_id)
            .collect::<Vec<_>>();
        assert_eq!(stepping, ["tran", "pss", "envelope"]);
    }

    /// An optimization is a run mode, set up on its own page, not an analysis
    /// of the test: the catalogue offers no such kind, and a plan saved with one
    /// is refused rather than read as some other kind.
    #[test]
    fn an_optimization_is_not_an_analysis_kind() {
        for kind in AnalysisKind::ALL {
            assert_ne!(kind.stable_id(), "opt");
            assert!(!kind.label().to_lowercase().contains("optimi"), "{kind}");
            assert!(!kind.group().to_lowercase().contains("optimi"), "{kind}");
        }
        assert!(serde_json::from_str::<AnalysisKind>(r#""opt""#).is_err());
    }

    /// Monte Carlo is a run mode on Corners & sweeps, not an analysis: the
    /// catalogue offers no such kind, by name or by code, and a plan saved
    /// with one is refused rather than read as some other kind.
    #[test]
    fn monte_carlo_is_not_an_analysis_kind() {
        for kind in AnalysisKind::ALL {
            assert_ne!(kind.stable_id(), "mc");
            assert!(!kind.label().to_lowercase().contains("monte"), "{kind}");
        }
        assert!(serde_json::from_str::<AnalysisKind>(r#""mc""#).is_err());
    }

    /// A catalog entry is a promise the reader will go looking for.
    ///
    /// Each of these words was in a `detail()` string for a capability the
    /// studio does not have: mission profiles, warm-start, de-embedding,
    /// correlated Monte Carlo, and the FFT viewer's SINAD/SFDR/ENOB claimed
    /// by the Fourier analysis. They are barred by name so the claim cannot
    /// return without someone first building the thing it names — at which
    /// point the word comes off this list along with the fix.
    #[test]
    fn catalog_details_do_not_promise_capabilities_the_studio_lacks() {
        const UNBUILT_CLAIMS: &[&str] = &[
            "mission-profile",
            "mission profile",
            "warm-start",
            "de-embedding",
            "deembedding",
            "correlations",
            "sinad",
            "sfdr",
            "enob",
            "checkpoints",
            "hard constraints",
            "candidate history",
        ];

        let mut offenders = Vec::new();
        for kind in AnalysisKind::ALL {
            let detail = kind.detail().to_ascii_lowercase();
            for claim in UNBUILT_CLAIMS {
                if detail.contains(claim) {
                    offenders.push(format!("{} claims '{claim}'", kind.label()));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "catalog details name capabilities the studio does not have:\n  {}",
            offenders.join("\n  ")
        );
    }
}
