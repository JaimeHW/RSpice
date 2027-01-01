//! The safe-operating-area verdicts a transient's checks retain, rule by rule.

/// Electrical quantity governed by a retained safe-operating-area rule.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SoaParameterEvidence {
    GateSourceVoltage,
    DrainSourceVoltage,
    GateDrainVoltage,
    BaseEmitterVoltage,
    CollectorEmitterVoltage,
    BaseCollectorVoltage,
    DrainCurrent,
    CollectorCurrent,
    PowerDissipation,
    Temperature,
    GateSourceVoltagePositive,
    GateSourceVoltageNegative,
    DrainSourceVoltagePositive,
    DrainSourceVoltageNegative,
    GateDrainVoltagePositive,
    GateDrainVoltageNegative,
    BaseEmitterVoltagePositive,
    BaseEmitterVoltageNegative,
    CollectorEmitterVoltagePositive,
    CollectorEmitterVoltageNegative,
    BaseCollectorVoltagePositive,
    BaseCollectorVoltageNegative,
    DrainCurrentPositive,
    DrainCurrentNegative,
    CollectorCurrentPositive,
    CollectorCurrentNegative,
    GateCurrent,
    GateCurrentPositive,
    GateCurrentNegative,
    SourceCurrent,
    SourceCurrentPositive,
    SourceCurrentNegative,
    BaseCurrent,
    BaseCurrentPositive,
    BaseCurrentNegative,
    EmitterCurrent,
    EmitterCurrentPositive,
    EmitterCurrentNegative,
    BodySourceVoltage,
    BodySourceVoltagePositive,
    BodySourceVoltageNegative,
    BodyDrainVoltage,
    BodyDrainVoltagePositive,
    BodyDrainVoltageNegative,
    GateBodyVoltage,
    GateBodyVoltagePositive,
    GateBodyVoltageNegative,
    BulkCurrent,
    BulkCurrentPositive,
    BulkCurrentNegative,
    BackgateSourceVoltage,
    BackgateSourceVoltagePositive,
    BackgateSourceVoltageNegative,
    BackgateDrainVoltage,
    BackgateDrainVoltagePositive,
    BackgateDrainVoltageNegative,
    GateBackgateVoltage,
    GateBackgateVoltagePositive,
    GateBackgateVoltageNegative,
    BackgateCurrent,
    BackgateCurrentPositive,
    BackgateCurrentNegative,
    BodyBackgateVoltage,
    BodyBackgateVoltagePositive,
    BodyBackgateVoltageNegative,
    CollectorSubstrateVoltage,
    CollectorSubstrateVoltagePositive,
    CollectorSubstrateVoltageNegative,
    BaseSubstrateVoltage,
    BaseSubstrateVoltagePositive,
    BaseSubstrateVoltageNegative,
    EmitterSubstrateVoltage,
    EmitterSubstrateVoltagePositive,
    EmitterSubstrateVoltageNegative,
    SubstrateCurrent,
    SubstrateCurrentPositive,
    SubstrateCurrentNegative,
    AnodeCathodeVoltage,
    AnodeCathodeVoltagePositive,
    AnodeCathodeVoltageNegative,
    AnodeCurrent,
    AnodeCurrentPositive,
    AnodeCurrentNegative,
}

impl SoaParameterEvidence {
    pub const fn is_directional(self) -> bool {
        matches!(
            self,
            Self::GateSourceVoltagePositive
                | Self::GateSourceVoltageNegative
                | Self::DrainSourceVoltagePositive
                | Self::DrainSourceVoltageNegative
                | Self::GateDrainVoltagePositive
                | Self::GateDrainVoltageNegative
                | Self::BaseEmitterVoltagePositive
                | Self::BaseEmitterVoltageNegative
                | Self::CollectorEmitterVoltagePositive
                | Self::CollectorEmitterVoltageNegative
                | Self::BaseCollectorVoltagePositive
                | Self::BaseCollectorVoltageNegative
                | Self::DrainCurrentPositive
                | Self::DrainCurrentNegative
                | Self::CollectorCurrentPositive
                | Self::CollectorCurrentNegative
                | Self::GateCurrentPositive
                | Self::GateCurrentNegative
                | Self::SourceCurrentPositive
                | Self::SourceCurrentNegative
                | Self::BaseCurrentPositive
                | Self::BaseCurrentNegative
                | Self::EmitterCurrentPositive
                | Self::EmitterCurrentNegative
                | Self::BodySourceVoltagePositive
                | Self::BodySourceVoltageNegative
                | Self::BodyDrainVoltagePositive
                | Self::BodyDrainVoltageNegative
                | Self::GateBodyVoltagePositive
                | Self::GateBodyVoltageNegative
                | Self::BulkCurrentPositive
                | Self::BulkCurrentNegative
                | Self::BackgateSourceVoltagePositive
                | Self::BackgateSourceVoltageNegative
                | Self::BackgateDrainVoltagePositive
                | Self::BackgateDrainVoltageNegative
                | Self::GateBackgateVoltagePositive
                | Self::GateBackgateVoltageNegative
                | Self::BackgateCurrentPositive
                | Self::BackgateCurrentNegative
                | Self::BodyBackgateVoltagePositive
                | Self::BodyBackgateVoltageNegative
                | Self::CollectorSubstrateVoltagePositive
                | Self::CollectorSubstrateVoltageNegative
                | Self::BaseSubstrateVoltagePositive
                | Self::BaseSubstrateVoltageNegative
                | Self::EmitterSubstrateVoltagePositive
                | Self::EmitterSubstrateVoltageNegative
                | Self::SubstrateCurrentPositive
                | Self::SubstrateCurrentNegative
                | Self::AnodeCathodeVoltagePositive
                | Self::AnodeCathodeVoltageNegative
                | Self::AnodeCurrentPositive
                | Self::AnodeCurrentNegative
        )
    }
}

/// Verdict for one fully evaluated safe-operating-area rule.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SoaRuleVerdictEvidence {
    Pass,
    /// Within its limit over the part of the run that was solved; the run
    /// ended before its stop time.
    Undecided,
    Warning,
    Violation,
    Critical,
}

impl SoaRuleVerdictEvidence {
    /// How this verdict is named wherever it is reported — the SOA sheet, the
    /// component inspector, and the printed evidence table all read it here so
    /// a rule cannot be called one thing on screen and another on paper.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Undecided => "NOT DECIDED",
            Self::Warning => "WARNING",
            Self::Violation => "VIOLATION",
            Self::Critical => "CRITICAL",
        }
    }

    /// Whether the rule warned or failed.
    #[must_use]
    pub const fn is_against(self) -> bool {
        match self {
            Self::Pass | Self::Undecided => false,
            Self::Warning | Self::Violation | Self::Critical => true,
        }
    }
}

/// Complete worst-point and sampling evidence for one SOA rule.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoaEvaluationEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<crate::safety::SoaCurrentEnvelopeEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<crate::safety::SoaDurationEvidence>,
    #[serde(
        default,
        skip_serializing_if = "crate::safety::SoaThresholds::is_default"
    )]
    pub thresholds: crate::safety::SoaThresholds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derating: Option<crate::safety::SoaPowerDeratingEvidence>,
    pub device_id: String,
    pub parameter: SoaParameterEvidence,
    pub limit_value: f64,
    pub worst_actual_value: f64,
    pub worst_time_s: f64,
    pub sample_count: u64,
    pub unit: String,
    pub description: String,
    pub verdict: SoaRuleVerdictEvidence,
}

/// The devices of one kind that no SOA limit was applied to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoaUnchecked {
    pub kind: SoaDeviceKind,
    /// Their names, as the flat circuit names them.
    pub devices: Vec<String>,
}

/// A kind of device a reader looks for among a check's devices.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SoaDeviceKind {
    Diode,
    BipolarTransistor,
    Mosfet,
    Jfet,
    Mesfet,
    /// An instance of the Verilog module of this name.
    VerilogModule(String),
}

impl SoaDeviceKind {
    /// `count` devices of the kind in words: `3 diodes`.
    fn counted(&self, count: usize) -> String {
        let s = if count == 1 { "" } else { "s" };
        match self {
            Self::Diode => format!("{count} diode{s}"),
            Self::BipolarTransistor => format!("{count} bipolar transistor{s}"),
            Self::Mosfet => format!("{count} MOSFET{s}"),
            Self::Jfet => format!("{count} JFET{s}"),
            Self::Mesfet => format!("{count} MESFET{s}"),
            Self::VerilogModule(name) => {
                format!("{count} instance{s} of the Verilog module {name}")
            }
        }
    }
}

/// What an analysis's SOA limits leave out, in a sentence: how many devices
/// of each kind, then which. `checked` is whether the limits applied to any
/// device at all. `None` where they leave out nothing.
#[must_use]
pub fn soa_coverage(checked: bool, unchecked: &[SoaUnchecked]) -> Option<String> {
    let kinds = unchecked
        .iter()
        .map(|group| group.kind.counted(group.devices.len()))
        .collect::<Vec<_>>();
    let Some((last, others)) = kinds.split_last() else {
        return (!checked).then(|| {
            "No SOA limit was checked: the circuit has no diode, transistor or Verilog device."
                .to_owned()
        });
    };
    let counted = if others.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", others.join(", "))
    };
    let named = unchecked
        .iter()
        .flat_map(|group| group.devices.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(", ");
    Some(if checked {
        format!("No SOA limit applies to {counted}: {named}.")
    } else {
        format!("No SOA limit was checked. None applies to {counted}: {named}.")
    })
}

impl SoaEvaluationEvidence {
    /// Check one analysis's SOA verdicts: each rule states finite, consistent
    /// evidence, and names its device and parameter once, in canonical order.
    pub fn validate_all(evaluations: &[Self]) -> Result<(), String> {
        let mut previous: Option<&Self> = None;
        for evaluation in evaluations {
            evaluation.validate()?;
            if previous.is_some_and(|previous| {
                previous
                    .device_id
                    .cmp(&evaluation.device_id)
                    .then_with(|| previous.parameter.cmp(&evaluation.parameter))
                    .is_ge()
            }) {
                return Err("SOA evaluations must have unique canonical rule identities".to_owned());
            }
            previous = Some(evaluation);
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), String> {
        self.thresholds.validate()?;
        if let Some(duration) = self.duration {
            duration.validate()?;
        }
        crate::validation::require_non_empty(&self.device_id, "SOA device identity")?;
        crate::validation::require_non_empty(&self.unit, "SOA rule unit")?;
        crate::validation::require_non_empty(&self.description, "SOA rule description")?;
        for (label, value) in [
            ("limit", self.limit_value),
            ("worst observed value", self.worst_actual_value),
            ("worst-point time", self.worst_time_s),
        ] {
            if !value.is_finite() {
                return Err(format!(
                    "SOA evaluation for '{}' has non-finite {label}",
                    self.device_id
                ));
            }
        }
        if let Some(derating) = self.derating {
            derating.validate()?;
            if self.parameter != SoaParameterEvidence::PowerDissipation || self.unit != "W" {
                return Err(
                    "SOA temperature derating requires a power-dissipation rule in watts".into(),
                );
            }
        }
        if let Some(envelope) = &self.envelope {
            envelope.curve.validate()?;
            if !envelope.maximum_current_a.is_finite()
                || envelope.maximum_current_a <= 0.0
                || self.unit != "A"
                || crate::safety::SoaCurrentEnvelope::voltage_parameter(
                    self.parameter.runtime_parameter(),
                )
                .is_none()
                || self.derating.is_some()
            {
                return Err("An SOA current/voltage curve needs a positive current cap and an Id/Ic/Ia rule in amperes".into());
            }
        }
        if self.limit_value < 0.0
            || (self.limit_value == 0.0
                && !self.parameter.is_directional()
                && self.derating.is_none()
                && self.envelope.is_none())
        {
            return Err(format!(
                "SOA evaluation for '{}' has an invalid limit",
                self.device_id
            ));
        }
        if self.worst_actual_value < 0.0 || self.worst_time_s < 0.0 || self.sample_count == 0 {
            return Err(format!(
                "SOA evaluation for '{}' has an invalid sample count or time",
                self.device_id
            ));
        }
        let expected = match self
            .thresholds
            .verdict(self.worst_actual_value, self.limit_value)
        {
            crate::safety::SoARuleVerdict::Pass => SoaRuleVerdictEvidence::Pass,
            crate::safety::SoARuleVerdict::Warning => SoaRuleVerdictEvidence::Warning,
            crate::safety::SoARuleVerdict::Violation => SoaRuleVerdictEvidence::Violation,
            crate::safety::SoARuleVerdict::Critical => SoaRuleVerdictEvidence::Critical,
        };
        if self.duration.is_none() && self.verdict != expected {
            return Err(format!(
                "SOA evaluation for '{}' has a verdict inconsistent with its worst value",
                self.device_id
            ));
        }
        Ok(())
    }
}

impl SoaParameterEvidence {
    pub const fn runtime_parameter(self) -> crate::safety::SoAParameter {
        use crate::safety::SoAParameter;
        match self {
            SoaParameterEvidence::GateSourceVoltage => SoAParameter::Vgs,
            SoaParameterEvidence::DrainSourceVoltage => SoAParameter::Vds,
            SoaParameterEvidence::GateDrainVoltage => SoAParameter::Vgd,
            SoaParameterEvidence::BaseEmitterVoltage => SoAParameter::Vbe,
            SoaParameterEvidence::CollectorEmitterVoltage => SoAParameter::Vce,
            SoaParameterEvidence::BaseCollectorVoltage => SoAParameter::Vbc,
            SoaParameterEvidence::DrainCurrent => SoAParameter::Id,
            SoaParameterEvidence::CollectorCurrent => SoAParameter::Ic,
            SoaParameterEvidence::CollectorSubstrateVoltage => SoAParameter::Vcsub,
            SoaParameterEvidence::CollectorSubstrateVoltagePositive => SoAParameter::VcsubPositive,
            SoaParameterEvidence::CollectorSubstrateVoltageNegative => SoAParameter::VcsubNegative,
            SoaParameterEvidence::BaseSubstrateVoltage => SoAParameter::Vbsub,
            SoaParameterEvidence::BaseSubstrateVoltagePositive => SoAParameter::VbsubPositive,
            SoaParameterEvidence::BaseSubstrateVoltageNegative => SoAParameter::VbsubNegative,
            SoaParameterEvidence::EmitterSubstrateVoltage => SoAParameter::Vesub,
            SoaParameterEvidence::EmitterSubstrateVoltagePositive => SoAParameter::VesubPositive,
            SoaParameterEvidence::EmitterSubstrateVoltageNegative => SoAParameter::VesubNegative,
            SoaParameterEvidence::SubstrateCurrent => SoAParameter::Isub,
            SoaParameterEvidence::SubstrateCurrentPositive => SoAParameter::IsubPositive,
            SoaParameterEvidence::SubstrateCurrentNegative => SoAParameter::IsubNegative,
            SoaParameterEvidence::AnodeCathodeVoltage => SoAParameter::Vak,
            SoaParameterEvidence::AnodeCathodeVoltagePositive => SoAParameter::VakPositive,
            SoaParameterEvidence::AnodeCathodeVoltageNegative => SoAParameter::VakNegative,
            SoaParameterEvidence::AnodeCurrent => SoAParameter::Ia,
            SoaParameterEvidence::AnodeCurrentPositive => SoAParameter::IaPositive,
            SoaParameterEvidence::AnodeCurrentNegative => SoAParameter::IaNegative,

            SoaParameterEvidence::BodySourceVoltage => SoAParameter::Vbs,
            SoaParameterEvidence::BodySourceVoltagePositive => SoAParameter::VbsPositive,
            SoaParameterEvidence::BodySourceVoltageNegative => SoAParameter::VbsNegative,
            SoaParameterEvidence::BodyDrainVoltage => SoAParameter::Vbd,
            SoaParameterEvidence::BodyDrainVoltagePositive => SoAParameter::VbdPositive,
            SoaParameterEvidence::BodyDrainVoltageNegative => SoAParameter::VbdNegative,
            SoaParameterEvidence::GateBodyVoltage => SoAParameter::Vgb,
            SoaParameterEvidence::GateBodyVoltagePositive => SoAParameter::VgbPositive,
            SoaParameterEvidence::GateBodyVoltageNegative => SoAParameter::VgbNegative,
            SoaParameterEvidence::BulkCurrent => SoAParameter::Ibulk,
            SoaParameterEvidence::BulkCurrentPositive => SoAParameter::IbulkPositive,
            SoaParameterEvidence::BulkCurrentNegative => SoAParameter::IbulkNegative,
            SoaParameterEvidence::BackgateSourceVoltage => SoAParameter::Ves,
            SoaParameterEvidence::BackgateSourceVoltagePositive => SoAParameter::VesPositive,
            SoaParameterEvidence::BackgateSourceVoltageNegative => SoAParameter::VesNegative,
            SoaParameterEvidence::BackgateDrainVoltage => SoAParameter::Ved,
            SoaParameterEvidence::BackgateDrainVoltagePositive => SoAParameter::VedPositive,
            SoaParameterEvidence::BackgateDrainVoltageNegative => SoAParameter::VedNegative,
            SoaParameterEvidence::GateBackgateVoltage => SoAParameter::Vge,
            SoaParameterEvidence::GateBackgateVoltagePositive => SoAParameter::VgePositive,
            SoaParameterEvidence::GateBackgateVoltageNegative => SoAParameter::VgeNegative,
            SoaParameterEvidence::BackgateCurrent => SoAParameter::Ibackgate,
            SoaParameterEvidence::BackgateCurrentPositive => SoAParameter::IbackgatePositive,
            SoaParameterEvidence::BackgateCurrentNegative => SoAParameter::IbackgateNegative,
            SoaParameterEvidence::BodyBackgateVoltage => SoAParameter::VbodyBackgate,
            SoaParameterEvidence::BodyBackgateVoltagePositive => {
                SoAParameter::VbodyBackgatePositive
            }
            SoaParameterEvidence::BodyBackgateVoltageNegative => {
                SoAParameter::VbodyBackgateNegative
            }

            SoaParameterEvidence::GateCurrent => SoAParameter::Ig,
            SoaParameterEvidence::GateCurrentPositive => SoAParameter::IgPositive,
            SoaParameterEvidence::GateCurrentNegative => SoAParameter::IgNegative,
            SoaParameterEvidence::SourceCurrent => SoAParameter::Is,
            SoaParameterEvidence::SourceCurrentPositive => SoAParameter::IsPositive,
            SoaParameterEvidence::SourceCurrentNegative => SoAParameter::IsNegative,
            SoaParameterEvidence::BaseCurrent => SoAParameter::Ib,
            SoaParameterEvidence::BaseCurrentPositive => SoAParameter::IbPositive,
            SoaParameterEvidence::BaseCurrentNegative => SoAParameter::IbNegative,
            SoaParameterEvidence::EmitterCurrent => SoAParameter::Ie,
            SoaParameterEvidence::EmitterCurrentPositive => SoAParameter::IePositive,
            SoaParameterEvidence::EmitterCurrentNegative => SoAParameter::IeNegative,

            SoaParameterEvidence::PowerDissipation => SoAParameter::Pdiss,
            SoaParameterEvidence::Temperature => SoAParameter::Temp,
            SoaParameterEvidence::GateSourceVoltagePositive => SoAParameter::VgsPositive,
            SoaParameterEvidence::GateSourceVoltageNegative => SoAParameter::VgsNegative,
            SoaParameterEvidence::DrainSourceVoltagePositive => SoAParameter::VdsPositive,
            SoaParameterEvidence::DrainSourceVoltageNegative => SoAParameter::VdsNegative,
            SoaParameterEvidence::GateDrainVoltagePositive => SoAParameter::VgdPositive,
            SoaParameterEvidence::GateDrainVoltageNegative => SoAParameter::VgdNegative,
            SoaParameterEvidence::BaseEmitterVoltagePositive => SoAParameter::VbePositive,
            SoaParameterEvidence::BaseEmitterVoltageNegative => SoAParameter::VbeNegative,
            SoaParameterEvidence::CollectorEmitterVoltagePositive => SoAParameter::VcePositive,
            SoaParameterEvidence::CollectorEmitterVoltageNegative => SoAParameter::VceNegative,
            SoaParameterEvidence::BaseCollectorVoltagePositive => SoAParameter::VbcPositive,
            SoaParameterEvidence::BaseCollectorVoltageNegative => SoAParameter::VbcNegative,
            SoaParameterEvidence::DrainCurrentPositive => SoAParameter::IdPositive,
            SoaParameterEvidence::DrainCurrentNegative => SoAParameter::IdNegative,
            SoaParameterEvidence::CollectorCurrentPositive => SoAParameter::IcPositive,
            SoaParameterEvidence::CollectorCurrentNegative => SoAParameter::IcNegative,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_devices_no_limit_applies_to_are_counted_by_kind_and_named() {
        let group = |kind, devices: &[&str]| SoaUnchecked {
            kind,
            devices: devices.iter().map(|name| (*name).to_owned()).collect(),
        };
        assert_eq!(soa_coverage(true, &[]), None);
        assert_eq!(
            soa_coverage(true, &[group(SoaDeviceKind::Diode, &["D1"])]).as_deref(),
            Some("No SOA limit applies to 1 diode: D1.")
        );
        let module = SoaDeviceKind::VerilogModule("ganfet".to_owned());
        assert_eq!(
            soa_coverage(
                false,
                &[
                    group(SoaDeviceKind::Diode, &["D1", "D2"]),
                    group(module, &["X1.XQ", "X2.XQ"]),
                ]
            )
            .as_deref(),
            Some(
                "No SOA limit was checked. None applies to 2 diodes and 2 instances of the \
                 Verilog module ganfet: D1, D2, X1.XQ, X2.XQ."
            )
        );
        assert_eq!(
            soa_coverage(false, &[]).as_deref(),
            Some(
                "No SOA limit was checked: the circuit has no diode, transistor or Verilog \
                 device."
            )
        );
    }
}
