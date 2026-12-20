//! Describe the same sections and event histories used by compare, without
//! projecting a digital edge onto a floating-point waveform grid.
use super::super::vcd_io;
use super::*;
use serde_json::Value;
use waveform_io::{ImportedResult, ResultSnapshot};

pub(super) fn inspect(
    path: &Path,
    section: Option<&str>,
    limits: ResourceLimits,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    let format = waveform_io::detect_format(path);
    if format != InputFormat::Json {
        waveform_io::validate_section_selector(path, format, section)?;
    }
    let mut remeasurable = false;
    let (sections, excluded) = match format {
        InputFormat::Rsr => {
            let inspected = store_input::inspect_reader(path, limits)?;
            remeasurable = inspected.notes.is_empty();
            (vec![transient(path, inspected)?], Vec::new())
        }
        InputFormat::Vcd => (vec![events(path, limits)?], Vec::new()),
        _ => {
            let source = ResultSnapshot::read(path, limits)?;
            if format == InputFormat::Json
                && let Ok(text) = std::str::from_utf8(source.bytes())
            {
                let kind = waveform_io::json_kind(path, text)?;
                if kind == waveform_io::JsonKind::Study {
                    let (sections, excluded) = study(path, text, section, limits)?;
                    return display(path, sections, excluded, false, json, quiet);
                }
                waveform_io::validate_section_selector(path, format, section)?;
                if kind == waveform_io::JsonKind::FftSubset {
                    let sections =
                        crate::commands::run::FftBundle::inspect_subset(path, text, limits)?;
                    return display(path, sections, Vec::new(), false, json, quiet);
                }
            }
            let imported = source.load(section)?;
            let mut sections = Vec::new();
            for (name, result) in imported.included {
                match result {
                    ImportedResult::Table(t) => sections.push(table(&name, t)),
                    ImportedResult::Fft(bundle) => {
                        let meta = bundle.comparison_metadata()?;
                        for (i, spectrum) in bundle.spectra().iter().enumerate() {
                            let entry = &meta["results"][i];
                            let bins = &spectrum.bins;
                            sections.push(json!({
                                "name":entry["analysis_id"],"analysis":"fft","fidelity":if bins.is_empty() {"unavailable"}else{"full_transform"},
                                "rows":bins.len(),"axis":{"name":"frequency","unit":"Hz",
                                    "range":bins.first().zip(bins.last()).map(|(a,b)|[a.frequency,b.frequency])},
                                "signals":[entry["signal"]],"status":entry["status"],
                                "sampling":entry["sampling"],"transform":entry["transform"]
                            }));
                        }
                    }
                }
            }
            (sections, imported.excluded)
        }
    };
    display(path, sections, excluded, remeasurable, json, quiet)
}

fn study(
    path: &Path,
    text: &str,
    section: Option<&str>,
    limits: ResourceLimits,
) -> Result<(Vec<Value>, Vec<String>), CliError> {
    let tasks = waveform_io::study::read(path, text, limits)?;
    let selected = section
        .map(|id| waveform_io::study::select(path, &tasks, Some(id)))
        .transpose()?;
    let mut sections = Vec::new();
    let mut excluded = Vec::new();
    for (index, task) in tasks.into_iter().enumerate() {
        if selected.is_some_and(|only| index != only) {
            excluded.push(task.id);
            continue;
        }
        let mut details = match task.table(path, limits)? {
            Some(sampled) => table(&task.id, sampled),
            None => json!({
                "name":task.id,"analysis":task.analysis.analysis_type.spice_command(),
                "fidelity": if task.status=="skipped" {"unavailable"} else {"native_only"},
                "signals":[],"rows":0
            }),
        };
        details["status"] = json!(task.status);
        details["reason"] = json!(task.reason);
        details["instance_id"] = json!(task.instance_id);
        sections.push(details);
    }
    Ok((sections, excluded))
}

fn display(
    path: &Path,
    sections: Vec<Value>,
    excluded: Vec<String>,
    remeasurable: bool,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    if json {
        crate::console::json(
            &crate::observability::envelope(
                "rspice.results.inspect",
                json!({
                    "input":path, "remeasurable":remeasurable, "sections":sections, "excluded_sections":excluded
                }),
            ),
            true,
        )?;
    } else if !quiet {
        for s in sections {
            let axis = &s["axis"];
            if let Some(id) = s["instance_id"].as_str() {
                crate::console::line(format_args!(
                    "Task {} [{id}]  {}  {}",
                    s["name"].as_str().unwrap_or_default(),
                    s["status"].as_str().unwrap_or_default(),
                    s["reason"].as_str().unwrap_or_default()
                ))?;
            }
            crate::console::line(format_args!(
                "{} {} ({})   {} {} {}",
                s["analysis"].as_str().unwrap_or_default(),
                s["name"].as_str().unwrap_or_default(),
                s["fidelity"].as_str().unwrap_or_default(),
                axis["name"].as_str().unwrap_or_default(),
                axis["range"],
                axis["unit"].as_str().unwrap_or_default()
            ))?;
            for note in s["notes"].as_array().into_iter().flatten() {
                crate::console::line(format_args!(
                    "  Store {}",
                    note.as_str().unwrap_or_default()
                ))?;
            }
            for signal in s["signals"].as_array().into_iter().flatten() {
                crate::console::line(format_args!(
                    "  {}   {} {}",
                    signal["name"].as_str().unwrap_or_default(),
                    signal["kind"]
                        .as_str()
                        .or(signal["physical_type"].as_str())
                        .unwrap_or_default(),
                    signal["unit"].as_str().unwrap_or_default()
                ))?;
            }
        }
    }
    Ok(())
}

fn table(name: &str, t: ExportTable) -> Value {
    let signals = t
        .columns
        .into_iter()
        .map(|c| {
            let (kind, missing) = match c.data {
                ColumnData::Real(_) => ("real", 0),
                ColumnData::Complex { .. } => ("complex", 0),
                ColumnData::NullableReal(v) => ("real", v.iter().filter(|v| v.is_none()).count()),
                ColumnData::NullableComplex(v) => {
                    ("complex", v.iter().filter(|v| v.is_none()).count())
                }
            };
            json!({"name":c.name,"kind":kind,"physical_type":c.var_type,"missing":missing,
            "unit":c.unit.as_deref().or_else(||type_unit(&c.var_type))})
        })
        .collect::<Vec<_>>();
    let range = t
        .scale
        .iter()
        .copied()
        .fold([f64::INFINITY, f64::NEG_INFINITY], |[lo, hi], v| {
            [lo.min(v), hi.max(v)]
        });
    json!({"name":name,"analysis":t.analysis,"fidelity":"sampled_table","rows":t.scale.len(),
        "axis":{"name":t.scale_name,"unit":t.scale_unit.as_deref().or_else(||type_unit(&t.scale_type)),
            "range":range,"logarithmic":t.logarithmic},"signals":signals})
}

fn transient(path: &Path, inspected: store_input::CheckedReader) -> Result<Value, CliError> {
    use rspice_results_store::{RunStatus, SegmentState};
    let store_input::CheckedReader { reader, notes, .. } = inspected;
    let integrity = match reader.state() {
        SegmentState::Recovered => "recovered",
        SegmentState::Complete {
            status: RunStatus::Stopped(_),
            ..
        } => "stopped",
        _ if !notes.is_empty() => "unverified",
        _ => "verified",
    };
    let schema = reader.schema();
    let mut signals = Vec::with_capacity(schema.signals.len());
    for (index, s) in schema.signals.iter().enumerate() {
        let name = match s.quantity.as_str() {
            "voltage" => format!("V({})", s.name),
            "current" | "instance_current" => format!("I({})", s.name),
            "digital" => format!("D({})", s.name),
            "real_event" => format!("E({})", s.name),
            _ => s.name.clone(),
        };
        let changes = if s.kind.is_event() {
            Some(
                reader
                    .event_count(index)
                    .map_err(|e| store_input::read_error(path, e))?,
            )
        } else {
            None
        };
        signals.push(
            json!({"name":name,"kind":format!("{:?}",s.kind).to_ascii_lowercase(),
            "physical_type":s.quantity,"path":s.path,"unit":s.unit,"changes":changes}),
        );
    }
    Ok(
        json!({"name":reader.run_meta().analysis,"analysis":"transient","integrity":integrity,"notes":notes,
        "fidelity":if notes.is_empty() {"accepted_rows"} else {"unverified_rows"},
        "rows":reader.rows(),"axis":{"name":schema.x.name,"unit":schema.x.unit,"range":reader.x_range()},
        "signals":signals}),
    )
}

fn events(path: &Path, limits: ResourceLimits) -> Result<Value, CliError> {
    let document = vcd_io::parse_vcd(path, limits)?;
    let mut range: Option<[u64; 2]> = None;
    let signals = document
        .signals
        .iter()
        .map(|signal| {
            let names = signal
                .variables
                .iter()
                .map(|v| v.scoped_name())
                .collect::<Vec<_>>();
            let ticks = signal
                .changes
                .first()
                .zip(signal.changes.last())
                .map(|(first, last)| [first.tick, last.tick]);
            if let Some([a, b]) = ticks {
                let [lo, hi] = range.unwrap_or([a, b]);
                range = Some([lo.min(a), hi.max(b)]);
            }
            json!({"name":names.first(),"aliases":names.iter().skip(1).collect::<Vec<_>>(),
            "kind":format!("{:?}",signal.kind).to_ascii_lowercase(),"width":signal.width,
            "changes":signal.changes.len(),"ticks":ticks})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"name":"VCD","analysis":"events","fidelity":"native_events",
        "axis":{"name":"tick","range":range,"unit":document.timescale.to_string(),
            "femtoseconds_per_tick":document.timescale.femtoseconds()},"signals":signals}),
    )
}
