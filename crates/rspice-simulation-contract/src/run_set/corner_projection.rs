//! Project a declared run space into executable corner configuration.

use super::{
    ReferencePoint, RunSetCompositionMode, RunSetDimensionKind, RunSetState, resolve_space,
    validate,
};
use crate::corner_config::{CornerBaseAnalysis, CornerConfig, CornerPointSpec};
use rspice_vocabulary::product::ModelSections;

impl RunSetState {
    /// Derive the executable corner configuration this run set declares.
    ///
    /// Every enabled dimension binds to one axis of the corner executor, so the
    /// space shown on the page and the space the engine expands are the same
    /// declaration read twice rather than two configurations kept in step. A
    /// dimension that is absent contributes exactly one point: the run still
    /// happens, at the deck's own value for that quantity.
    ///
    /// A filtered space cannot be stated as axes at all — that is the point of
    /// it — so it is carried as the resolved point list instead, and so is a
    /// space with model files' rows, whose sections combine file by file. The
    /// axes are still emitted, holding the distinct values those points use,
    /// because the section sets are what decide which model sections are
    /// materialized.
    pub fn to_corner_config(
        &self,
        base_analysis: CornerBaseAnalysis,
        reference: ReferencePoint,
    ) -> Result<CornerConfig, String> {
        let validation = validate(self, 1);
        if let Some(error) = validation.errors.first() {
            return Err(error.message.clone());
        }

        // No model file's row: every point reads the sections the test
        // chooses.
        let section_sets = vec![ModelSections::chosen()];

        // With no supply axis the ratio the executor applies is 1.0, so the
        // deck's own supply is used untouched. The value itself is arbitrary
        // and only has to match the nominal the executor divides by.
        let (voltages, supply_source_names) =
            match self.enabled_dimension_of(RunSetDimensionKind::Supply) {
                Some(dimension) => (
                    dimension.canonical_values(),
                    dimension.target.supply_sources().to_vec(),
                ),
                None => (vec![UNSWEPT_SUPPLY], Vec::new()),
            };

        let temperatures = match self.enabled_dimension_of(RunSetDimensionKind::Temperature) {
            Some(dimension) => dimension.canonical_values(),
            None => vec![reference.temperature_celsius],
        };

        // A named corner's point is not a combination of the axes' values,
        // so a space with corners is carried as its point list, as a filtered
        // one is, and so is one whose model files' rows combine.
        let points = if self.composition.filters()
            || self.enabled_corners().next().is_some()
            || self
                .enabled_dimension_of(RunSetDimensionKind::ModelSection)
                .is_some()
        {
            explicit_points(self, reference)?
        } else {
            Vec::new()
        };

        // An axis value every point excluded is a value the run never reaches,
        // and keeping it would demand sections for a point that is not
        // executed. So a filtered space narrows its axes to the values its
        // points actually use, and takes in a value only a named corner gives.
        let config = if points.is_empty() {
            CornerConfig {
                section_sets,
                voltages,
                supply_source_names,
                temperatures,
                full_matrix: self.composition.mode != RunSetCompositionMode::Zipped,
                points,
                base_analysis,
            }
        } else {
            CornerConfig {
                section_sets: used(&[], &points, |point| point.sections.clone()),
                voltages: used(&voltages, &points, |point| point.voltage),
                supply_source_names,
                temperatures: used(&temperatures, &points, |point| point.temperature_celsius),
                full_matrix: true,
                points,
                base_analysis,
            }
        };
        config.validate()?;
        Ok(config)
    }
}

/// The resolved points of a filtered space, each stated in full: the
/// points of the declared space, which a Monte Carlo run draws its trials at.
///
/// An axis the run set does not declare has no coordinate on the point, so
/// it is filled from the plan's reference here — the executor takes points,
/// not partial ones, and leaving a hole would make the filtered path
/// disagree with the axis path about what an undeclared axis means.
fn explicit_points(
    state: &RunSetState,
    reference: ReferencePoint,
) -> Result<Vec<CornerPointSpec>, String> {
    let resolved = resolve_space(state).ok_or_else(|| {
        "The declared space does not expand exactly, so its points cannot be executed".to_owned()
    })?;
    resolved
        .into_iter()
        .map(|point| {
            let mut spec = CornerPointSpec {
                sections: ModelSections::chosen(),
                voltage: UNSWEPT_SUPPLY,
                temperature_celsius: reference.temperature_celsius,
            };
            for (dimension, value) in &point.coordinates {
                if !value.reads() {
                    return Err(format!("{} is not a usable value", value.lexical));
                }
                let canonical = value.canonical.unwrap_or_default();
                match dimension.kind() {
                    RunSetDimensionKind::ModelSection => {
                        let file = dimension
                            .target
                            .model_file()
                            .ok_or_else(|| format!("{} names no model file", dimension.name))?;
                        if !value.follows_test() {
                            spec.sections = spec.sections.with(file, &value.sections);
                        }
                    }
                    RunSetDimensionKind::Supply => spec.voltage = canonical,
                    RunSetDimensionKind::Temperature => spec.temperature_celsius = canonical,
                    // Non-PVT coordinates are materialized directly into
                    // the prepared task/deck. They do not alter the corner
                    // projection used by legacy corner services.
                    RunSetDimensionKind::Parameter
                    | RunSetDimensionKind::Source
                    | RunSetDimensionKind::InstanceParameter => {}
                }
            }
            Ok(spec)
        })
        .collect()
}

/// The values at least one point uses: the declared ones in declaration
/// order, then those only a named corner gives, in the order its points use
/// them.
fn used<T: PartialEq + Clone>(
    declared: &[T],
    points: &[CornerPointSpec],
    coordinate: impl Fn(&CornerPointSpec) -> T,
) -> Vec<T> {
    let mut used: Vec<T> = declared
        .iter()
        .filter(|value| points.iter().any(|point| coordinate(point) == **value))
        .cloned()
        .collect();
    for point in points {
        let value = coordinate(point);
        if !declared.contains(&value) && !used.contains(&value) {
            used.push(value);
        }
    }
    used
}

/// Placeholder supply used when no supply axis is declared. It is both the
/// swept value and the nominal it is divided by, so the executor's ratio is
/// exactly one.
const UNSWEPT_SUPPLY: f64 = 1.0;
