use std::sync::Arc;

use super::*;
use crate::output_contract::selection::OccurrenceDevice;
use rspice_design::connectivity::summary::{DesignNet, NetTerminal};
use rspice_simulation_contract::output_policy::OutputSelectionMode;
use rspice_simulation_contract::save_blocks::{SaveBlockKeep, SaveBlockTarget};
use rspice_vocabulary::hierarchy_path::InstancePath;

fn net(name: &str, class: NetClass, domain: NetDomain, pins: &[(&str, &str)]) -> DesignNet {
    DesignNet {
        name: name.to_owned(),
        authored_name: true,
        other_names: Vec::new(),
        class,
        terminals: pins
            .iter()
            .map(|(reference, pin)| NetTerminal {
                component_id: 0,
                reference: (*reference).to_owned(),
                pin: (*pin).to_owned(),
            })
            .collect(),
        port: None,
        wire_ids: Vec::new(),
        domain,
    }
}

/// An amplifier stage: a source, a resistor, a four-lead transistor, a
/// logic net and a block below it.
fn stage(path: InstancePath, cell: &str) -> OccurrenceNets {
    let electrical = NetDomain::Electrical;
    OccurrenceNets::new(
        path,
        cell,
        Arc::new(vec![
            net(
                "0",
                NetClass::Ground,
                electrical,
                &[("V1", "-"), ("M1", "s"), ("M1", "b")],
            ),
            net(
                "in",
                NetClass::Signal,
                electrical,
                &[("V1", "+"), ("R1", "1"), ("M1", "g")],
            ),
            net(
                "out",
                NetClass::Signal,
                electrical,
                &[("R1", "2"), ("M1", "d"), ("X1", "a")],
            ),
            net("en", NetClass::Signal, NetDomain::Logic, &[("X1", "en")]),
        ]),
        Arc::new(vec![
            OccurrenceDevice {
                drawn: "V1".to_owned(),
                written: "V1".to_owned(),
            },
            OccurrenceDevice {
                drawn: "R1".to_owned(),
                written: "R1".to_owned(),
            },
        ]),
    )
}

fn design() -> Vec<OccurrenceNets> {
    let path = |text: &str| InstancePath::parse(text).expect("a path");
    vec![
        stage(InstancePath::root(), "top"),
        stage(path("/X1"), "stage"),
        stage(path("/X1/X1"), "stage"),
    ]
}

#[test]
fn a_block_counts_each_signal_its_drawing_holds() {
    let count = BlockCount::of(&design()[0]);
    assert_eq!(
        count,
        BlockCount {
            voltages: 2,
            events: 1,
            sources: 1,
            two_terminal: 1,
            leads: 4,
            parts: 3,
        },
        "ground and the block's own subcircuit are not counted"
    );
    let policy = SimulationSavePolicy::default();
    assert_eq!(count.kept(&policy), 2 + 2 + 1);
    let every_terminal = SimulationSavePolicy {
        currents: SavedCurrents::AllTerminals,
        power: true,
        digital_events: false,
        ..policy
    };
    assert_eq!(count.kept(&every_terminal), 2 + 6 + 3);
}

#[test]
fn a_rule_takes_its_block_out_of_the_count_and_the_column_counts_everything_inside() {
    let occurrences = design();
    let census = SaveCensus::new(&occurrences);
    let policy = SimulationSavePolicy::default();
    let one = BlockCount::of(&occurrences[0]).kept(&policy);
    assert_eq!(census.kept_signals(&policy, &[], &occurrences), 3 * one);
    assert_eq!(
        census.inside(1).map(|count| count.kept(&policy)),
        Some(2 * one)
    );
    let skip_inner = [SaveBlockRule {
        target: SaveBlockTarget::Instance(InstancePath::parse("/X1/X1").expect("a path")),
        keep: SaveBlockKeep::Skip,
    }];
    assert_eq!(
        census.kept_signals(&policy, &skip_inner, &occurrences),
        2 * one + 1,
        "a skipped block's event-driven net is recorded still"
    );
    let mut selected = SimulationSavePolicy {
        output_selection_mode: OutputSelectionMode::ExplicitOnly,
        ..policy
    };
    assert_eq!(
        census.kept_signals(&selected, &[], &occurrences),
        3,
        "Selected only keeps each block's event-driven net"
    );
    selected.digital_events = false;
    assert_eq!(census.kept_signals(&selected, &[], &occurrences), 0);
}

#[test]
fn bytes_are_the_signals_over_each_analysis_points_beside_its_axis() {
    assert_eq!(kept_bytes(10, 8, [100, 1]), 100 * (80 + 8) + (80 + 8));
    assert_eq!(
        kept_bytes(10, 4, [100]),
        100 * (40 + 8),
        "single precision halves the values, not the axis"
    );
}
