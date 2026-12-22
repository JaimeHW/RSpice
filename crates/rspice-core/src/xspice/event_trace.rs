//! Waveform changes belong to the same rollback image as their event values.
use super::EventValue;
use std::sync::Arc;

/// HDL identifiers preserve case. A case-folded deck reference is usable
/// only when it names a single spelling. Never choose by declaration order.
pub(crate) fn event_named<'a, T>(
    name: &str,
    candidates: impl IntoIterator<Item = (&'a str, T)>,
) -> Result<Option<T>, String> {
    let mut folded = None;
    let mut other = None;
    for (candidate, value) in candidates {
        if candidate == name {
            return Ok(Some(value));
        }
        if candidate.eq_ignore_ascii_case(name) {
            match &folded {
                Some((first, _)) if candidate != *first => other = Some(candidate),
                None => folded = Some((candidate, value)),
                _ => {}
            }
        }
    }
    match (folded, other) {
        (Some((first, _)), Some(second)) => Err(format!(
            "ambiguous event name '{name}' matches both '{first}' and '{second}'. \
             Use the exact HDL spelling"
        )),
        (found, _) => Ok(found.map(|(_, value)| value)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct EventTracePoint {
    pub time: f64,
    pub node: usize,
    pub value: EventValue,
}

/// What the event nets did since the last accepted point.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)]
pub struct EventChanges {
    /// The value changes of the nets a trace is kept for, each at its instant.
    pub points: Vec<EventTracePoint>,
    /// Every net whose committed value may have moved, traced or not, in no
    /// order and with repeats. An accepted point publishes the values of
    /// these nets and of no other, so whatever writes an event net's value
    /// names the net here.
    pub nets: Vec<usize>,
}

impl EventChanges {
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty() && self.nets.is_empty()
    }

    fn append(&mut self, later: &mut Self) {
        self.points.append(&mut later.points);
        self.nets.append(&mut later.nets);
    }

    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.points.clear();
        self.nets.clear();
    }
}

/// Disabled until transient initialization configures it, ahead of its
/// baseline snapshot, and for a run that publishes no events: an empty
/// retention list. Cloning a trial clones its pending changes, so rejected
/// events cannot escape into accepted results.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)]
pub struct EventTraceJournal {
    retained: Arc<[bool]>,
    changes: EventChanges,
}

impl EventTraceJournal {
    /// Trace retention is immutable checkpoint identity. Publications belong
    /// to the result sink and must be delivered before capture or replacement.
    #[doc(hidden)]
    pub fn checkpoint_retention(&self) -> Result<&[bool], String> {
        if !self.changes.is_empty() {
            return Err("event waveform publications must be drained before checkpointing".into());
        }
        Ok(&self.retained)
    }

    #[doc(hidden)]
    pub fn configure(&mut self, retained: Arc<[bool]>) {
        self.retained = retained;
        self.changes.clear();
    }

    /// Net `node` took `value` at `time`.
    #[doc(hidden)]
    pub fn record(&mut self, time: f64, node: usize, value: EventValue) {
        self.note(node);
        if node
            .checked_sub(1)
            .and_then(|index| self.retained.get(index))
            .copied()
            .unwrap_or(false)
        {
            self.changes
                .points
                .push(EventTracePoint { time, node, value });
        }
    }

    /// The committed value of net `node` may have moved, at an instant the
    /// writer does not know: the next accepted point publishes it at its own.
    #[doc(hidden)]
    pub fn note(&mut self, node: usize) {
        if !self.retained.is_empty() {
            self.changes.nets.push(node);
        }
    }

    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    #[doc(hidden)]
    pub fn drain_into(&mut self, changes: &mut EventChanges) {
        changes.append(&mut self.changes);
    }

    /// Which nets a trace is kept for, by node less one.
    #[cfg(feature = "veriloga")]
    pub(crate) fn retention(&self) -> &[bool] {
        &self.retained
    }
}

/// One waveform value per node, domain and physical instant. Stable ordering
/// retains the final delta-cycle value without inventing zero-duration pulses.
/// Digital and real domains remain distinct even on a hybrid circuit node.
#[doc(hidden)]
pub fn settle_trace_points(points: &mut Vec<EventTracePoint>) {
    fn domain(value: EventValue) -> bool {
        matches!(value, EventValue::Real(_))
    }
    points.sort_by(|left, right| {
        left.time
            .total_cmp(&right.time)
            .then_with(|| left.node.cmp(&right.node))
            .then_with(|| domain(left.value).cmp(&domain(right.value)))
    });
    points.dedup_by(|later, earlier| {
        if later.time == earlier.time
            && later.node == earlier.node
            && domain(later.value) == domain(earlier.value)
        {
            earlier.value = later.value;
            true
        } else {
            false
        }
    });
}
