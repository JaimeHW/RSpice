//! Canonical persisted analysis drafts and their portable plan semantics.

use serde::{Deserialize, Serialize};

use crate::analysis_kind::AnalysisKind;
use crate::drafts::{
    AcDataDraft, AcMismatchDraft, AcSetup, DcMismatchDraft, DcSetup, DistoDraft, FftDraft,
    NoiseDraft, TranSetup, ac_mismatch_refusals, dc_mismatch_refusals,
};
use crate::envelope_draft::EnvelopeDialogState;
use crate::field_refusal::FieldRefusal;
use crate::fourier_draft::FourierDialogState;
use crate::hb_draft::HbDialogState;
use crate::hbnoise_draft::{HbNoiseDraft, hbnoise_refusals};
use crate::op_draft::OpDialogState;
use crate::pac_draft::PacDialogState;
use crate::periodic_carrier::PeriodicCarrier;
use crate::periodic_network_draft::{
    PeriodicNetworkDraft, periodic_network_refusals, psp_network_refusals,
};
use crate::pnoise_draft::PnoiseDialogState;
use crate::pss_draft::PssDialogState;
use crate::pxf_draft::PxfDialogState;
use crate::pz_draft::PzDialogState;
use crate::quasi_periodic_draft::{
    QpssDraft, QuasiPeriodicAcDraft, QuasiPeriodicNoiseDraft, QuasiPeriodicSParameterDraft,
    QuasiPeriodicTransferDraft, qpss_refusals,
};
use crate::sens_draft::SensDialogState;
use crate::sp_draft::SpDialogState;
use crate::stb_draft::StbDialogState;
use crate::xf_draft::XfDialogState;

/// AC sweep draft shared structurally by AC and DISTO, but never shared by
/// identity. Each analysis instance owns a deep copy.
pub type AcDraft = AcSetup;

/// Raw, lossless configuration draft for one executable analysis instance.
///
/// Drafts intentionally retain strings rather than parsed engine values so a
/// project can round-trip an in-progress edit without silently rewriting it.
/// The enum tag is the stable analysis ID; legacy numeric indices are resolved
/// through [`AnalysisKind::from_singleton_index`] before a draft is constructed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "draft")]
pub enum AnalysisDraft {
    #[serde(rename = "op")]
    OperatingPoint(OpDialogState),
    #[serde(rename = "tran")]
    Transient(TranSetup),
    #[serde(rename = "ac")]
    Ac(AcDraft),
    #[serde(rename = "dc")]
    DcSweep(DcSetup),
    #[serde(rename = "noise")]
    Noise(NoiseDraft),
    #[serde(rename = "pz")]
    PoleZero(PzDialogState),
    #[serde(rename = "sens")]
    Sensitivity(SensDialogState),
    #[serde(rename = "pss")]
    Pss(PssDialogState),
    #[serde(rename = "stb")]
    Stb(StbDialogState),
    #[serde(rename = "hb")]
    HarmonicBalance(HbDialogState),
    #[serde(rename = "sp")]
    SParameter(SpDialogState),
    #[serde(rename = "pac")]
    Pac(PacDialogState),
    #[serde(rename = "pnoise")]
    Pnoise(PnoiseDialogState),
    #[serde(rename = "pxf")]
    Pxf(PxfDialogState),
    /// The loop-stability draft, its loop gain measured around the periodic
    /// steady state of the `.PSS` before it.
    #[serde(rename = "pstb")]
    Pstb(StbDialogState),
    #[serde(rename = "xf")]
    TransferFunction(XfDialogState),
    #[serde(rename = "envelope")]
    Envelope(Box<EnvelopeDialogState>),
    #[serde(rename = "fourier")]
    Fourier(FourierDialogState),
    #[serde(rename = "disto")]
    Disto(DistoDraft),
    #[serde(rename = "qpss")]
    Qpss(QpssDraft),
    #[serde(rename = "hbsp")]
    Hbsp(PeriodicNetworkDraft),
    #[serde(rename = "hbnoise")]
    Hbnoise(HbNoiseDraft),
    #[serde(rename = "psp")]
    Psp(PeriodicNetworkDraft),
    #[serde(rename = "qpac")]
    Qpac(QuasiPeriodicAcDraft),
    #[serde(rename = "qpnoise")]
    Qpnoise(QuasiPeriodicNoiseDraft),
    #[serde(rename = "qpxf")]
    Qpxf(QuasiPeriodicTransferDraft),
    #[serde(rename = "qpsp")]
    Qpsp(QuasiPeriodicSParameterDraft),
    #[serde(rename = "dcmatch")]
    DcMismatch(DcMismatchDraft),
    #[serde(rename = "acmatch")]
    AcMismatch(AcMismatchDraft),
    #[serde(rename = "acdata")]
    AcData(AcDataDraft),
    #[serde(rename = "fft")]
    Fft(FftDraft),
    /// PAC's draft, always carried by the harmonic-balance steady state.
    #[serde(rename = "hbac")]
    Hbac(PacDialogState),
    /// The loop-stability draft, its loop gain measured around the
    /// harmonic-balance steady state rather than the operating point.
    #[serde(rename = "hbstb")]
    Hbstb(StbDialogState),
}

macro_rules! initialized_default {
    ($type:ty) => {{
        let mut draft = <$type>::default();
        draft.ensure_initialized();
        draft
    }};
}

impl AnalysisDraft {
    /// Construct the semantic fresh-dialog default for a kind.
    #[must_use]
    pub fn for_kind(kind: AnalysisKind) -> Self {
        match kind {
            AnalysisKind::OperatingPoint => {
                Self::OperatingPoint(initialized_default!(OpDialogState))
            }
            AnalysisKind::Transient => Self::Transient(TranSetup::default()),
            AnalysisKind::Ac => Self::Ac(AcDraft::default()),
            AnalysisKind::DcSweep => Self::DcSweep(DcSetup::default()),
            AnalysisKind::Noise => Self::Noise(NoiseDraft::default()),
            AnalysisKind::PoleZero => Self::PoleZero(initialized_default!(PzDialogState)),
            AnalysisKind::Sensitivity => Self::Sensitivity(initialized_default!(SensDialogState)),
            AnalysisKind::Pss => Self::Pss(initialized_default!(PssDialogState)),
            AnalysisKind::Stb => Self::Stb(initialized_default!(StbDialogState)),
            AnalysisKind::HarmonicBalance => {
                Self::HarmonicBalance(initialized_default!(HbDialogState))
            }
            AnalysisKind::SParameter => Self::SParameter(initialized_default!(SpDialogState)),
            AnalysisKind::Pac => Self::Pac(initialized_default!(PacDialogState)),
            AnalysisKind::Pnoise => Self::Pnoise(initialized_default!(PnoiseDialogState)),
            AnalysisKind::Pxf => Self::Pxf(initialized_default!(PxfDialogState)),
            AnalysisKind::Pstb => Self::Pstb(initialized_default!(StbDialogState)),
            AnalysisKind::TransferFunction => {
                Self::TransferFunction(initialized_default!(XfDialogState))
            }
            AnalysisKind::Envelope => {
                Self::Envelope(Box::new(initialized_default!(EnvelopeDialogState)))
            }
            AnalysisKind::Fourier => Self::Fourier(initialized_default!(FourierDialogState)),
            AnalysisKind::Disto => Self::Disto(DistoDraft::default()),
            AnalysisKind::Qpss => Self::Qpss(QpssDraft::default()),
            AnalysisKind::Hbsp => Self::Hbsp(PeriodicNetworkDraft::default()),
            AnalysisKind::Hbnoise => Self::Hbnoise(HbNoiseDraft::default()),
            AnalysisKind::Psp => Self::Psp(PeriodicNetworkDraft::default()),
            AnalysisKind::Qpac => Self::Qpac(QuasiPeriodicAcDraft::default()),
            AnalysisKind::Qpnoise => Self::Qpnoise(QuasiPeriodicNoiseDraft::default()),
            AnalysisKind::Qpxf => Self::Qpxf(QuasiPeriodicTransferDraft::default()),
            AnalysisKind::Qpsp => Self::Qpsp(QuasiPeriodicSParameterDraft::default()),
            AnalysisKind::DcMismatch => Self::DcMismatch(DcMismatchDraft::default()),
            AnalysisKind::AcMismatch => Self::AcMismatch(AcMismatchDraft::default()),
            AnalysisKind::AcData => Self::AcData(AcDataDraft::default()),
            AnalysisKind::Fft => Self::Fft(FftDraft::default()),
            AnalysisKind::Hbac => Self::Hbac(PacDialogState::on_harmonic_balance()),
            AnalysisKind::Hbstb => Self::Hbstb(initialized_default!(StbDialogState)),
        }
    }

    /// What this instance's own controls assign after the deck is resolved.
    ///
    /// Operating point and transfer function carry numerical policies;
    /// Envelope additionally decides whether an HB initializer will run.
    ///
    /// Read off the draft's stored index rather than through `to_config`,
    /// because a draft that does not yet validate — a half-typed temperature —
    /// still has a tier, and a refusal that disappeared while a field was
    /// being edited would be a gate nobody could rely on.
    #[must_use]
    pub fn solver_ownership(&self) -> crate::numeric_override::SolverOwnership {
        use crate::accuracy::AnalysisAccuracy;
        use crate::config::OpHomotopy;
        use crate::numeric_override::SolverOwnership;

        match self {
            Self::OperatingPoint(state) => SolverOwnership {
                accuracy: AnalysisAccuracy::ALL.get(state.accuracy_idx).copied(),
                homotopy: OpHomotopy::ALL.get(state.homotopy_idx).copied(),
                ..SolverOwnership::NONE
            },
            Self::TransferFunction(state) => SolverOwnership {
                accuracy: AnalysisAccuracy::ALL.get(state.accuracy_idx).copied(),
                homotopy: None,
                ..SolverOwnership::NONE
            },
            Self::Envelope(state) => SolverOwnership {
                multirate_envelope_dc: state
                    .multirate_enabled
                    .then_some(state.multirate.dc_initialization),
                hb_initializer: Some(
                    !state.multirate_enabled && state.initial_periodic_solve_idx == 0,
                ),
                ..SolverOwnership::NONE
            },
            _ => SolverOwnership::NONE,
        }
    }

    /// Solver ownership including choices stored in the numerical options.
    #[must_use]
    pub fn solver_ownership_with_options(
        &self,
        record: Option<&crate::numeric_override::AnalysisNumericOverride>,
    ) -> crate::numeric_override::SolverOwnership {
        use crate::numeric_override::{NumericOverrideOption, OverrideValue};
        use crate::options::HbTimeDomainMode;

        let mut ownership = self.solver_ownership();
        if matches!(self, Self::HarmonicBalance(_)) {
            ownership.time_integration = Some(matches!(
                record.and_then(|record| record.stated(NumericOverrideOption::HbInitialState)),
                Some(OverrideValue::TimeDomainMode(
                    HbTimeDomainMode::TransientAssisted
                ))
            ));
        }
        ownership
    }

    /// Exact kind carried by this tagged draft.
    #[must_use]
    pub const fn kind(&self) -> AnalysisKind {
        match self {
            Self::OperatingPoint(_) => AnalysisKind::OperatingPoint,
            Self::Transient(_) => AnalysisKind::Transient,
            Self::Ac(_) => AnalysisKind::Ac,
            Self::DcSweep(_) => AnalysisKind::DcSweep,
            Self::Noise(_) => AnalysisKind::Noise,
            Self::PoleZero(_) => AnalysisKind::PoleZero,
            Self::Sensitivity(_) => AnalysisKind::Sensitivity,
            Self::Pss(_) => AnalysisKind::Pss,
            Self::Stb(_) => AnalysisKind::Stb,
            Self::HarmonicBalance(_) => AnalysisKind::HarmonicBalance,
            Self::SParameter(_) => AnalysisKind::SParameter,
            Self::Pac(_) => AnalysisKind::Pac,
            Self::Pnoise(_) => AnalysisKind::Pnoise,
            Self::Pxf(_) => AnalysisKind::Pxf,
            Self::Pstb(_) => AnalysisKind::Pstb,
            Self::TransferFunction(_) => AnalysisKind::TransferFunction,
            Self::Envelope(_) => AnalysisKind::Envelope,
            Self::Fourier(_) => AnalysisKind::Fourier,
            Self::Disto(_) => AnalysisKind::Disto,
            Self::Qpss(_) => AnalysisKind::Qpss,
            Self::Hbsp(_) => AnalysisKind::Hbsp,
            Self::Hbnoise(_) => AnalysisKind::Hbnoise,
            Self::Psp(_) => AnalysisKind::Psp,
            Self::Qpac(_) => AnalysisKind::Qpac,
            Self::Qpnoise(_) => AnalysisKind::Qpnoise,
            Self::Qpxf(_) => AnalysisKind::Qpxf,
            Self::Qpsp(_) => AnalysisKind::Qpsp,
            Self::DcMismatch(_) => AnalysisKind::DcMismatch,
            Self::AcMismatch(_) => AnalysisKind::AcMismatch,
            Self::AcData(_) => AnalysisKind::AcData,
            Self::Fft(_) => AnalysisKind::Fft,
            Self::Hbac(_) => AnalysisKind::Hbac,
            Self::Hbstb(_) => AnalysisKind::Hbstb,
        }
    }

    /// Exact prerequisite roles required by this configured draft.
    ///
    /// Envelope owns its selected periodic initializer as part of one
    /// authenticated execution. Exposing a separate HB/PSS task here would be
    /// incorrect until that task can publish a typed continuation artifact
    /// that Envelope actually consumes.
    ///
    /// The periodic small-signal family is the one place a *draft* moves this
    /// away from its kind's declaration: the carrier the request names is the
    /// family it linearizes around, so a `.PAC` carried by `FROM=HB` requires
    /// a harmonic-balance solve and not a shooting `.PSS`. The third carrier
    /// position names neither family — see [`Self::prerequisite_alternatives`]
    /// — and reads as this kind's declared role until the plan resolves it.
    #[must_use]
    pub fn prerequisite_roles(&self) -> &'static [AnalysisKind] {
        const HB: &[AnalysisKind] = &[AnalysisKind::HarmonicBalance];

        match self.periodic_carrier() {
            Some(PeriodicCarrier::Hb) => HB,
            _ => self.kind().prerequisites(),
        }
    }

    /// The prerequisite kinds that may fill this draft's one declared role
    /// where more than its own kind can, in the order the plan prefers them.
    ///
    /// Empty for everything but a periodic small-signal request whose carrier
    /// is the *preceding* periodic solve. That position writes no `FROM=`
    /// keyword, and `resolve_periodic_source` in
    /// `rspice-core/src/execution/plan.rs` binds such a card to the nearest
    /// preceding `.PSS` **or** `.HB` — whichever the deck wrote last. So the
    /// role is not a property of the request alone, and the plan resolves it
    /// by the same rule against its own order.
    #[must_use]
    pub fn prerequisite_alternatives(&self) -> &'static [AnalysisKind] {
        const EITHER_PERIODIC_SOLVE: &[AnalysisKind] =
            &[AnalysisKind::Pss, AnalysisKind::HarmonicBalance];
        const NONE: &[AnalysisKind] = &[];

        match self.periodic_carrier() {
            Some(PeriodicCarrier::Preceding) => EITHER_PERIODIC_SOLVE,
            _ => NONE,
        }
    }

    /// The periodic solves a periodic small-signal draft can read: a shooting
    /// `.PSS` or a `.HB`, the two families the engine's `FROM=` names; for
    /// `.PSTB`, the `.PSS` alone. Empty for every other draft.
    #[must_use]
    pub fn periodic_carrier_kinds(&self) -> &'static [AnalysisKind] {
        const EITHER_PERIODIC_SOLVE: &[AnalysisKind] =
            &[AnalysisKind::Pss, AnalysisKind::HarmonicBalance];
        const HB: &[AnalysisKind] = &[AnalysisKind::HarmonicBalance];
        const PSS: &[AnalysisKind] = &[AnalysisKind::Pss];
        if matches!(self, Self::Hbac(_) | Self::Hbstb(_)) {
            HB
        } else if matches!(self, Self::Pstb(_)) {
            PSS
        } else if self.periodic_carrier().is_some() {
            EITHER_PERIODIC_SOLVE
        } else {
            &[]
        }
    }

    /// Make the family of `prerequisite` this draft's carrier, so its card
    /// states `FROM=` for the solve it is bound to: choosing a harmonic-balance
    /// analysis is choosing `FROM=HB`. Nothing changes for a draft that names
    /// no carrier, for a prerequisite that is not a periodic solve, or for
    /// harmonic-balance AC, whose carrier is always the harmonic balance.
    pub fn follow_carrier(&mut self, prerequisite: AnalysisKind) {
        let carrier = match prerequisite {
            AnalysisKind::Pss => PeriodicCarrier::Pss,
            AnalysisKind::HarmonicBalance => PeriodicCarrier::Hb,
            _ => return,
        };
        match self {
            Self::Pac(draft) => draft.carrier_idx = carrier.index(),
            Self::Pxf(draft) => draft.carrier_idx = carrier.index(),
            Self::Pnoise(draft) => draft.carrier_idx = carrier.index(),
            _ => {}
        }
    }

    /// The kinds a deck reads this draft's carrier from by order: the card
    /// takes the nearest preceding solve of these, not a named one
    /// (`resolve_periodic_source` in `rspice-core/src/execution/plan.rs`).
    /// Empty for a draft that names no carrier.
    #[must_use]
    pub fn order_bound_carrier_kinds(&self) -> &'static [AnalysisKind] {
        const PSS: &[AnalysisKind] = &[AnalysisKind::Pss];
        const HB: &[AnalysisKind] = &[AnalysisKind::HarmonicBalance];
        match self.periodic_carrier() {
            Some(PeriodicCarrier::Preceding) => self.periodic_carrier_kinds(),
            Some(PeriodicCarrier::Pss) => PSS,
            Some(PeriodicCarrier::Hb) => HB,
            None => &[],
        }
    }

    /// The carrier a periodic small-signal draft linearizes around, or `None`
    /// for every draft that names no carrier.
    #[must_use]
    fn periodic_carrier(&self) -> Option<PeriodicCarrier> {
        match self {
            Self::Pac(draft) => Some(PeriodicCarrier::at(draft.carrier_idx)),
            Self::Pxf(draft) => Some(PeriodicCarrier::at(draft.carrier_idx)),
            Self::Pnoise(draft) => Some(PeriodicCarrier::at(draft.carrier_idx)),
            // `.STB FROM=HB` binds the nearest preceding `.HB`, as `.PAC
            // FROM=HB` does.
            Self::Hbac(_) | Self::Hbstb(_) => Some(PeriodicCarrier::Hb),
            // `.PSTB` is `.STB FROM=PSS`: the nearest preceding `.PSS`.
            Self::Pstb(_) => Some(PeriodicCarrier::Pss),
            _ => None,
        }
    }

    /// This draft's kind's singleton index.
    #[must_use]
    pub const fn singleton_index(&self) -> usize {
        self.kind().singleton_index()
    }

    /// Restore runtime-only lazy initialization sentinels after deserialization.
    ///
    /// This sets only the skipped sentinel and never calls `ensure_initialized`,
    /// because doing so would overwrite persisted raw edits with defaults.
    pub fn prepare_after_restore(&mut self) {
        match self {
            Self::OperatingPoint(state) => state.prepare_after_restore(),
            Self::PoleZero(state) => state.initialized = true,
            Self::Sensitivity(state) => state.initialized = true,
            Self::Pss(state) => state.initialized = true,
            Self::Stb(state) | Self::Hbstb(state) | Self::Pstb(state) => state.initialized = true,
            Self::HarmonicBalance(state) => state.initialized = true,
            Self::SParameter(state) => state.initialized = true,
            Self::Pac(state) => state.initialized = true,
            Self::Hbac(state) => {
                state.initialized = true;
                state.carrier_idx = PeriodicCarrier::Hb.index();
            }
            Self::Pnoise(state) => state.initialized = true,
            Self::Pxf(state) => state.initialized = true,
            Self::TransferFunction(state) => state.prepare_after_restore(),
            Self::Envelope(state) => state.initialized = true,
            Self::Fourier(state) => state.initialized = true,
            Self::Transient(_)
            | Self::Ac(_)
            | Self::DcSweep(_)
            | Self::Noise(_)
            | Self::Disto(_)
            | Self::Qpss(_)
            | Self::Hbsp(_)
            | Self::Hbnoise(_)
            | Self::Psp(_)
            | Self::Qpac(_)
            | Self::Qpnoise(_)
            | Self::Qpxf(_)
            | Self::Qpsp(_)
            | Self::DcMismatch(_)
            | Self::AcMismatch(_)
            | Self::AcData(_)
            | Self::Fft(_) => {}
        }
    }

    /// Where a small-signal analysis that can read transient states
    /// linearizes the circuit: AC, noise, pole-zero and sensitivity.
    #[must_use]
    pub fn small_signal_at(&self) -> Option<&crate::small_signal_at::SmallSignalAt> {
        match self {
            Self::Ac(draft) => Some(&draft.at),
            Self::Noise(draft) => Some(&draft.at),
            Self::PoleZero(draft) => Some(&draft.at),
            Self::Sensitivity(draft) => Some(&draft.at),
            _ => None,
        }
    }

    /// [`Self::small_signal_at`], to edit.
    pub fn small_signal_at_mut(&mut self) -> Option<&mut crate::small_signal_at::SmallSignalAt> {
        match self {
            Self::Ac(draft) => Some(&mut draft.at),
            Self::Noise(draft) => Some(&mut draft.at),
            Self::PoleZero(draft) => Some(&mut draft.at),
            Self::Sensitivity(draft) => Some(&mut draft.at),
            _ => None,
        }
    }

    /// Why the draft's transient times cannot run, from the draft alone. A DC
    /// sensitivity perturbs its own operating point, so only the AC kind
    /// reads a transient's state.
    fn small_signal_at_refusal(&self) -> Option<FieldRefusal> {
        let at = self.small_signal_at()?;
        if at.is_operating_point() {
            return None;
        }
        if let Self::Sensitivity(draft) = self
            && draft.sens_type_idx == 0
        {
            return Some(FieldRefusal::at(
                "At",
                "a DC sensitivity runs at its operating point; choose AC to run at transient times",
            ));
        }
        at.refusal()
    }

    /// The sweep over a variable an AC or noise analysis runs instead of a
    /// frequency sweep.
    #[must_use]
    pub fn variable_sweep(&self) -> Option<&crate::small_signal_sweep::VariableSweep> {
        match self {
            Self::Ac(draft) => draft.over.as_ref(),
            Self::Noise(draft) => draft.over.as_ref(),
            _ => None,
        }
    }

    /// Why the draft's sweep over a variable cannot run, from the draft
    /// alone. Each value re-solves its own operating point, so a sweep over
    /// a variable does not read a transient's states.
    fn variable_sweep_refusals(&self) -> Vec<FieldRefusal> {
        let Some(sweep) = self.variable_sweep() else {
            return Vec::new();
        };
        if self
            .small_signal_at()
            .is_some_and(|at| !at.is_operating_point())
        {
            return vec![FieldRefusal::at(
                "At",
                "a sweep over a variable solves the operating point at each value; set At to \
                 the operating point or sweep frequency",
            )];
        }
        sweep.refusals(matches!(self, Self::Noise(_)))
    }

    /// Validate, from the draft alone, the drafts whose engines are not yet
    /// available, the transient's noise block and a small-signal analysis's
    /// transient times.
    pub fn manifest_configuration_error(&self) -> Option<String> {
        self.manifest_refusals()
            .into_iter()
            .next()
            .map(|refusal| refusal.reason)
    }

    /// Every refusal [`Self::manifest_configuration_error`] reads, each at
    /// the field of the analysis's form that holds it where one does. The
    /// sweep over a variable and the transient times come first, as the
    /// single reason states them.
    #[must_use]
    pub fn manifest_refusals(&self) -> Vec<FieldRefusal> {
        let refusals = self.variable_sweep_refusals();
        if !refusals.is_empty() {
            return refusals;
        }
        if let Some(refusal) = self.small_signal_at_refusal() {
            return vec![refusal];
        }
        let whole = |error: Option<String>| error.map(FieldRefusal::whole).into_iter().collect();
        match self {
            Self::Noise(draft) => draft.field_refusals(),
            Self::Transient(draft) => draft.manifest_refusals(),
            Self::Qpss(draft) => qpss_refusals(draft),
            Self::Hbsp(draft) => periodic_network_refusals(draft),
            Self::Psp(draft) => psp_network_refusals(draft),
            Self::Hbnoise(draft) => hbnoise_refusals(draft),
            Self::Qpac(draft) => draft.field_refusals(),
            Self::Qpnoise(draft) => draft.field_refusals(),
            Self::Qpxf(draft) => draft.field_refusals(),
            Self::Qpsp(draft) => draft.field_refusals(),
            Self::DcMismatch(draft) => dc_mismatch_refusals(draft),
            Self::AcMismatch(draft) => ac_mismatch_refusals(draft),
            Self::AcData(draft) => draft.field_refusals(),
            Self::Fft(draft) => whole(draft.to_request().err()),
            _ => Vec::new(),
        }
    }

    pub fn manifest_summary(&self) -> Option<String> {
        match self {
            Self::Qpss(draft) => Some(format!(
                "tones {} · harmonics {}",
                draft.tones, draft.harmonics
            )),
            Self::Hbsp(draft) | Self::Psp(draft) => Some(format!(
                "{}…{} · {} points · {} port{}",
                draft.sweep.start,
                draft.sweep.stop,
                draft.sweep.points,
                draft.ports.len(),
                if draft.ports.len() == 1 { "" } else { "s" }
            )),
            Self::Hbnoise(draft) => Some(format!(
                "{}→{} · {}…{} · sidebands {}",
                draft.input_source,
                draft.output_node,
                draft.sweep.start,
                draft.sweep.stop,
                draft.max_sideband
            )),
            Self::Qpac(draft) => Some(format!(
                "{}→{} · {}…{}",
                draft.input_source, draft.output_node, draft.sweep.start, draft.sweep.stop
            )),
            Self::Qpnoise(draft) => Some(draft.summary()),
            Self::Qpxf(draft) => Some(draft.summary()),
            Self::Qpsp(draft) => Some(draft.summary()),
            Self::DcMismatch(draft) => Some(format!(
                "{} · {} sigma · top {}",
                draft.output_expression, draft.sigma_multiplier, draft.contributor_limit
            )),
            Self::AcMismatch(draft) => Some(format!(
                "{} · {} to {} · {} sigma · top {}",
                draft.output_expression,
                draft.sweep.fstart,
                draft.sweep.fstop,
                draft.sigma_multiplier,
                draft.contributor_limit
            )),
            Self::AcData(draft) => Some(draft.summary()),
            Self::Fft(draft) => Some(draft.summary()),
            Self::TransferFunction(draft) => Some(format!(
                "{} <- {} - DC operating point",
                draft.output_expression, draft.input_source
            )),
            _ => None,
        }
    }
}
