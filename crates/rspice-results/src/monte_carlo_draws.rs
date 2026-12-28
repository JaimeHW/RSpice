//! What each Monte Carlo trial drew, kept with the trial's result.
//!
//! A trial's measured values say how the circuit came out; its draws say what
//! made it come out that way, and only together do they say which varied
//! quantity moves a specification. A record holds one row per trial and one
//! column per varied quantity: the quantity table once, then each column's
//! values as `f32`, column after column. Draws are random deviates whose
//! statistics are read to three or four digits; `f32` holds seven, a part in
//! ten million of the value, which is far below the sampling noise of any
//! share, correlation or slope a few thousand trials can estimate, and it
//! halves the record. The value that reproduces a trial is its seed, not its
//! rounded draw.
//!
//! At 10,000 trials of 2,000 quantities the values are 80 MB in memory and
//! 107 MB in a file (base64); the quantity table adds about 350 kB.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub mod contributions;

/// Whether a quantity varies once for the whole circuit, once per instance,
/// or by a part's stated tolerance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VariationKind {
    Process,
    Mismatch,
    Tolerance,
}

/// Whose quantity a draw varies.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "owner", content = "name", rename_all = "snake_case")]
pub enum QuantityOwner {
    /// A parameter of the whole circuit.
    Global,
    /// One device, part or subcircuit instance, by its hierarchical path.
    Instance(String),
    /// A model card, by its name.
    Model(String),
}

impl QuantityOwner {
    /// The owner's name, `None` for the circuit's own parameters.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Global => None,
            Self::Instance(name) | Self::Model(name) => Some(name),
        }
    }
}

/// The distribution a quantity is drawn from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrawDistribution {
    Gaussian,
    Uniform,
    Lognormal,
    /// Nominal plus or minus the spread, nothing between.
    TwoPoint,
    /// A density the netlist lists with `.DISTRIBUTION`; the spread is the
    /// deviation it calls 1.
    Listed,
}

/// What a quantity's spread measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpreadKind {
    StandardDeviation,
    HalfRange,
}

/// One varied quantity, as its author states it.
// An owner is flattened into the quantity, which serde cannot combine with
// refusing unknown fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrawnQuantity {
    /// What the author calls it: `vth0`, `rsh`, `dvthn`.
    pub parameter: String,
    #[serde(flatten)]
    pub owner: QuantityOwner,
    pub kind: VariationKind,
    pub distribution: DrawDistribution,
    pub spread_kind: SpreadKind,
    /// The spread in the quantity's own unit (a fraction where `relative`).
    pub spread: f64,
    /// The spread as authored, in percent of the nominal, where the author
    /// stated it as a percentage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// The drawn value is a fraction of a model card's own value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub relative: bool,
    pub nominal: f64,
}

impl DrawnQuantity {
    /// Whether `other` names the same quantity: the same owner and
    /// parameter, whose names a deck matches without regard to case.
    #[must_use]
    pub fn same_quantity(&self, other: &Self) -> bool {
        self.key() == other.key()
    }

    /// The quantity's identity, for finding it among many.
    pub(crate) fn key(&self) -> (u8, String, String) {
        let (tag, owner) = match &self.owner {
            QuantityOwner::Global => (0, String::new()),
            QuantityOwner::Instance(path) => (1, path.to_ascii_uppercase()),
            QuantityOwner::Model(name) => (2, name.to_ascii_uppercase()),
        };
        (tag, owner, self.parameter.to_ascii_uppercase())
    }
}

/// What a run's trials drew: one row per trial, one column per quantity.
///
/// The quantity table and the values are shared, so the trials of one run
/// that drew the same quantities hold one table between them.
#[derive(Debug, Clone, PartialEq)]
pub struct MonteCarloDraws {
    quantities: Arc<[DrawnQuantity]>,
    /// Each row's trial, numbered from zero as the run requested it.
    trials: Arc<[usize]>,
    /// Column after column; NaN where a trial did not draw a quantity.
    values: Arc<[f32]>,
    /// The most draws one trial made of a deck's statistical functions that
    /// no definition named, which the record therefore cannot hold.
    unattributed: usize,
}

impl MonteCarloDraws {
    /// A record of `trials` rows over `quantities`, from its columns.
    pub fn new(
        quantities: impl Into<Arc<[DrawnQuantity]>>,
        trials: Vec<usize>,
        columns: impl IntoIterator<Item = Vec<f32>>,
        unattributed: usize,
    ) -> Result<Self, String> {
        let quantities = quantities.into();
        let mut values = Vec::with_capacity(quantities.len() * trials.len());
        let mut count = 0;
        for column in columns {
            if column.len() != trials.len() {
                return Err(format!(
                    "a column of Monte Carlo draws holds {} values for {} trials",
                    column.len(),
                    trials.len()
                ));
            }
            values.extend(column);
            count += 1;
        }
        let draws = Self {
            quantities,
            trials: trials.into(),
            values: values.into(),
            unattributed,
        };
        if count != draws.quantities.len() {
            return Err(format!(
                "Monte Carlo draws hold {count} columns for {} quantities",
                draws.quantities.len()
            ));
        }
        draws.validate()?;
        Ok(draws)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.values.len() != self.quantities.len() * self.trials.len() {
            return Err("Monte Carlo draws do not fill their table".to_owned());
        }
        let mut seen = std::collections::HashSet::with_capacity(self.quantities.len());
        for quantity in self.quantities.iter() {
            if quantity.parameter.trim().is_empty()
                || quantity
                    .owner
                    .name()
                    .is_some_and(|name| name.trim().is_empty())
            {
                return Err("a Monte Carlo draw names no parameter or owner".to_owned());
            }
            if !quantity.nominal.is_finite()
                || !quantity.spread.is_finite()
                || quantity.spread < 0.0
            {
                return Err(format!(
                    "Monte Carlo draw '{}' has no finite nominal and spread",
                    quantity.parameter
                ));
            }
            if !seen.insert(quantity.key()) {
                return Err(format!(
                    "Monte Carlo draws repeat quantity '{}'",
                    quantity.parameter
                ));
            }
        }
        if self.values.iter().any(|value| value.is_infinite()) {
            return Err("a Monte Carlo draw is infinite".to_owned());
        }
        Ok(())
    }

    #[must_use]
    pub fn quantities(&self) -> &[DrawnQuantity] {
        &self.quantities
    }

    #[must_use]
    pub fn trials(&self) -> &[usize] {
        &self.trials
    }

    #[must_use]
    pub const fn unattributed(&self) -> usize {
        self.unattributed
    }

    /// Every trial's draw of quantity `column`, row by row.
    #[must_use]
    pub fn column(&self, column: usize) -> &[f32] {
        let rows = self.trials.len();
        &self.values[column * rows..(column + 1) * rows]
    }

    /// The row of trial `trial`, where the record holds it.
    #[must_use]
    pub fn row_of(&self, trial: usize) -> Option<usize> {
        self.trials.iter().position(|&each| each == trial)
    }

    /// What row `row` drew of quantity `column`, where it drew it.
    #[must_use]
    pub fn value(&self, row: usize, column: usize) -> Option<f64> {
        let value = self.values[column * self.trials.len() + row];
        (!value.is_nan()).then_some(f64::from(value))
    }

    /// Share this record's quantity table with `other`'s where both hold
    /// the same quantities, so the trials of one run keep one table.
    pub fn share_quantities_with(&mut self, other: &Self) {
        if !Arc::ptr_eq(&self.quantities, &other.quantities) && self.quantities == other.quantities
        {
            self.quantities = Arc::clone(&other.quantities);
        }
    }

    /// Share this record's values with `other`'s where both state the same
    /// trials and values: the analyses of one trial drew the same circuit.
    pub fn share_values_with(&mut self, other: &Self) {
        self.share_quantities_with(other);
        if Arc::ptr_eq(&self.quantities, &other.quantities)
            && self.trials == other.trials
            && self
                .values
                .iter()
                .zip(other.values.iter())
                .all(|(left, right)| left.to_bits() == right.to_bits())
            && self.values.len() == other.values.len()
        {
            self.trials = Arc::clone(&other.trials);
            self.values = Arc::clone(&other.values);
        }
    }

    /// Whether `other` holds this record's quantity table, not a copy.
    #[must_use]
    pub fn shares_quantities(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.quantities, &other.quantities)
    }

    /// Whether `other` holds this record's values, not a copy.
    #[must_use]
    pub fn shares_values(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.values, &other.values)
    }
}

#[cfg(feature = "engine-evidence")]
impl From<&rspice_core::statistical_draws::VariedQuantity> for DrawnQuantity {
    fn from(quantity: &rspice_core::statistical_draws::VariedQuantity) -> Self {
        use rspice_core::statistical_draws as core;
        let (spread_kind, spread) = match quantity.spread {
            core::DrawSpread::StandardDeviation(value) => (SpreadKind::StandardDeviation, value),
            core::DrawSpread::HalfRange(value) => (SpreadKind::HalfRange, value),
        };
        Self {
            parameter: quantity.parameter.clone(),
            owner: match &quantity.owner {
                core::DrawOwner::Global => QuantityOwner::Global,
                core::DrawOwner::Instance(path) => QuantityOwner::Instance(path.clone()),
                core::DrawOwner::Model(name) => QuantityOwner::Model(name.clone()),
            },
            kind: match quantity.kind {
                core::DrawKind::Process => VariationKind::Process,
                core::DrawKind::Mismatch => VariationKind::Mismatch,
                core::DrawKind::Tolerance => VariationKind::Tolerance,
            },
            distribution: match quantity.distribution {
                core::DrawDistribution::Gaussian => DrawDistribution::Gaussian,
                core::DrawDistribution::Uniform => DrawDistribution::Uniform,
                core::DrawDistribution::Lognormal => DrawDistribution::Lognormal,
                core::DrawDistribution::TwoPoint => DrawDistribution::TwoPoint,
                core::DrawDistribution::Listed => DrawDistribution::Listed,
            },
            spread_kind,
            spread,
            percent: quantity.percent,
            relative: quantity.relative,
            nominal: quantity.nominal,
        }
    }
}

#[cfg(feature = "engine-evidence")]
impl MonteCarloDraws {
    /// The record of a run the engine sampled, `None` where it drew nothing
    /// it could name.
    pub fn of_run(
        draws: &rspice_core::statistical_draws::MonteCarloDraws,
    ) -> Result<Option<Self>, String> {
        if draws.quantities.is_empty() {
            return Ok(None);
        }
        Self::new(
            draws
                .quantities
                .iter()
                .map(DrawnQuantity::from)
                .collect::<Vec<_>>(),
            draws.trials.clone(),
            draws
                .columns
                .iter()
                .map(|column| column.iter().map(|&value| value as f32).collect()),
            draws.unattributed,
        )
        .map(Some)
    }

    /// The record of one trial, numbered `trial` from zero, `None` where it
    /// drew nothing it could name.
    pub fn of_trial(
        trial: usize,
        drawn: &rspice_core::statistical_draws::TrialDraws,
    ) -> Result<Option<Self>, String> {
        if drawn.draws.is_empty() {
            return Ok(None);
        }
        Self::new(
            drawn
                .draws
                .iter()
                .map(|draw| DrawnQuantity::from(&draw.quantity))
                .collect::<Vec<_>>(),
            vec![trial],
            drawn.draws.iter().map(|draw| vec![draw.value as f32]),
            drawn.unattributed,
        )
        .map(Some)
    }
}

/// Where an analysis's draws stand among its run's records, as a file holds
/// them: rows `row..row + rows` of record `record`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawsPlace {
    pub record: usize,
    pub row: usize,
    pub rows: usize,
}

/// A run's analyses' draws gathered as a file keeps them: one record per
/// quantity table, holding each analysis's rows once however many analyses
/// share them, and where each analysis's rows stand.
#[must_use]
pub fn gather_run_draws<'a>(
    analyses: impl IntoIterator<Item = Option<&'a MonteCarloDraws>>,
) -> (Vec<MonteCarloDraws>, Vec<Option<DrawsPlace>>) {
    struct Gathering {
        quantities: Arc<[DrawnQuantity]>,
        trials: Vec<usize>,
        columns: Vec<Vec<f32>>,
        unattributed: usize,
    }
    let mut gatherings: Vec<Gathering> = Vec::new();
    // Rows already gathered, by the values they were read from.
    let mut gathered: HashMap<(usize, usize), DrawsPlace> = HashMap::new();
    let places = analyses
        .into_iter()
        .map(|draws| {
            let draws = draws?;
            let record = gatherings
                .iter()
                .position(|gathering| Arc::ptr_eq(&gathering.quantities, &draws.quantities))
                .or_else(|| {
                    gatherings
                        .iter()
                        .position(|gathering| gathering.quantities == draws.quantities)
                })
                .unwrap_or_else(|| {
                    gatherings.push(Gathering {
                        quantities: Arc::clone(&draws.quantities),
                        trials: Vec::new(),
                        columns: vec![Vec::new(); draws.quantities.len()],
                        unattributed: 0,
                    });
                    gatherings.len() - 1
                });
            let values = (record, Arc::as_ptr(&draws.values).cast::<f32>().addr());
            if let Some(place) = gathered.get(&values) {
                return Some(*place);
            }
            let gathering = &mut gatherings[record];
            let place = DrawsPlace {
                record,
                row: gathering.trials.len(),
                rows: draws.trials.len(),
            };
            gathering.trials.extend(draws.trials.iter());
            for (index, column) in gathering.columns.iter_mut().enumerate() {
                column.extend_from_slice(draws.column(index));
            }
            gathering.unattributed = gathering.unattributed.max(draws.unattributed);
            gathered.insert(values, place);
            Some(place)
        })
        .collect();
    let records = gatherings
        .into_iter()
        .map(|gathering| MonteCarloDraws {
            values: gathering.columns.concat().into(),
            quantities: gathering.quantities,
            trials: gathering.trials.into(),
            unattributed: gathering.unattributed,
        })
        .collect();
    (records, places)
}

/// The draws each analysis held, read back from its run's `records` at
/// `places`: the analyses that held one table share it again, and those
/// that held one row share that.
pub fn place_run_draws(
    records: &[MonteCarloDraws],
    places: impl IntoIterator<Item = Option<DrawsPlace>>,
) -> Result<Vec<Option<MonteCarloDraws>>, String> {
    let mut placed: HashMap<DrawsPlace, MonteCarloDraws> = HashMap::new();
    places
        .into_iter()
        .map(|place| {
            let Some(place) = place else {
                return Ok(None);
            };
            if let Some(draws) = placed.get(&place) {
                return Ok(Some(draws.clone()));
            }
            let record = records.get(place.record).ok_or_else(|| {
                format!(
                    "an analysis names Monte Carlo draws record {} of its run, which holds {}",
                    place.record,
                    records.len()
                )
            })?;
            let end = place
                .row
                .checked_add(place.rows)
                .filter(|&end| end <= record.trials.len() && place.rows > 0)
                .ok_or_else(|| {
                    format!(
                        "an analysis names rows {} to {} of a Monte Carlo draws record of {} rows",
                        place.row,
                        place.row.saturating_add(place.rows),
                        record.trials.len()
                    )
                })?;
            let mut values = Vec::with_capacity(record.quantities.len() * place.rows);
            for index in 0..record.quantities.len() {
                values.extend_from_slice(&record.column(index)[place.row..end]);
            }
            let draws = MonteCarloDraws {
                quantities: Arc::clone(&record.quantities),
                trials: record.trials[place.row..end].into(),
                values: values.into(),
                unattributed: record.unattributed,
            };
            placed.insert(place, draws.clone());
            Ok(Some(draws))
        })
        .collect()
}

/// The values as the file holds them: little-endian `f32`, column after
/// column, in base64.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DrawsWire {
    quantities: Arc<[DrawnQuantity]>,
    trials: Arc<[usize]>,
    values: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    unattributed: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl Serialize for MonteCarloDraws {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(self.values.len() * 4);
        for value in self.values.iter() {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        DrawsWire {
            quantities: Arc::clone(&self.quantities),
            trials: Arc::clone(&self.trials),
            values: BASE64.encode(bytes),
            unattributed: self.unattributed,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MonteCarloDraws {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = DrawsWire::deserialize(deserializer)?;
        let bytes = BASE64
            .decode(wire.values.as_bytes())
            .map_err(serde::de::Error::custom)?;
        if bytes.len() % 4 != 0 {
            return Err(serde::de::Error::custom(
                "Monte Carlo draws are not whole 32-bit values",
            ));
        }
        let values = bytes
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect::<Vec<_>>();
        let draws = Self {
            quantities: wire.quantities,
            trials: wire.trials,
            values: values.into(),
            unattributed: wire.unattributed,
        };
        draws.validate().map_err(serde::de::Error::custom)?;
        Ok(draws)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn quantity(parameter: &str, owner: QuantityOwner) -> DrawnQuantity {
        DrawnQuantity {
            parameter: parameter.to_owned(),
            owner,
            kind: VariationKind::Mismatch,
            distribution: DrawDistribution::Gaussian,
            spread_kind: SpreadKind::StandardDeviation,
            spread: 2.84e-3,
            percent: None,
            relative: false,
            nominal: 0.0,
        }
    }

    #[test]
    fn a_record_survives_its_file_bit_for_bit() {
        let draws = MonteCarloDraws::new(
            vec![
                quantity("vth0", QuantityOwner::Instance("X1.M1".into())),
                quantity("kp", QuantityOwner::Model("nch".into())),
            ],
            vec![0, 2, 5],
            [vec![1.0e-3, -2.5e-3, f32::NAN], vec![0.05, -0.01, 0.0]],
            0,
        )
        .expect("a full table");
        let text = serde_json::to_string(&draws).expect("written");
        assert!(
            text.contains("\"owner\":\"instance\",\"name\":\"X1.M1\""),
            "{text}"
        );
        let read: MonteCarloDraws = serde_json::from_str(&text).expect("read");
        assert_eq!(read.quantities(), draws.quantities());
        assert_eq!(read.trials(), [0, 2, 5]);
        assert_eq!(read.value(1, 0), Some(f64::from(-2.5e-3_f32)));
        assert_eq!(read.value(2, 0), None);
        assert_eq!(read.column(1), [0.05, -0.01, 0.0]);
    }

    #[test]
    fn a_record_refuses_a_table_it_does_not_fill() {
        let quantities = vec![quantity("vth0", QuantityOwner::Global)];
        assert!(MonteCarloDraws::new(quantities.clone(), vec![0, 1], [vec![0.0]], 0).is_err());
        assert!(MonteCarloDraws::new(quantities, vec![0], Vec::<Vec<f32>>::new(), 0).is_err());
        let repeated = vec![
            quantity("vth0", QuantityOwner::Instance("M1".into())),
            quantity("VTH0", QuantityOwner::Instance("m1".into())),
        ];
        assert!(MonteCarloDraws::new(repeated, vec![0], [vec![0.0], vec![0.0]], 0).is_err());
    }

    #[test]
    fn a_run_writes_each_table_and_each_row_once() {
        let table = vec![
            quantity("vth0", QuantityOwner::Instance("M1".into())),
            quantity("vth0", QuantityOwner::Instance("M2".into())),
        ];
        let first =
            MonteCarloDraws::new(table.clone(), vec![0], [vec![1.0], vec![2.0]], 0).unwrap();
        let mut again = first.clone();
        again.share_values_with(&first);
        let mut second = MonteCarloDraws::new(table, vec![1], [vec![3.0], vec![4.0]], 2).unwrap();
        second.share_quantities_with(&first);
        let other = MonteCarloDraws::new(
            vec![quantity("kp", QuantityOwner::Model("nch".into()))],
            vec![0, 1],
            [vec![5.0, 6.0]],
            0,
        )
        .unwrap();
        let analyses = [
            Some(&first),
            Some(&again),
            None,
            Some(&second),
            Some(&other),
        ];
        let (records, places) = gather_run_draws(analyses);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].trials(), [0, 1]);
        assert_eq!(records[0].column(1), [2.0, 4.0]);
        assert_eq!(records[0].unattributed(), 2);
        assert_eq!(places[0], places[1]);
        assert_eq!(places[2], None);
        assert_eq!(
            places[3],
            Some(DrawsPlace {
                record: 0,
                row: 1,
                rows: 1
            })
        );
        let text = serde_json::to_string(&records).unwrap();
        let records: Vec<MonteCarloDraws> = serde_json::from_str(&text).unwrap();
        let read = place_run_draws(&records, places).unwrap();
        let [Some(first), Some(again), None, Some(second), Some(other)] = &read[..] else {
            panic!("every analysis reads back its draws: {read:?}");
        };
        assert!(again.shares_values(first) && second.shares_quantities(first));
        assert_eq!(second.column(0), [3.0]);
        assert_eq!(other.trials(), [0, 1]);
        let beyond = DrawsPlace {
            record: 1,
            row: 1,
            rows: 2,
        };
        assert!(place_run_draws(&records, [Some(beyond)]).is_err());
    }

    #[test]
    fn the_analyses_of_one_trial_share_one_table_and_one_row() {
        let table = vec![quantity("vth0", QuantityOwner::Instance("M1".into()))];
        let first = MonteCarloDraws::new(table.clone(), vec![3], [vec![1.5e-3]], 0).unwrap();
        let mut second = MonteCarloDraws::new(table.clone(), vec![3], [vec![1.5e-3]], 0).unwrap();
        let mut other = MonteCarloDraws::new(table, vec![4], [vec![-1.0e-3]], 0).unwrap();
        second.share_values_with(&first);
        other.share_values_with(&first);
        assert!(second.shares_values(&first));
        assert!(other.shares_quantities(&first) && !other.shares_values(&first));
    }
}
