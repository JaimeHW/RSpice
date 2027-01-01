//! The pins of a part nothing is wired to, as a reader is told of them.
//!
//! A check finds each pin on its own, since each can be waived, wired or
//! marked on its own. That a part is not wired yet is one cause, though, and
//! is listed and counted as one.

use std::collections::HashMap;

use super::{
    DrcLocation, DrcRelated, DrcRelation, DrcResult, DrcSeverity, DrcSummary, DrcViolation,
    DrcViolationType,
};

/// How many pins a row names. The rest are counted.
const NAMED_PINS: usize = 8;

/// One row a check's findings are listed as.
#[derive(Debug, Clone, PartialEq)]
pub struct FindingRow {
    /// What the row states: a finding, or the open pins of one part joined.
    pub finding: DrcViolation,
    /// The places in the result of the findings it stands for.
    pub of: Vec<usize>,
}

impl DrcLocation {
    /// The object itself, whichever placed copy it is stated in.
    pub fn drawn(&self) -> &Self {
        match self {
            Self::InsideInstance { inner, .. } => inner.drawn(),
            drawn => drawn,
        }
    }
}

impl DrcViolation {
    /// The part, by its number, and the pin this says nothing is wired to,
    /// where that is what it says.
    pub fn open_pin(&self) -> Option<(u64, &str)> {
        let open = matches!(
            self.violation_type,
            DrcViolationType::UnconnectedPin
                | DrcViolationType::UndrivenInput
                | DrcViolationType::UnloadedOutput
        );
        match self.location.drawn() {
            DrcLocation::Terminal {
                component_id,
                pin_name,
                ..
            } if open => Some((*component_id, pin_name)),
            _ => None,
        }
    }

    /// What this says is not joined yet, as a pin of a part just placed is:
    /// the pin by its part's number and its name, or a bus tap by its number.
    pub fn open_end(&self) -> Option<(u64, Option<&str>)> {
        match self.location.drawn() {
            DrcLocation::BusTap { id }
                if self.violation_type == DrcViolationType::DanglingBusTap =>
            {
                Some((*id, None))
            }
            _ => self.open_pin().map(|(part, pin)| (part, Some(pin))),
        }
    }

    /// Every open pin the row states, its own first.
    pub fn open_pins(&self) -> Vec<&str> {
        let beside = self.related.iter().filter_map(|related| {
            match (&related.relation, related.location.drawn()) {
                (DrcRelation::OpenPin, DrcLocation::Terminal { pin_name, .. }) => {
                    Some(pin_name.as_str())
                }
                _ => None,
            }
        });
        let own = self.open_pin().map(|(_, pin)| pin);
        own.into_iter().chain(beside).collect()
    }

    /// What the finding is about, as the list names it: its place, or the
    /// part, where it states several open pins of one.
    pub fn subject(&self) -> String {
        if self.open_pins().len() > 1 {
            of_part(&self.location).display()
        } else {
            self.location.display()
        }
    }
}

/// The part a pin's place is on.
fn of_part(location: &DrcLocation) -> DrcLocation {
    match location {
        DrcLocation::Terminal {
            component_id,
            component_name,
            ..
        } => DrcLocation::Component {
            id: *component_id,
            name: match component_name.trim() {
                "" => format!("#{component_id}"),
                name => name.to_owned(),
            },
        },
        DrcLocation::InsideInstance { path, view, inner } => DrcLocation::InsideInstance {
            path: path.clone(),
            view: view.clone(),
            inner: Box::new(of_part(inner)),
        },
        other => other.clone(),
    }
}

impl DrcResult {
    /// The findings as they are listed: the open pins of one part are one
    /// row, and any other finding is its own. So is a waived one, whose
    /// waiver is taken away on its own.
    pub fn rows(&self) -> Vec<FindingRow> {
        let findings = self.violations();
        let row = |of: Vec<usize>| FindingRow {
            finding: match of.as_slice() {
                [own] => findings[*own].clone(),
                pins => joined(&pins.iter().map(|at| &findings[*at]).collect::<Vec<_>>()),
            },
            of,
        };
        self.listed_together().into_iter().map(row).collect()
    }

    /// How many of the listed findings count against the design, by their
    /// severity: a part that is not wired is one, as [`Self::rows`] lists it.
    pub fn summary(&self) -> DrcSummary {
        let findings = self.violations();
        let mut summary = DrcSummary {
            passed: self.passed(),
            ..DrcSummary::default()
        };
        for row in self.listed_together() {
            summary.total += 1;
            let counted = row.iter().map(|at| &findings[*at]);
            let worst = counted.filter(|finding| finding.counts());
            match worst.map(|finding| finding.severity).max() {
                Some(DrcSeverity::Critical) => summary.critical += 1,
                Some(DrcSeverity::Error) => summary.errors += 1,
                Some(DrcSeverity::Warning) => summary.warnings += 1,
                Some(DrcSeverity::Info) => summary.info += 1,
                Some(DrcSeverity::Off) | None => {}
            }
        }
        summary
    }

    /// The places of the findings each row stands for.
    fn listed_together(&self) -> Vec<Vec<usize>> {
        let mut rows = Vec::<Vec<usize>>::new();
        let mut of_part = HashMap::new();
        for (place, finding) in self.violations().iter().enumerate() {
            let part = (finding.open_pin().filter(|_| finding.counts()))
                .map(|(part, _)| (placed_at(&finding.location), part));
            let next = rows.len();
            match part.map(|part| *of_part.entry(part).or_insert(next)) {
                Some(row) if row < next => rows[row].push(place),
                _ => rows.push(vec![place]),
            }
        }
        rows
    }
}

/// The placed copy a finding is stated in, if it is not the drawing's own.
fn placed_at(location: &DrcLocation) -> Option<String> {
    match location {
        DrcLocation::InsideInstance { path, .. } => Some(path.to_string()),
        _ => None,
    }
}

/// The open pins of one part as one finding: at the worst of them, with the
/// others beside it.
fn joined(pins: &[&DrcViolation]) -> DrcViolation {
    let worst = (pins.iter()).fold(pins[0], |worst, pin| {
        if pin.severity > worst.severity {
            *pin
        } else {
            worst
        }
    });
    let part = match worst.location.drawn() {
        DrcLocation::Terminal {
            component_id,
            component_name,
            ..
        } if component_name.trim().is_empty() => format!("component #{component_id}"),
        DrcLocation::Terminal { component_name, .. } => component_name.clone(),
        _ => return worst.clone(),
    };
    let names = pins.iter().filter_map(|pin| pin.open_pin());
    let names = names.map(|(_, pin)| pin).collect::<Vec<_>>();
    let mut row = worst.clone();
    row.message = format!("Pins {} of {part} are not connected", listed(&names));
    if let Some(copies) = &row.copies {
        row.message = format!("{} ({copies})", row.message);
    }
    row.related = (pins.iter())
        .filter(|pin| pin.location != worst.location)
        .map(|pin| DrcRelated::new(pin.location.clone(), DrcRelation::OpenPin))
        .collect();
    row
}

/// "A, B and C", or the first few and how many more there are.
fn listed(names: &[&str]) -> String {
    let more = names.len().saturating_sub(NAMED_PINS);
    let (named, last) = if more > 0 {
        (&names[..NAMED_PINS], format!("{more} more"))
    } else {
        let (last, named) = names.split_last().expect("a row joins two pins or more");
        (named, (*last).to_owned())
    };
    format!("{} and {last}", named.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design_model::Point;

    fn open(part: u64, pin: &str, rule: DrcViolationType) -> DrcViolation {
        let at = DrcLocation::Terminal {
            component_id: part,
            component_name: format!("X{part}"),
            pin_name: pin.to_owned(),
            point: Point::origin(),
        };
        DrcViolation::new(0, rule, format!("X{part}.{pin} is open"), at)
    }

    /// The open pins of a part are one row at the worst of them, and count
    /// once. Another part's are another row, and a waived one stands alone.
    #[test]
    fn the_open_pins_of_one_part_are_one_row_and_count_once() {
        let mut result = DrcResult::new();
        result.add_violation(open(1, "OUT", DrcViolationType::UnloadedOutput));
        for pin in ["IN+", "IN-"] {
            result.add_violation(open(1, pin, DrcViolationType::UndrivenInput));
        }
        result.add_violation(open(2, "A", DrcViolationType::UnconnectedPin));
        let mut waived = open(2, "B", DrcViolationType::UnconnectedPin);
        waived.waiver = Some(super::super::DrcWaiver {
            rule: "DRC-UNCONNECTED-PIN".to_owned(),
            object: "B".to_owned(),
            reason: "spare".to_owned(),
            author: "a reviewer".to_owned(),
            waived_at_ms: 1,
        });
        result.add_violation(waived);

        let rows = result.rows();
        let stated = rows
            .iter()
            .map(|row| (row.finding.message.as_str(), row.of.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            stated,
            [
                (
                    "Pins OUT, IN+ and IN- of X1 are not connected",
                    vec![0, 1, 2]
                ),
                ("X2.A is open", vec![3]),
                ("X2.B is open", vec![4]),
            ]
        );
        assert_eq!(rows[0].finding.severity, DrcSeverity::Error);
        assert_eq!(rows[0].finding.open_pins(), ["IN+", "OUT", "IN-"]);
        assert_eq!(rows[0].finding.subject(), "Component X1");
        assert_eq!(
            rows[1].finding.subject(),
            rows[1].finding.location.display()
        );
        let summary = result.summary();
        assert_eq!((summary.errors, summary.warnings), (1, 1));
    }
}
