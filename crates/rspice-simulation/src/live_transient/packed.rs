//! A transient's points packed for a host with a memory of its own.
//!
//! A browser solves in a worker, and what it posts to the page is taken apart
//! there, value by value, on the thread that draws. A point as a list of
//! named values costs the page more than the point cost the solver, so points
//! travel in batches: the signals once, then one array of numbers.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{TransientSampleDelta, TransientWaveformSample};

/// One signal of the rows: its name and the unit of its values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackedSignal {
    name: Arc<str>,
    y_unit: Arc<str>,
}

/// What a batch says beside its numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackedHeader {
    /// The signals of its rows, unless they are those of the batch before it.
    signals: Option<Vec<PackedSignal>>,
    rows: usize,
    /// The points that say more than their analog values, without those, each
    /// with its row.
    carrying: Vec<(usize, TransientSampleDelta)>,
}

/// Consecutive points of the same signals: for each its time, then one value
/// for each signal.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PackedPoints {
    pub(crate) header: PackedHeader,
    pub(crate) numbers: Vec<f64>,
}

/// Packs the points of one run as it accepts them.
#[cfg(any(all(target_arch = "wasm32", feature = "browser-worker"), test))]
#[derive(Debug, Default)]
pub(crate) struct PointPacker {
    signals: Vec<PackedSignal>,
    batches: Vec<PackedPoints>,
}

#[cfg(any(all(target_arch = "wasm32", feature = "browser-worker"), test))]
impl PointPacker {
    pub(crate) fn push(&mut self, mut point: TransientSampleDelta) {
        let values = std::mem::take(&mut point.waveforms);
        let same_signals =
            values.len() == self.signals.len()
                && self.signals.iter().zip(&values).all(|(signal, value)| {
                    signal.name == value.name && signal.y_unit == value.y_unit
                });
        if !same_signals {
            self.signals = values
                .iter()
                .map(|value| PackedSignal {
                    name: Arc::clone(&value.name),
                    y_unit: Arc::clone(&value.y_unit),
                })
                .collect();
        }
        if !same_signals || self.batches.is_empty() {
            self.batches.push(PackedPoints {
                header: PackedHeader {
                    signals: (!same_signals).then(|| self.signals.clone()),
                    rows: 0,
                    carrying: Vec::new(),
                },
                numbers: Vec::new(),
            });
        }
        let batch = self.batches.last_mut().expect("a batch was begun");
        batch.numbers.push(point.time);
        batch
            .numbers
            .extend(values.into_iter().map(|value| value.value));
        if !point.carries_nothing() {
            batch.header.carrying.push((batch.header.rows, point));
        }
        batch.header.rows += 1;
    }

    /// Everything packed since the last time, in the order it was pushed.
    pub(crate) fn take(&mut self) -> Vec<PackedPoints> {
        std::mem::take(&mut self.batches)
    }
}

/// Reads the batches of one run back into its points, in their order.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, Default)]
pub(crate) struct PointUnpacker {
    signals: Vec<PackedSignal>,
}

#[cfg(any(target_arch = "wasm32", test))]
impl PointUnpacker {
    /// The points of `packed`, or `None` where its numbers are not the rows
    /// its header states.
    pub(crate) fn unpack(
        &mut self,
        packed: PackedPoints,
    ) -> Option<impl Iterator<Item = TransientSampleDelta> + '_> {
        let PackedPoints { header, numbers } = packed;
        if let Some(signals) = header.signals {
            self.signals = signals;
        }
        let signals = &self.signals;
        let row = signals.len() + 1;
        if header.rows.checked_mul(row) != Some(numbers.len()) {
            return None;
        }
        let mut carrying = header.carrying.into_iter().peekable();
        Some((0..header.rows).map(move |index| {
            let values = &numbers[index * row..(index + 1) * row];
            let mut point = carrying
                .next_if(|(carrier, _)| *carrier == index)
                .map_or_else(|| TransientSampleDelta::at(values[0]), |(_, point)| point);
            point.waveforms = signals
                .iter()
                .zip(&values[1..])
                .map(|(signal, value)| TransientWaveformSample {
                    name: Arc::clone(&signal.name),
                    value: *value,
                    y_unit: Arc::clone(&signal.y_unit),
                })
                .collect();
            point
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_transient::TransientDigitalEventSample;

    fn point(time: f64, values: &[(&str, f64)]) -> TransientSampleDelta {
        TransientSampleDelta {
            waveforms: values
                .iter()
                .map(|(name, value)| TransientWaveformSample {
                    name: (*name).into(),
                    value: *value,
                    y_unit: "V".into(),
                })
                .collect(),
            ..TransientSampleDelta::at(time)
        }
    }

    /// Whatever a point carries comes out of its batch as it went in, and the
    /// names travel only where they change.
    #[test]
    fn packed_points_come_back_as_they_were_and_name_their_signals_once() {
        let mut points = vec![
            point(0.0, &[("in", 1.0), ("out", 0.0)]),
            point(1e-9, &[("in", 1.0), ("out", f64::INFINITY)]),
            point(2e-9, &[("in", 1.0), ("out", 0.5)]),
            point(3e-9, &[("in", 1.0), ("out", 0.75)]),
            point(4e-9, &[("q", 5.0)]),
        ];
        points[2].events.push(TransientDigitalEventSample {
            time_s: Some(1.5e-9),
            name: "clk".into(),
            value_code: 1,
        });
        points[3].event_delivery_complete = false;

        let mut packer = PointPacker::default();
        let mut unpacker = PointUnpacker::default();
        let mut returned = Vec::new();
        let mut named = 0;
        for sent_together in [&points[..1], &points[1..]] {
            for point in sent_together {
                packer.push(point.clone());
            }
            for packed in packer.take() {
                named += usize::from(packed.header.signals.is_some());
                let header = serde_json::to_string(&packed.header).unwrap();
                returned.extend(
                    unpacker
                        .unpack(PackedPoints {
                            header: serde_json::from_str(&header).unwrap(),
                            numbers: packed.numbers,
                        })
                        .expect("the rows the header states"),
                );
            }
        }
        assert_eq!(returned, points);
        assert_eq!(named, 2, "once for each set of signals");

        packer.push(points[4].clone());
        let mut short = packer.take().remove(0);
        short.numbers.pop();
        assert!(unpacker.unpack(short).is_none());
    }
}
