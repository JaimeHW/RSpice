//! The operating point: a table of the parts, and the voltages on the
//! schematic.

use std::collections::{BTreeMap, HashMap, HashSet};

use rspice_app_state::state::AnalysisResult;
use rspice_publication::format::{Cell, InfoRow, OnCircuit, Row, TableColumn};
use rspice_results::number_format::{fmt_column_reading, fmt_si_significant};
use rspice_results::operating_point::OperatingPointValue;
use rspice_results::operating_point::report::device_param_unit;
use rspice_schematic_editor::view::cross_probe::wrapped_signal_name;
use rspice_schematic_editor::view::scene::badge_quantity;

use super::tables::{number, numbers, table as write_table, text_or_nothing, words};
use super::{Drawn, Spelling, Writer, list, row};
use crate::BuildError;
use crate::badges::{Notes, Sheets};
use crate::circuit::Part;

/// What the run gives one part.
#[derive(Default)]
struct Reading {
    voltage: Option<f64>,
    current: Option<f64>,
    power: Option<f64>,
}

/// The names that a part's own voltage and current have in the reports, the
/// one that says most about it first.
const VOLTAGES: [&str; 5] = ["v", "vds", "vce", "vd", "out"];
const CURRENTS: [&str; 5] = ["i", "id", "ic", "idiode", "iout"];

pub(super) fn table(
    analysis: &AnalysisResult,
    spelling: &Spelling,
    sheets: &Sheets<'_>,
    out: &mut Writer<'_>,
) -> Result<Drawn, BuildError> {
    let solved = analysis
        .dc_op
        .as_ref()
        .ok_or_else(|| BuildError::nothing("The analysis kept no operating point."))?;
    let circuit = out.circuit;

    // Voltages by the net's full name.
    let mut on_nets = BTreeMap::<String, f64>::new();
    let mut node_rows = Vec::<InfoRow>::new();
    for voltage in &solved.node_voltages {
        let engine = wrapped_signal_name(&voltage.name, 'V').unwrap_or(&voltage.name);
        let net = circuit.net(engine).unwrap_or_default().to_owned();
        node_rows.push(InfoRow {
            net: net.clone(),
            ..row(
                if net.is_empty() { engine } else { &net },
                fmt_si_significant(voltage.value, &voltage.unit, spelling.digits),
            )
        });
        if !net.is_empty() && voltage.value.is_finite() {
            on_nets.insert(net, voltage.value);
        }
    }

    // What the run says of each part, by the name the simulator has for it.
    let mut names = Vec::<String>::new();
    let mut readings = HashMap::<String, Reading>::new();
    let mut of = |engine: &str| -> String {
        let key = engine.to_ascii_lowercase();
        if !readings.contains_key(&key) {
            names.push(engine.to_owned());
            readings.insert(key.clone(), Reading::default());
        }
        key
    };
    let named = |values: &'_ [OperatingPointValue], prefixes: &[char]| -> Vec<(String, f64)> {
        values
            .iter()
            .filter_map(|value| {
                let engine = prefixes
                    .iter()
                    .find_map(|prefix| wrapped_signal_name(&value.name, *prefix))?;
                Some((engine.to_owned(), value.value))
            })
            .collect()
    };
    let currents: Vec<_> = named(&solved.branch_currents, &['I'])
        .into_iter()
        .map(|(engine, value)| (of(&engine), value))
        .collect();
    let powers: Vec<_> = named(&solved.power_dissipation, &['P', 'W'])
        .into_iter()
        .map(|(engine, value)| (of(&engine), value))
        .collect();
    let devices: Vec<_> = analysis
        .device_op
        .iter()
        .flat_map(|report| &report.entries)
        .map(|entry| (of(&entry.name), entry))
        .collect();
    for (key, entry) in &devices {
        let reading = readings.entry(key.clone()).or_default();
        let first = |names: &[&str]| {
            names.iter().find_map(|name| {
                let (_, value) = entry.params.iter().find(|(param, _)| param == name)?;
                Some(*value)
            })
        };
        reading.voltage = first(&VOLTAGES);
        reading.current = first(&CURRENTS);
        reading.power = first(&["power"]);
    }
    for (key, value) in currents {
        readings.entry(key).or_default().current = Some(value);
    }
    for (key, value) in powers {
        readings.entry(key).or_default().power = Some(value);
    }

    // A part with two pins has the voltage between its nets.
    let across = |part: &Part| match part.nets.as_slice() {
        [from, to] => {
            let at = |net: &String| match net.as_str() {
                "0" => Some(0.0),
                net => on_nets.get(net).copied(),
            };
            Some(at(from)? - at(to)?)
        }
        _ => None,
    };
    // In the order of the sheets; what is not on a sheet comes last.
    let mut entries: Vec<(usize, &str, Reading)> = names
        .iter()
        .map(|engine| {
            let place = circuit.part_index(engine).unwrap_or(usize::MAX);
            let reading = readings.remove(&engine.to_ascii_lowercase());
            (place, engine.as_str(), reading.unwrap_or_default())
        })
        .collect();
    let said: HashSet<usize> = entries.iter().map(|(place, ..)| *place).collect();
    let silent = (circuit.parts().iter().enumerate())
        .filter(|(place, part)| !said.contains(place) && across(part).is_some());
    entries.extend(silent.map(|(place, part)| (place, part.name.as_str(), Reading::default())));
    entries.sort_by_key(|(place, ..)| *place);
    let on_sheets = entries.iter().any(|(place, ..)| *place != usize::MAX);
    let mut columns = vec![words("Part")];
    if on_sheets {
        columns.push(words("Value"));
        columns.push(TableColumn {
            optional: true,
            ..words("Connected to")
        });
    }
    columns.extend([
        numbers("Voltage", "V"),
        numbers("Current", "A"),
        numbers("Power", "W"),
    ]);
    let rows = entries.iter().map(|(place, engine, reading)| {
        let part = circuit.parts().get(*place);
        let across = part.and_then(across);
        let mut cells = vec![Cell::Text(
            part.map_or(*engine, |part| &part.name).to_owned(),
        )];
        if on_sheets {
            cells.push(part.map_or(Cell::None(()), |part| text_or_nothing(&part.value)));
            cells.push(part.map_or(Cell::None(()), |part| {
                text_or_nothing(&part.nets.join(", "))
            }));
        }
        for value in [reading.voltage.or(across), reading.current, reading.power] {
            cells.push(value.map_or(Cell::None(()), number));
        }
        Row {
            part: part.map(|part| part.name.clone()).unwrap_or_default(),
            cells,
        }
    });
    let rows: Vec<Row> = rows.collect();
    if rows.is_empty() && node_rows.is_empty() {
        return Err(BuildError::nothing("The analysis kept no operating point."));
    }
    let mut drawn = write_table("", columns, rows, out)?;

    for (_, entry) in &devices {
        if entry.params.is_empty() && entry.region.is_none() {
            continue;
        }
        let part = circuit.part(&entry.name);
        let name = part.map_or(entry.name.as_str(), |part| &part.name);
        let region = entry.region.map(|region| row("Region", region));
        let values = entry.params.iter().map(|(name, value)| {
            let unit = device_param_unit(entry.device_kind, name);
            row(*name, fmt_column_reading(*value, unit, spelling.digits))
        });
        let mut values = list(name, region.into_iter().chain(values).collect());
        values.about = part.map(|part| part.value.clone()).unwrap_or_default();
        for row in &mut values.rows {
            row.part = part.map(|part| part.name.clone()).unwrap_or_default();
        }
        drawn.lists.push(values);
    }
    drawn.lists.push(list("Voltages", node_rows));

    let texts: BTreeMap<String, String> = on_nets
        .iter()
        .map(|(net, value)| (net.clone(), badge_quantity(*value, "V")))
        .collect();
    drawn.on_circuit = OnCircuit {
        notes: sheets.write(&Notes {
            nets: texts.clone().into_iter().collect(),
            parts: HashMap::new(),
        }),
        nets: texts,
        ..OnCircuit::default()
    };
    Ok(drawn)
}
