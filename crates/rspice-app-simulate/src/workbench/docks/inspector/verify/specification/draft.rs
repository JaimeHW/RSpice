//! A specification's definition as the inspector holds it while it is being
//! edited, and the picker that attaches the reference table a measurement's
//! `FILE=` reads.

use egui::Ui;
use rspice_results::specification::{
    MeasurementReferenceSource, SpecEntry, SpecPointScope, SpecificationComparison,
    SpecificationDefinition, SpecificationRole,
};
use rspice_results::verification::written_bound;
use rspice_vocabulary::product::AnalysisInstanceId;
use rspice_vocabulary::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};

use super::reference_import::{self, ReferenceExchange};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ComparisonDraftKind {
    #[default]
    Tracked,
    Minimum,
    Maximum,
    Range,
    EqualWithin,
}

impl ComparisonDraftKind {
    pub const ALL: [Self; 5] = [
        Self::Tracked,
        Self::Minimum,
        Self::Maximum,
        Self::Range,
        Self::EqualWithin,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Tracked => "Track only",
            Self::Minimum => "At least",
            Self::Maximum => "At most",
            Self::Range => "Inside range",
            Self::EqualWithin => "Equals within tolerance",
        }
    }
}

/// One specification being edited: a limit on an output, or on a
/// measurement the run writes. Numeric values remain text so partial
/// engineering notation survives frames, each written in the unit the
/// specification had when it was opened. `original` carries what no row
/// edits: the identity and requirement key, the measurement it is judged
/// under, an imported `.MEAS` card, and the requirement table and waiver it
/// came with.
#[derive(Debug, Clone, Default)]
pub struct SpecDraft {
    original: Option<SpecificationDefinition>,
    pub requirement_name: String,
    /// The measurement the specification is judged under, which no row edits.
    measurement: String,
    /// The plan output the specification limits, when it limits one.
    pub output: Option<crate::product::SavedOutputId>,
    pub measurement_reference: Option<MeasurementReferenceSource>,
    reference_import: reference_import::ReferenceImport,
    pub comparison: ComparisonDraftKind,
    /// Minimum/maximum limit, range minimum, or equality target.
    pub primary_limit: String,
    /// Range maximum or equality tolerance.
    pub secondary_limit: String,
    pub guard_band: String,
    pub unit: String,
    pub role: SpecificationRole,
    pub scope: SpecPointScope,
    pub producing_analysis: Option<AnalysisInstanceId>,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
}

impl SpecDraft {
    /// `definition` as its rows edit it, its numbers written and read under
    /// the reader's own `policy` and `locale`.
    pub fn from_definition(
        definition: &SpecificationDefinition,
        policy: QuantityPresentationPolicy,
        locale: UiNumberLocale,
    ) -> Self {
        let unit = definition.unit.trim();
        let value = |value| written_bound(value, StatedUnit::of(unit), policy, locale);
        let difference =
            |value| written_bound(value, StatedUnit::difference_in(unit), policy, locale);
        let (comparison, primary_limit, secondary_limit) = match definition.comparison {
            SpecificationComparison::Tracked => {
                (ComparisonDraftKind::Tracked, String::new(), String::new())
            }
            SpecificationComparison::Minimum { limit } => {
                (ComparisonDraftKind::Minimum, value(limit), String::new())
            }
            SpecificationComparison::Maximum { limit } => {
                (ComparisonDraftKind::Maximum, value(limit), String::new())
            }
            SpecificationComparison::Range { minimum, maximum } => {
                (ComparisonDraftKind::Range, value(minimum), value(maximum))
            }
            SpecificationComparison::EqualWithin { target, tolerance } => (
                ComparisonDraftKind::EqualWithin,
                value(target),
                difference(tolerance),
            ),
        };
        Self {
            original: Some(definition.clone()),
            requirement_name: definition.requirement_name.clone(),
            measurement: definition.measurement.clone(),
            output: definition.output,
            measurement_reference: definition.measurement_reference.clone(),
            reference_import: Default::default(),
            comparison,
            primary_limit,
            secondary_limit,
            guard_band: definition.guard_band.map(difference).unwrap_or_default(),
            unit: definition.unit.clone(),
            role: definition.role,
            scope: definition.scope.clone(),
            producing_analysis: definition.producing_analysis,
            policy,
            locale,
        }
    }

    /// Take over the reference picker `from` is waiting on, when `from` is the
    /// draft this one copies.
    ///
    /// A copied draft starts without its original's picker, because a picker
    /// answers one draft. A host that replaces its live drafts with copies
    /// therefore moves each picker across before the originals drop, or the
    /// file the operator is choosing is discarded with them.
    pub fn adopt_reference_exchange(&mut self, from: &mut Self) {
        if self.original == from.original {
            self.reference_import.adopt(&mut from.reference_import);
        }
    }

    /// Whether a reference picker opened from this draft is still waiting.
    #[cfg(test)]
    pub fn reference_exchange_pending(&self) -> bool {
        self.reference_import.is_pending()
    }

    /// Wait on `exchange` as the picker the operator opened from this draft.
    #[cfg(test)]
    pub fn await_reference_exchange(&mut self, exchange: Box<dyn ReferenceExchange>) {
        self.reference_import.await_exchange(exchange);
    }

    /// Why the fields do not read, unless the specification they were taken
    /// from does not read either: nothing typed here is at fault then.
    pub(super) fn refusal(&self) -> Option<String> {
        let problem = self.parse().err()?;
        let original = Self::from_definition(self.original.as_ref()?, self.policy, self.locale);
        original.parse().is_ok().then_some(problem)
    }

    /// Parse into a complete governed definition. `Err` identifies the field
    /// or domain invariant that refused the draft.
    pub fn parse(&self) -> Result<Option<SpecificationDefinition>, String> {
        let name = self.measurement.trim();
        if name.is_empty() {
            return Ok(None); // a draft of no specification defines none
        }
        let unit = self
            .original
            .as_ref()
            .map_or(self.unit.trim(), |original| original.unit.trim());
        let read = |text: &str, field: &str, unit: StatedUnit<'_>| -> Result<f64, String> {
            unit.read_understood(text, self.policy, self.locale)
                .map_err(|error| format!("{field}: {error}"))
        };
        let required_value = |text: &str, field: &str| read(text, field, StatedUnit::of(unit));
        let required_difference =
            |text: &str, field: &str| read(text, field, StatedUnit::difference_in(unit));
        let comparison = match self.comparison {
            ComparisonDraftKind::Tracked => SpecificationComparison::Tracked,
            ComparisonDraftKind::Minimum => SpecificationComparison::Minimum {
                limit: required_value(&self.primary_limit, "minimum limit")?,
            },
            ComparisonDraftKind::Maximum => SpecificationComparison::Maximum {
                limit: required_value(&self.primary_limit, "maximum limit")?,
            },
            ComparisonDraftKind::Range => SpecificationComparison::Range {
                minimum: required_value(&self.primary_limit, "range minimum")?,
                maximum: required_value(&self.secondary_limit, "range maximum")?,
            },
            ComparisonDraftKind::EqualWithin => SpecificationComparison::EqualWithin {
                target: required_value(&self.primary_limit, "equality target")?,
                tolerance: required_difference(&self.secondary_limit, "equality tolerance")?,
            },
        };
        let projected = SpecEntry {
            measurement: name.to_owned(),
            expression: String::new(),
            min: None,
            max: None,
            unit: self.unit.trim().to_owned(),
            scope: self.scope.clone(),
        };
        let mut definition = self
            .original
            .clone()
            .unwrap_or_else(|| SpecificationDefinition::new_from_projection(&projected));
        let requirement_name = self.requirement_name.trim();
        definition.requirement_name = if requirement_name.is_empty() {
            name.to_owned()
        } else {
            requirement_name.to_owned()
        };
        definition.measurement = name.to_owned();
        definition.output = self.output;
        if self.output.is_some() {
            // A limit on an output judges the number the run kept for it, so
            // a `.MEAS` card it was imported with no longer measures it.
            definition.define_measurement = false;
            definition.expression.clear();
        }
        definition.measurement_reference = self.measurement_reference.clone();
        definition.producing_analysis = self.producing_analysis;
        definition.comparison = comparison;
        definition.guard_band = if self.guard_band.trim().is_empty() {
            None
        } else {
            Some(required_difference(&self.guard_band, "guard band")?)
        };
        definition.role = self.role;
        definition.scope = self.scope.clone();
        definition.unit = self.unit.trim().to_owned();
        definition.validate()?;
        Ok(Some(definition))
    }
}

/// The reference-table picker of one draft, for a measurement whose `FILE=`
/// reads a table. Returns whether it changed the draft — a reference chosen
/// or cleared — so a host that commits each change knows to.
pub fn reference_authoring(
    ui: &mut Ui,
    draft: &mut SpecDraft,
    start_reference: &mut impl FnMut(
        &egui::Context,
        Option<&MeasurementReferenceSource>,
    ) -> Result<Box<dyn ReferenceExchange>, String>,
) -> bool {
    ui.push_id("measurement-reference", |ui| {
        draft
            .reference_import
            .show(ui, &mut draft.measurement_reference, start_reference)
    })
    .inner
}
