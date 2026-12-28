//! The names an analysis's settings give to things in the design.
//!
//! A form field that names a node, a source, a part or a loop probe is a
//! reference into the design, not free text: the run looks the name up and
//! fails when the design does not hold it, and a rename on the schematic has
//! to carry it. This is the one list of those fields, so the form, the check
//! before a run and a rename all walk the same ones.

use std::ops::Range;

use crate::analysis_draft::AnalysisDraft;
use crate::sp_draft::SpPortSource;

/// What a name in an analysis's settings refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DesignNameKind {
    /// A node, `out` or `x1.out` inside an instance.
    Net,
    /// A probe over nodes and parts: `V(out)`, `V(out,ref)` or `I(R1)`.
    Signal,
    /// An independent voltage or current source, by the element the deck
    /// writes.
    Source,
    /// A part, by the element the deck writes.
    Instance,
    /// A resistor, by the element the deck writes.
    Resistor,
    /// A loop probe standing in a feedback path, or any 0 V source.
    Probe,
    /// What a DC sweep steps: a source, a part's parameter (`R1:R`), a
    /// design variable or the temperature.
    Swept,
}

/// One field that names something in the design.
#[derive(Debug)]
pub struct DesignNameField<'a> {
    /// The field's label on the form, which a refusal names it by.
    pub label: &'static str,
    pub kind: DesignNameKind,
    /// Several names, read by [`listed_names`], as a list of tones or a
    /// differential pair takes them.
    pub list: bool,
    /// Whether the analysis, as its mode stands, reads the field. A field
    /// its mode leaves unread is carried by a rename but not checked.
    pub read: bool,
    pub value: &'a mut String,
}

impl DesignNameField<'_> {
    /// The field, read only when `read`.
    #[must_use]
    pub fn read_when(mut self, read: bool) -> Self {
        self.read = read;
        self
    }
}

/// One field that names something in the design, as a check reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignNameRead {
    pub label: &'static str,
    pub kind: DesignNameKind,
    pub list: bool,
    pub value: String,
}

/// Where each name of a list stands in `value`. The names stand between
/// commas, semicolons or line ends. A source that is given a tone is written
/// `V1=2`, and its name is what stands left of the equals sign.
#[must_use]
pub fn listed_names(value: &str) -> Vec<Range<usize>> {
    const SEPARATORS: [char; 3] = [',', ';', '\n'];
    let mut names = Vec::new();
    let mut at = 0;
    for entry in value.split_inclusive(SEPARATORS) {
        let held = entry.trim_end_matches(SEPARATORS);
        let name = held.rsplit_once('=').map_or(held, |(name, _)| name);
        let start = at + name.len() - name.trim_start().len();
        let end = start + name.trim().len();
        if start < end {
            names.push(start..end);
        }
        at += entry.len();
    }
    names
}

fn field<'a>(
    label: &'static str,
    kind: DesignNameKind,
    value: &'a mut String,
) -> DesignNameField<'a> {
    DesignNameField {
        label,
        kind,
        list: false,
        read: true,
        value,
    }
}

fn list<'a>(
    label: &'static str,
    kind: DesignNameKind,
    value: &'a mut String,
) -> DesignNameField<'a> {
    DesignNameField {
        label,
        kind,
        list: true,
        read: true,
        value,
    }
}

impl AnalysisDraft {
    /// Every field of this analysis that names something in the design, as
    /// its form labels it. A field the analysis's own mode leaves unread is
    /// still listed: a rename carries it, and a check reads only what is set.
    pub fn design_name_fields_mut(&mut self) -> Vec<DesignNameField<'_>> {
        use DesignNameKind::{Instance, Net, Probe, Resistor, Signal, Source, Swept};
        match self {
            Self::Noise(setup) => vec![
                // The output is a node or a comma-separated pair.
                list("Output", Net, &mut setup.output),
                field("Input source", Source, &mut setup.input),
            ],
            Self::TransferFunction(setup) => vec![
                field("Input source", Source, &mut setup.input_source),
                field("Output expression", Signal, &mut setup.output_expression),
            ],
            Self::DcSweep(setup) => vec![
                field("Source", Swept, &mut setup.source),
                field("Source 2", Swept, &mut setup.source2).read_when(setup.nested),
            ],
            Self::PoleZero(setup) => vec![
                field("Input +", Net, &mut setup.input_pos),
                field("Input \u{2212}", Net, &mut setup.input_neg),
                field("Output +", Net, &mut setup.output_pos),
                field("Output \u{2212}", Net, &mut setup.output_neg),
            ],
            Self::Sensitivity(setup) => vec![field("Output", Signal, &mut setup.output_expr)],
            Self::Pac(setup) | Self::Hbac(setup) => vec![
                field("Input source", Source, &mut setup.input_source),
                field("Output", Net, &mut setup.output_node),
                field("Output ref", Net, &mut setup.output_ref),
            ],
            Self::Pxf(setup) => vec![
                field("Output", Net, &mut setup.output_node),
                field("Output ref", Net, &mut setup.output_ref),
                field("Input source", Source, &mut setup.input_source),
            ],
            Self::Pnoise(setup) => {
                // Referred to the input, the noise names its source; timed
                // edge to edge, it names the reference signal's two nodes.
                let input = setup.noise_ref_idx == 1;
                let delay = setup.noise_ref_idx != 2 && setup.sampling.mode_idx == 3;
                vec![
                    field("Output", Net, &mut setup.output_node),
                    field("Output ref", Net, &mut setup.output_ref),
                    field("Input source", Source, &mut setup.input_source).read_when(input),
                    field("Reference signal", Net, &mut setup.sampling.reference_node)
                        .read_when(delay),
                    field("Reference return", Net, &mut setup.sampling.reference_ref)
                        .read_when(delay),
                ]
            }
            Self::Fourier(setup) => {
                let mut fields = vec![
                    field("Output", Net, &mut setup.output_node),
                    field("Output ref", Net, &mut setup.output_ref),
                ];
                fields.extend(
                    setup
                        .additional_outputs
                        .iter_mut()
                        .map(|output| field("Output", Signal, output)),
                );
                fields
            }
            Self::Hbnoise(setup) => vec![
                field("Output", Net, &mut setup.output_node),
                field("Output ref", Net, &mut setup.output_ref),
                field("Input source", Source, &mut setup.input_source),
                field("Source resistor", Resistor, &mut setup.source_resistor)
                    .read_when(setup.noise_figure),
            ],
            // Ports taken from the design's own are its components, and the
            // ones typed here are left unread, which the check asks of the
            // design.
            Self::SParameter(setup) => setup
                .ports
                .iter_mut()
                .flat_map(|port| {
                    [
                        field("Node +", Net, &mut port.node_pos),
                        field("Node \u{2212}", Net, &mut port.node_neg)
                            .read_when(port.differential),
                    ]
                })
                .collect(),
            Self::Hbsp(setup) | Self::Psp(setup) => setup
                .ports
                .iter_mut()
                .flat_map(|port| {
                    [
                        field("Node +", Net, &mut port.node_pos),
                        field("Node \u{2212}", Net, &mut port.node_neg),
                    ]
                })
                .collect(),
            Self::HarmonicBalance(setup) => std::iter::once(&mut setup.fundamental_source)
                .chain(
                    setup
                        .additional_tones
                        .iter_mut()
                        .map(|tone| &mut tone.source),
                )
                .map(|source| field("Source", Source, source))
                .collect(),
            Self::Pss(setup) => vec![
                list("Tones", Source, &mut setup.tone_sources),
                field("Oscillator node", Net, &mut setup.osc_node).read_when(setup.osc_mode),
            ],
            Self::Envelope(setup) => vec![
                list("Modulation sources", Source, &mut setup.modulation_sources),
                list(
                    "AC-only source tones",
                    Source,
                    &mut setup.multirate.source_tones,
                )
                .read_when(setup.multirate_enabled),
            ],
            Self::DcMismatch(setup) => {
                vec![field(
                    "Output expression",
                    Signal,
                    &mut setup.output_expression,
                )]
            }
            Self::AcMismatch(setup) => {
                vec![field(
                    "Output expression",
                    Signal,
                    &mut setup.output_expression,
                )]
            }
            // A placed probe the drawing lost is refused by the stability
            // analyses' own check; a name typed by hand is the engine's to
            // refuse. A rename still carries either.
            Self::Stb(setup) | Self::Hbstb(setup) | Self::Pstb(setup) => {
                vec![field("Probe", Probe, &mut setup.probe_source).read_when(false)]
            }
            Self::Qpac(setup) => vec![
                field("Input source", Source, &mut setup.input_source),
                field("Output", Net, &mut setup.output_node),
                field("Output ref", Net, &mut setup.output_ref),
            ],
            Self::Qpnoise(setup) => {
                let current = setup.current_output;
                let mut fields = vec![
                    field("Output", Net, &mut setup.output_node).read_when(!current),
                    field("Reference node", Net, &mut setup.output_ref).read_when(!current),
                    field("Current branch", Instance, &mut setup.output_branch).read_when(current),
                    field("Input source", Source, &mut setup.input_source)
                        .read_when(setup.input_referral),
                    field(
                        "Series source resistor",
                        Resistor,
                        &mut setup.source_resistor,
                    )
                    .read_when(setup.noise_figure),
                ];
                for output in &mut setup.additional_outputs {
                    let current = output.current;
                    fields.extend([
                        field("Output", Net, &mut output.node).read_when(!current),
                        field("Reference node", Net, &mut output.reference).read_when(!current),
                        field("Current branch", Instance, &mut output.branch).read_when(current),
                    ]);
                }
                fields
            }
            Self::Qpxf(setup) => {
                let current = setup.current_output;
                use crate::quasi_periodic_draft::QpxfSourceSelection;
                let single = matches!(setup.source_selection, QpxfSourceSelection::Single);
                let named = matches!(setup.source_selection, QpxfSourceSelection::Named);
                vec![
                    field("Input source", Source, &mut setup.input_source).read_when(single),
                    list("Selected sources", Source, &mut setup.input_sources).read_when(named),
                    field("Current branch", Instance, &mut setup.output_branch).read_when(current),
                    field("Output", Net, &mut setup.output_node).read_when(!current),
                    field("Reference node", Net, &mut setup.output_ref).read_when(!current),
                ]
            }
            Self::Fft(setup) => vec![field("Output", Signal, &mut setup.output)],
            Self::Qpss(setup) => {
                let autonomous = setup.autonomous;
                vec![
                    list("AC-only source tones", Source, &mut setup.source_tones),
                    field("Oscillator node", Net, &mut setup.oscillator_node).read_when(autonomous),
                ]
            }
            // A steady-state stop clocked by a switching node names it, and
            // each WAV channel is a probe over nodes and parts.
            Self::Transient(setup) => {
                let enabled = setup.steady.enabled;
                let mut fields =
                    vec![field("Switching node", Net, &mut setup.steady.node).read_when(enabled)];
                fields.extend(
                    setup
                        .wave_files
                        .iter_mut()
                        .flat_map(|file| file.signals.iter_mut())
                        .map(|signal| field("WAV signal", Signal, signal)),
                );
                fields
            }
            Self::OperatingPoint(_)
            | Self::Ac(_)
            | Self::Qpsp(_)
            | Self::Disto(_)
            | Self::AcData(_) => Vec::new(),
        }
    }

    /// The fields of [`Self::design_name_fields_mut`] the analysis's mode
    /// reads and that hold a name, as a check reads them, in a design that
    /// places `placed_ports` RF ports: an S-parameter analysis takes those
    /// before the ones typed for it, unless it is told otherwise.
    #[must_use]
    pub fn read_design_names(&self, placed_ports: usize) -> Vec<DesignNameRead> {
        if let Self::SParameter(setup) = self
            && setup.port_source(placed_ports) == SpPortSource::Placed
        {
            return Vec::new();
        }
        let mut copy = self.clone();
        copy.design_name_fields_mut()
            .into_iter()
            .filter(|field| field.read && !field.value.trim().is_empty())
            .map(|field| DesignNameRead {
                label: field.label,
                kind: field.kind,
                list: field.list,
                value: field.value.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis_kind::AnalysisKind;

    #[test]
    fn a_noise_analysis_names_its_output_nodes_and_its_input_source() {
        let mut draft = AnalysisDraft::for_kind(AnalysisKind::Noise);
        if let AnalysisDraft::Noise(setup) = &mut draft {
            setup.output = "out, x1.ref".to_owned();
            setup.input = "VIN".to_owned();
        }
        let fields = draft.design_name_fields_mut();
        assert!(fields[0].list);
        assert_eq!(listed(fields[0].value), ["out", "x1.ref"]);
        assert_eq!(fields[1].kind, DesignNameKind::Source);
        assert_eq!(fields[1].value, "VIN");
    }

    fn listed(value: &str) -> Vec<&str> {
        listed_names(value)
            .into_iter()
            .map(|name| &value[name])
            .collect()
    }

    #[test]
    fn a_list_names_each_source_without_the_tone_it_is_given() {
        assert_eq!(listed("V1=1, VLO = 2;\n I3=1,"), ["V1", "VLO", "I3"]);
        assert_eq!(listed(" out , x1.ref"), ["out", "x1.ref"]);
        assert!(listed(" , ").is_empty());
    }

    /// Every text of an analysis that by its own name holds a net, a part or
    /// a source is in the list, so that a rename carries it and a run checks
    /// it.
    #[test]
    fn every_setting_that_names_something_in_the_design_is_listed() {
        fn mark(value: &mut serde_json::Value, key: &str, marked: &mut Vec<(String, String)>) {
            const NAMING: [&str; 13] = [
                "node",
                "_pos",
                "_neg",
                "_ref",
                "source",
                "source2",
                "sources",
                "branch",
                "resistor",
                "output",
                "output_expr",
                "expression",
                "source_tones",
            ];
            match value {
                serde_json::Value::Object(held) => {
                    for (key, value) in held {
                        mark(value, key, marked);
                    }
                }
                serde_json::Value::Array(held) => {
                    for value in held {
                        mark(value, key, marked);
                    }
                }
                serde_json::Value::String(text) if NAMING.iter().any(|end| key.ends_with(end)) => {
                    *text = format!("mark{}", marked.len());
                    marked.push((key.to_owned(), text.clone()));
                }
                _ => {}
            }
        }
        let mut checked = 0;
        for kind in AnalysisKind::ALL {
            let mut value = serde_json::to_value(AnalysisDraft::for_kind(kind)).expect("a draft");
            let mut marked = Vec::new();
            mark(&mut value, "", &mut marked);
            let mut draft: AnalysisDraft = serde_json::from_value(value)
                .unwrap_or_else(|error| panic!("{kind:?}: {error} in {marked:?}"));
            let listed = draft
                .design_name_fields_mut()
                .into_iter()
                .map(|field| field.value.clone())
                .collect::<Vec<_>>();
            for (key, text) in marked {
                checked += 1;
                assert!(listed.contains(&text), "{kind:?} leaves out {key}");
            }
        }
        assert!(checked > 40, "{checked} settings");
    }
}
