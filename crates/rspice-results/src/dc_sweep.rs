//! Exact DC curve identities and traversal, independent of plotted axis order.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DcSweepDirection {
    Ascending,
    Descending,
    /// LIST coordinates remain in execution order, including repeats.
    AsAuthored,
}

impl DcSweepDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ascending => "Ascending",
            Self::Descending => "Descending",
            Self::AsAuthored => "As authored",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    content = "name",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DcSweepQuantity {
    NodeVoltage(String),
    BranchCurrent(String),
    /// A value a device reports at every point, named as a deck reads it: a
    /// module instance's variable, `X1:vdiff`, or a device's operating-point
    /// value, `@m1[gm]`, in the units it is reported in.
    DeviceValue {
        name: String,
        unit: String,
    },
    /// A net's voltage or a branch's current under the whole label an output
    /// gives it, where its letter is not the capital the other two write:
    /// `v(out)`.
    Labelled(String),
}

impl DcSweepQuantity {
    pub fn name(&self) -> &str {
        match self {
            Self::NodeVoltage(name) | Self::BranchCurrent(name) => name,
            Self::DeviceValue { name, .. } => name,
            Self::Labelled(label) => label_target(label),
        }
    }

    pub fn is_node_voltage(&self) -> bool {
        match self {
            Self::NodeVoltage(_) => true,
            Self::Labelled(label) => label.starts_with(['V', 'v']),
            Self::BranchCurrent(_) | Self::DeviceValue { .. } => false,
        }
    }

    /// The same quantity under `label`, a spelling of its own label that
    /// differs only in case; as it is for any other.
    #[must_use]
    pub fn labelled(&self, label: &str) -> Self {
        if !self.label().eq_ignore_ascii_case(label) {
            return self.clone();
        }
        let named = match self {
            Self::DeviceValue { unit, .. } => Self::DeviceValue {
                name: label.to_owned(),
                unit: unit.clone(),
            },
            _ if self.is_node_voltage() => Self::NodeVoltage(label_target(label).to_owned()),
            _ => Self::BranchCurrent(label_target(label).to_owned()),
        };
        if named.label() == label {
            named
        } else {
            Self::Labelled(label.to_owned())
        }
    }

    pub fn unit(&self) -> &str {
        match self {
            Self::NodeVoltage(_) => "V",
            Self::BranchCurrent(_) => "A",
            Self::DeviceValue { unit, .. } => unit,
            Self::Labelled(_) if self.is_node_voltage() => "V",
            Self::Labelled(_) => "A",
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::NodeVoltage(name) => format!("V({name})"),
            Self::BranchCurrent(name) => format!("I({name})"),
            Self::DeviceValue { name, .. } => name.clone(),
            Self::Labelled(label) => label.clone(),
        }
    }
}

/// `out` of `V(out)`; empty, which no evidence admits, for any other form.
fn label_target(label: &str) -> &str {
    label
        .strip_prefix(['V', 'v', 'I', 'i'])
        .and_then(|rest| rest.strip_prefix('(')?.strip_suffix(')'))
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DcSweepFamily {
    Single,
    Nested {
        /// The outer sources, nearest the primary first: from one member to
        /// the next the first varies fastest, as SPICE and LTspice step them.
        axes: Vec<DcNestedAxis>,
    },
    Retraced,
}

/// One outer source of a nested DC family, and the coordinates it was solved
/// at.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcNestedAxis {
    pub source: String,
    /// Actual solved coordinates, in traversal order.
    pub values: Vec<f64>,
}

/// One quantity basis and the outer axes of a family describe every curve.
/// Samples remain in the ordinary waveform owner, with ascending display axes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcSweepEvidence {
    pub source: String,
    /// The unit of the swept values: a source's volts or amperes, the
    /// temperature's degrees Celsius. A parameter states none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub direction: DcSweepDirection,
    pub quantities: Vec<DcSweepQuantity>,
    pub family: DcSweepFamily,
    /// Saved-output projection can keep a sparse subset of the solved grid.
    pub selection: DcCurveSelection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcCurveIndex {
    pub quantity: usize,
    pub member: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    content = "curves",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum DcCurveSelection {
    All,
    Saved(Vec<DcCurveIndex>),
}

/// Borrowed shape/quantity information at native, project, and worker boundaries.
pub struct DcTraceView<'a> {
    pub name: &'a str,
    pub unit: Option<&'a str>,
    pub x: DcAxis<'a>,
    pub sample_count: usize,
    pub complex: bool,
}

impl DcSweepEvidence {
    pub fn curve_indices(&self) -> impl Iterator<Item = DcCurveIndex> + '_ {
        let members = if matches!(self.selection, DcCurveSelection::All) {
            self.member_count()
        } else {
            0
        };
        let saved = match &self.selection {
            DcCurveSelection::Saved(curves) => curves.as_slice(),
            DcCurveSelection::All => &[],
        };
        (0..members)
            .flat_map(move |member| {
                (0..self.quantities.len()).map(move |quantity| DcCurveIndex { quantity, member })
            })
            .chain(saved.iter().copied())
    }

    pub fn retain_curves(&mut self, names: &HashSet<String>) {
        let retained = self
            .curve_indices()
            .filter(|curve| {
                names.contains(&self.trace_name(&self.quantities[curve.quantity], curve.member))
            })
            .collect::<Vec<_>>();
        if self.quantities.len().checked_mul(self.member_count()) != Some(retained.len()) {
            self.selection = DcCurveSelection::Saved(retained);
        }
    }

    /// Keeps the curves whose names `keeps` answers for, and the quantities
    /// that have one. Answers the new place of each quantity. The evidence of
    /// a sweep that keeps none is none.
    pub fn keep_curves(&mut self, keeps: impl Fn(&str) -> bool) -> Vec<Option<usize>> {
        let mut curves: Vec<DcCurveIndex> = self
            .curve_indices()
            .filter(|curve| keeps(&self.trace_name(&self.quantities[curve.quantity], curve.member)))
            .collect();
        let has_curve: HashSet<usize> = curves.iter().map(|curve| curve.quantity).collect();
        let mut next = 0..;
        let places: Vec<Option<usize>> = (0..self.quantities.len())
            .map(|quantity| has_curve.contains(&quantity).then(|| next.next())?)
            .collect();
        let mut quantity = 0..;
        self.quantities.retain(|_| {
            quantity
                .next()
                .is_some_and(|place| has_curve.contains(&place))
        });
        for curve in &mut curves {
            curve.quantity = places[curve.quantity].unwrap_or_default();
        }
        self.selection = if curves.len() == self.quantities.len() * self.member_count() {
            DcCurveSelection::All
        } else {
            DcCurveSelection::Saved(curves)
        };
        places
    }

    pub fn member_count(&self) -> usize {
        match &self.family {
            DcSweepFamily::Single => 1,
            DcSweepFamily::Nested { axes } => axes.iter().map(|axis| axis.values.len()).product(),
            DcSweepFamily::Retraced => 2,
        }
    }

    /// The ordinal keeps every nested member distinct even when a displayed
    /// coordinate is rounded by a consumer. Node and branch namespaces differ.
    pub fn trace_name(&self, quantity: &DcSweepQuantity, member: usize) -> String {
        self.member_trace_name(&quantity.label(), member)
    }

    /// Use one member naming rule for solved quantities and authored outputs.
    pub fn member_trace_name(&self, label: &str, member: usize) -> String {
        match &self.family {
            DcSweepFamily::Single => label.to_owned(),
            DcSweepFamily::Nested { .. } => {
                let coordinates = self
                    .member_coordinates(member)
                    .into_iter()
                    .map(|(source, value)| format!("{source}={value}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{label} [{coordinates}; point {}]", member + 1)
            }
            DcSweepFamily::Retraced => {
                let branch = if member == 0 { "forward" } else { "reverse" };
                format!("{label} [{branch}]")
            }
        }
    }

    /// A nested member's name split into the quantity it labels and its
    /// point number, as [`Self::member_trace_name`] writes them: `("V(OUT)",
    /// 4)` for `V(OUT) [V2=0, V3=1; point 4]`. `None` for any other name.
    pub fn split_member_point(name: &str) -> Option<(&str, usize)> {
        let (head, point) = name.strip_suffix(']')?.rsplit_once("; point ")?;
        let point = point.parse().ok()?;
        let (label, _) = head.rsplit_once(" [")?;
        Some((label, point))
    }

    /// Each outer source of a nested family and its value at `member`,
    /// nearest the primary first. Empty for any other family.
    pub fn member_coordinates(&self, member: usize) -> Vec<(&str, f64)> {
        let DcSweepFamily::Nested { axes } = &self.family else {
            return Vec::new();
        };
        let mut rest = member;
        axes.iter()
            .filter(|axis| !axis.values.is_empty())
            .map(|axis| {
                let value = axis.values[rest % axis.values.len()];
                rest /= axis.values.len();
                (axis.source.as_str(), value)
            })
            .collect()
    }

    pub fn terminal_sample(&self, member: usize, sample_count: usize) -> Option<usize> {
        let descending = self.direction == DcSweepDirection::Descending;
        let reverse = matches!(self.family, DcSweepFamily::Retraced) && member == 1;
        if sample_count == 0 || member >= self.member_count() {
            None
        } else if descending != reverse {
            Some(0)
        } else {
            Some(sample_count - 1)
        }
    }

    pub fn validate_axis(&self, axis: &[f64]) -> Result<(), String> {
        if self.direction == DcSweepDirection::AsAuthored {
            if axis.is_empty() || axis.iter().any(|value| !value.is_finite()) {
                return Err("DC list coordinates must be finite and nonempty".into());
            }
            Ok(())
        } else {
            validate_axis(axis)
        }
    }

    /// [`Self::validate_axis`] of a curve's axis, a retained one read a block at a time. A stored
    /// run's axis that ascends was checked strictly ascending as its run ended, and is not read
    /// again. One that cannot be read now is judged once it can.
    pub fn validate_curve_axis(&self, axis: DcAxis<'_>) -> Result<(), String> {
        let axis = match axis {
            DcAxis::Samples(samples) => return self.validate_axis(samples),
            DcAxis::Retained(values) => values,
        };
        if let Some(samples) = axis.in_memory() {
            return self.validate_axis(samples);
        }
        if self.direction == DcSweepDirection::AsAuthored {
            if axis.is_empty()
                || (axis.can_be_read() && axis.samples(..).any(|value| !value.is_finite()))
            {
                return Err("DC list coordinates must be finite and nonempty".into());
            }
            return Ok(());
        }
        let mut previous = f64::NEG_INFINITY;
        let ascending = axis.is_ascending_axis()
            || !axis.can_be_read()
            || axis.samples(..).all(|value| {
                let ordered = value.is_finite() && value > previous;
                previous = value;
                ordered
            });
        if axis.is_empty() || !ascending {
            Err("DC sweep display axis must be finite and strictly ascending".to_owned())
        } else {
            Ok(())
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.source.trim().is_empty() || self.source.trim() != self.source {
            return Err("DC sweep result has an invalid primary source".to_owned());
        }
        if self.quantities.is_empty() {
            return Err("DC sweep result has no solved quantities".to_owned());
        }
        let mut identities = HashSet::with_capacity(self.quantities.len());
        for quantity in &self.quantities {
            let name = quantity.name();
            // Nets and branches fold case. A module's variables do not: `gm`
            // and `GM` are two.
            let identity = match quantity {
                DcSweepQuantity::DeviceValue { name, .. } => name.clone(),
                _ => quantity.label().to_ascii_lowercase(),
            };
            if name.trim().is_empty()
                || name.trim() != name
                || !identities.insert(identity)
                || (quantity.is_node_voltage() && (name == "0" || name.eq_ignore_ascii_case("gnd")))
            {
                return Err(
                    "DC sweep result has an invalid or duplicate solved quantity".to_owned(),
                );
            }
        }
        if let DcSweepFamily::Nested { axes } = &self.family {
            if axes.is_empty() {
                return Err("Nested DC sweep is missing its secondary source or points".to_owned());
            }
            for (index, axis) in axes.iter().enumerate() {
                let source = &axis.source;
                if source.trim().is_empty() || source.trim() != source || axis.values.is_empty() {
                    return Err(
                        "Nested DC sweep is missing its secondary source or points".to_owned()
                    );
                }
                if source.eq_ignore_ascii_case(&self.source)
                    || axes[..index]
                        .iter()
                        .any(|inner| inner.source.eq_ignore_ascii_case(source))
                {
                    return Err(
                        "Nested DC sweep must name distinct primary and secondary sources"
                            .to_owned(),
                    );
                }
                if axis.values.iter().any(|value| !value.is_finite()) {
                    return Err("Nested DC sweep has a non-finite coordinate".to_owned());
                }
            }
        }
        if let DcCurveSelection::Saved(curves) = &self.selection {
            let mut seen = HashSet::with_capacity(curves.len());
            if curves.iter().any(|curve| {
                curve.quantity >= self.quantities.len()
                    || curve.member >= self.member_count()
                    || !seen.insert(*curve)
            }) {
                return Err(
                    "DC saved-curve selection has an invalid or duplicate identity".to_owned(),
                );
            }
        }
        Ok(())
    }

    pub fn validate_traces<'a>(
        &self,
        primary_axis: &'a [f64],
        traces: impl IntoIterator<Item = DcTraceView<'a>>,
    ) -> Result<(), String> {
        self.validate_trace_coverage(traces, Some(primary_axis))
    }

    pub fn validate_retained_traces<'a>(
        &self,
        traces: impl IntoIterator<Item = DcTraceView<'a>>,
    ) -> Result<(), String> {
        self.validate_trace_coverage(traces, None)
    }

    fn validate_trace_coverage<'a>(
        &self,
        traces: impl IntoIterator<Item = DcTraceView<'a>>,
        primary_axis: Option<&'a [f64]>,
    ) -> Result<(), String> {
        self.validate()?;
        let mut by_name = HashMap::new();
        for trace in traces {
            if by_name.insert(trace.name, trace).is_some() {
                return Err("DC sweep contains duplicate curve names".to_owned());
            }
        }
        let count = match &self.selection {
            DcCurveSelection::All => self.quantities.len().checked_mul(self.member_count()),
            DcCurveSelection::Saved(curves) => Some(curves.len()),
        };
        if count.is_none_or(|count| count > by_name.len())
            || (primary_axis.is_some()
                && (count != Some(by_name.len())
                    || !matches!(self.selection, DcCurveSelection::All)))
        {
            return Err(
                "DC sweep curves do not cover the declared quantity/coordinate space".to_owned(),
            );
        }
        if let Some(axis) = primary_axis {
            self.validate_axis(axis)?;
        }
        let mut reference_axis = primary_axis.map(DcAxis::Samples);
        for curve in self.curve_indices() {
            let member = curve.member;
            let quantity = &self.quantities[curve.quantity];
            let name = self.trace_name(quantity, member);
            let trace = by_name
                .get(name.as_str())
                .ok_or_else(|| format!("DC sweep is missing the solved curve '{name}'"))?;
            // A value its device states no units for is retained with none.
            if trace.unit.unwrap_or_default() != quantity.unit() || trace.complex {
                return Err(format!(
                    "DC sweep curve '{name}' has an inconsistent quantity"
                ));
            }
            if trace.x.is_empty() || trace.x.len() != trace.sample_count {
                return Err(format!(
                    "DC sweep curve '{name}' has an invalid sample shape"
                ));
            }
            if let Some(reference) = reference_axis {
                if !reference.same_as(trace.x) {
                    return Err("DC sweep curves have different primary axes".to_owned());
                }
            } else {
                self.validate_curve_axis(trace.x)?;
                reference_axis = Some(trace.x);
            }
        }
        Ok(())
    }
}

/// A DC curve's primary axis: samples in memory, or a retained series, which may be stored.
#[derive(Debug, Clone, Copy)]
pub enum DcAxis<'a> {
    Samples(&'a [f64]),
    Retained(&'a crate::waveform::WaveformValues),
}

impl DcAxis<'_> {
    pub fn len(self) -> usize {
        match self {
            Self::Samples(samples) => samples.len(),
            Self::Retained(values) => values.len(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Whether both hold the same samples, compared without reading when they are the same
    /// samples. An axis that cannot be read now is compared once it can: by its length here.
    pub fn same_as(self, other: DcAxis<'_>) -> bool {
        match (self, other) {
            (Self::Samples(left), DcAxis::Samples(right)) => {
                std::ptr::eq(left, right) || left == right
            }
            (Self::Samples(samples), DcAxis::Retained(values)) => *values == *samples,
            (Self::Retained(values), DcAxis::Samples(samples)) => *values == *samples,
            (Self::Retained(left), DcAxis::Retained(right)) => {
                if left.can_be_read() && right.can_be_read() {
                    left == right
                } else {
                    left.len() == right.len()
                }
            }
        }
    }
}

pub(super) fn validate_axis(axis: &[f64]) -> Result<(), String> {
    if axis.is_empty()
        || axis.iter().any(|value| !value.is_finite())
        || axis.windows(2).any(|pair| pair[1] <= pair[0])
    {
        Err("DC sweep display axis must be finite and strictly ascending".to_owned())
    } else {
        Ok(())
    }
}
