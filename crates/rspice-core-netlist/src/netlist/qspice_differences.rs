//! Where RSpice's results part from QSPICE's by choice.
//!
//! Two constructs mean different things to LTspice and QSPICE, and RSpice
//! gives them LTspice's meaning in every deck: a circuit's results do not
//! depend on the program its deck names. A deck that says it was written for
//! QSPICE earns one note for each it uses.

use std::collections::{BTreeMap, BTreeSet};

use super::source_defaults::{authored_elements, note_at};
use super::{
    ElementKind, ElementProvenance, GeneratedPassiveHelperRole as Role, InstanceBodies, Netlist,
    ParseDiagnostic, SourceSimulator,
};

/// The notes a parsed deck earns, none unless it was written for QSPICE.
pub(super) fn notes(netlist: &Netlist) -> Vec<ParseDiagnostic> {
    if netlist.options.source_simulator != Some(SourceSimulator::Qspice) {
        return Vec::new();
    }
    let mut limited = Vec::new();
    let mut series = BTreeSet::new();
    let mut parallel = BTreeMap::new();
    let bodies = InstanceBodies::new(netlist);
    let read = authored_elements(netlist)
        .filter(|(scope, _)| scope.is_none_or(|scope| bodies.reads(scope)));
    for (scope, element) in read {
        if expression(&element.kind).is_some_and(calls_a_soft_limit) {
            limited.push((scope, element.name.as_str()));
        }
        if let ElementProvenance::GeneratedPassiveHelper { owner, role } = &element.provenance
            && owner.starts_with(['C', 'c'])
        {
            let owner = (scope, owner.as_str());
            match role {
                Role::SeriesResistance | Role::SeriesInductance => {
                    series.insert(owner);
                }
                Role::ParallelResistance | Role::ParallelCapacitance => {
                    parallel.entry(owner).or_insert(());
                }
            }
        }
    }
    let capacitors = parallel
        .into_keys()
        .filter(|owner| series.contains(owner))
        .collect::<Vec<_>>();
    let note = |users: &[(Option<&str>, &str)], law: &str| {
        let &(scope, first) = users.first()?;
        let others = match users.len() - 1 {
            0 => String::new(),
            1 => " and 1 other element".to_owned(),
            count => format!(" and {count} other elements"),
        };
        Some(note_at(
            netlist,
            scope,
            first,
            "qspice-difference",
            format!("{first}{others}: {law}"),
        ))
    };
    [
        note(
            &limited,
            "uplim and dnlim approach their limit exponentially, as in LTspice. QSPICE approaches \
             it more slowly, so its results differ near the limit.",
        ),
        note(
            &capacitors,
            "Rpar and Cpar connect across the whole capacitor, outside Rser and Lser, as in \
             LTspice. QSPICE connects them inside.",
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn expression(kind: &ElementKind) -> Option<&str> {
    match kind {
        ElementKind::BehavioralVoltage { expression, .. }
        | ElementKind::BehavioralCurrent { expression, .. } => Some(expression),
        ElementKind::Resistor { value_expr, .. } | ElementKind::Capacitor { value_expr, .. } => {
            value_expr.as_deref()
        }
        _ => None,
    }
}

fn calls_a_soft_limit(expression: &str) -> bool {
    super::parser::called_names(expression)
        .any(|name| name.eq_ignore_ascii_case("uplim") || name.eq_ignore_ascii_case("dnlim"))
}

#[cfg(test)]
mod tests {
    use crate::netlist::{DiagnosticSeverity, Netlist};

    fn notes(source: &str) -> Vec<(usize, String)> {
        Netlist::parse(&format!(
            "* two constructs QSPICE reads otherwise
B1 a 0 V=1+uplim (V(b),1,0.1)
B2 b 0 I=DNLIM(V(a),0,0.1)
C1 a 0 1u Rser=1 Rpar=1k
C2 b 0 1u Rpar=1k
L1 a b 1m Rser=1 Rpar=1k
{source}
.end
"
        ))
        .expect("the deck parses")
        .diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.code == "qspice-difference")
        .map(|diagnostic| {
            assert_eq!(diagnostic.severity, DiagnosticSeverity::Note);
            (diagnostic.line, diagnostic.message)
        })
        .collect()
    }

    #[test]
    fn a_deck_written_for_qspice_is_told_what_differs_once_for_each_cause() {
        let told = notes(".options rspice_source=qspice");
        assert_eq!(told.len(), 2, "{told:?}");
        assert_eq!(told[0].0, 2);
        assert!(told[0].1.starts_with("B1 and 1 other element: uplim"));
        assert_eq!(told[1].0, 4);
        assert!(told[1].1.starts_with("C1: Rpar and Cpar"));
        assert!(notes(".options rspice_source=ltspice").is_empty());
        assert!(notes("").is_empty());
    }
}
