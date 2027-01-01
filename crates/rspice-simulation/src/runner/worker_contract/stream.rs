//! What a browser worker posts while it solves: the points it accepted and
//! how far it is, together and at most every tenth of a second, as often as
//! the page draws them.

use std::time::Duration;

use web_time::Instant;

use rspice_simulation_contract::progress::{WorkerProgressSnapshot, WorkerProgressStatus};

use crate::live_transient::TransientSampleDelta;
use crate::live_transient::packed::{PackedPoints, PointPacker};

const POSTED_EVERY: Duration = Duration::from_millis(100);

/// One message of a running request.
#[derive(Debug, Default)]
pub(super) struct StreamMessage {
    pub(super) progress: Option<WorkerProgressSnapshot>,
    pub(super) points: Vec<PackedPoints>,
}

/// Gathers one request's points and progress into its messages.
#[derive(Debug, Default)]
pub(super) struct RequestStream {
    packer: PointPacker,
    held: Option<WorkerProgressSnapshot>,
    /// The stage the page was last told of, and when it was last told anything.
    told: Option<std::mem::Discriminant<WorkerProgressStatus>>,
    posted: Option<Instant>,
}

impl RequestStream {
    /// The run says how far it is. Another stage is posted at once, since the
    /// run may say nothing more until that stage ends; how far one stage has
    /// come waits its turn.
    pub(super) fn progress(
        &mut self,
        snapshot: WorkerProgressSnapshot,
        now: Instant,
    ) -> Option<StreamMessage> {
        let measured = matches!(
            snapshot.status,
            WorkerProgressStatus::Transient { .. }
                | WorkerProgressStatus::DcSweep { .. }
                | WorkerProgressStatus::AcAnalysis { .. }
                | WorkerProgressStatus::NoiseAnalysis { .. }
        );
        let stage = std::mem::discriminant(&snapshot.status);
        self.held = Some(snapshot);
        if measured && self.told == Some(stage) {
            self.when_due(now)
        } else {
            self.told = Some(stage);
            self.post(now)
        }
    }

    /// The run accepted a point.
    pub(super) fn point(
        &mut self,
        point: TransientSampleDelta,
        now: Instant,
    ) -> Option<StreamMessage> {
        self.packer.push(point);
        self.when_due(now)
    }

    /// Everything not posted yet, for the end of the run: it goes before the
    /// result, so the live plot ends where the run did.
    pub(super) fn finish(&mut self) -> Option<StreamMessage> {
        self.post(Instant::now())
    }

    fn when_due(&mut self, now: Instant) -> Option<StreamMessage> {
        let due = self
            .posted
            .is_none_or(|posted| now.saturating_duration_since(posted) >= POSTED_EVERY);
        if due { self.post(now) } else { None }
    }

    fn post(&mut self, now: Instant) -> Option<StreamMessage> {
        let message = StreamMessage {
            progress: self.held.take(),
            points: self.packer.take(),
        };
        if message.progress.is_none() && message.points.is_empty() {
            return None;
        }
        self.posted = Some(now);
        Some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_transient::packed::PointUnpacker;
    use crate::progress::SimulationStatus;

    /// A step every 10 us for a second: the page gets some ten messages, with
    /// every point in them, and hears of a new stage at once.
    #[test]
    fn a_running_transient_posts_ten_messages_a_second_and_every_point() {
        let start = Instant::now();
        let at = |step: u32| start + Duration::from_micros(10) * step;
        let snapshot = |status| WorkerProgressSnapshot::from_status(7, &status, Duration::ZERO);
        let mut stream = RequestStream::default();
        let mut messages = Vec::new();
        messages.extend(stream.progress(snapshot(SimulationStatus::DcOperatingPoint), at(0)));
        assert_eq!(messages.len(), 1);
        for step in 1..=100_000 {
            let time = f64::from(step) * 1e-9;
            messages.extend(stream.progress(
                snapshot(SimulationStatus::Transient {
                    time,
                    stop_time: 1e-4,
                }),
                at(step),
            ));
            messages.extend(stream.point(TransientSampleDelta::at(time), at(step)));
        }
        messages.extend(stream.progress(snapshot(SimulationStatus::Finishing), at(100_001)));
        assert!(messages.len() <= 13, "{} messages", messages.len());
        assert!(
            messages
                .iter()
                .skip(1)
                .all(|message| message.progress.is_some())
        );
        assert!(stream.finish().is_none(), "nothing is left to post");

        messages.extend(stream.point(TransientSampleDelta::at(2.0), at(100_002)));
        messages.extend(stream.finish());
        let mut unpacker = PointUnpacker::default();
        let mut times = Vec::new();
        for points in messages.into_iter().flat_map(|message| message.points) {
            times.extend(unpacker.unpack(points).unwrap().map(|point| point.time));
        }
        assert_eq!(times.len(), 100_001, "every point, the last one included");
        assert!(times.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
