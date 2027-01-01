//! What a graph shows: the names of its signals for the list, and the stored
//! signals it is drawn from, which are all that the project file keeps.

use std::collections::{HashMap, HashSet};

use rspice_app_state::state::{AnalysisResult, AnalysisResultPayload, SimulationRun};
use rspice_formats::project_results::KeptResult;
use rspice_results::calculator::datasets::RunDatasets;
use rspice_results::calculator::retained::find_waveform;
use rspice_results::calculator::typed_parser::try_parse;
use rspice_results::counterpart::counterpart;
use rspice_results::dc_sweep::DcSweepEvidence;
use rspice_results::deck_text::DeckText;
use rspice_results::executed_deck::{ExecutedDeck, ExecutedDeckArchive};
use rspice_results::result_presentation::{ExprTrace, ResultViewer};
use rspice_results::saved_output::{SavedOutputBoundSource, SavedOutputReceipt};
use rspice_results::sweep_table::OutputKind;
use rspice_results::visualization_document::SavedPane;
use rspice_results::waveform::RetainedWaveform;
use rspice_results_ui::harmonic_balance::sheet::QUANTITIES;
use rspice_results_ui::sheet_view::{SheetContent, SheetRequest, SheetView};
use rspice_results_ui::sweep::DrawnSweep;
use rspice_results_ui::waves::lanes::{LaneSpec, UserLaneBus, lane_specs};
use rspice_results_ui::waves::{StripModel, StripTrace, TraceKind, UnitPane};
use rspice_vocabulary::product::DatasetId;

use super::listed::Listed;
use super::strips::{is_parameter, shown_model};
use super::values;

/// The signals the graph of `view` shows, in the order of its legend. Nothing
/// for a view that shows something else.
pub(crate) fn names(view: &SheetView, run: &SimulationRun) -> Vec<String> {
    // Each with what tells it from the others: the magnitude and the phase of
    // a signal are one.
    let mut names: Vec<(String, String)> = Vec::new();
    let mut add = |name: &str| names.push((signal(name).to_owned(), signal(name).to_owned()));
    match &view.content {
        SheetContent::Strips {
            models,
            expressions,
        } if view.viewer != ResultViewer::Table => {
            let Some(model) = shown_model(view, models) else {
                return Vec::new();
            };
            for lane in lanes(view, model) {
                add(lane.label());
            }
            let columns = run.analyses.get(model.analysis_index);
            let columns = columns.map_or(&[][..], |analysis| &analysis.waveforms);
            let texts = formulas(view, model);
            for pane in model.unit_panes() {
                for (traces, formulas) in axes(&pane) {
                    names.extend(drawn(model, traces).map(|trace| {
                        let column = columns.get(trace.waveform_index).map(|column| &**column);
                        let signal = column.map_or(&*trace.source_waveform_name, signal_of);
                        (signal.to_owned(), called(trace, signal).to_owned())
                    }));
                    let formulas = (expressions.iter())
                        .filter(|expression| formulas.contains(&expression.slot))
                        .filter_map(|expression| texts.get(expression.slot));
                    names.extend(
                        formulas.map(|formula| (formula.text.clone(), formula.text.clone())),
                    );
                }
            }
        }
        SheetContent::Spectrum(fft) => fft.source_name().into_iter().for_each(add),
        SheetContent::Coefficients(model, _) => {
            let traces = QUANTITIES.iter().flat_map(|quantity| {
                let traces = model.traces.iter();
                traces.filter(|trace| trace.quantity() == *quantity)
            });
            traces.for_each(|trace| add(&trace.name));
        }
        SheetContent::PhaseNoise(curves, _) => curves.iter().for_each(|curve| add(&curve.label)),
        SheetContent::Eye(_, folded, _) => add(&folded.name),
        SheetContent::Loci(loci) => loci.iter().for_each(|locus| add(&locus.name)),
        _ => {}
    }
    let mut seen = HashSet::new();
    names.retain(|(signal, _)| seen.insert(signal.clone()));
    names.into_iter().map(|(_, name)| name).collect()
}

/// The name of the signal that a column holds a part of: `V(out)` for
/// `|V(out)|`, for `phase(V(out))`, and for one point of a nested sweep.
fn signal(column: &str) -> &str {
    let column = column.trim();
    let column = DcSweepEvidence::split_member_point(column).map_or(column, |(signal, _)| signal);
    let column = [" [forward]", " [reverse]"]
        .into_iter()
        .find_map(|branch| column.strip_suffix(branch))
        .unwrap_or(column);
    let part = |before: &str, after: &str| column.strip_prefix(before)?.strip_suffix(after);
    (part("|", "|").or_else(|| part("phase(", ")")))
        .filter(|signal| !signal.is_empty())
        .unwrap_or(column)
}

fn signal_of(column: &RetainedWaveform) -> &str {
    let complex = column.complex.as_ref();
    complex
        .map(|complex| complex.source_name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| signal(&column.name))
}

/// The name the reader gave a curve, or that of its signal.
fn called<'a>(trace: &'a StripTrace, signal: &'a str) -> &'a str {
    let is_given =
        trace.family_group_ordinal.is_none() && !trace.name.starts_with(&trace.base_name);
    if is_given { &trace.name } else { signal }
}

/// The reader's formulas, by their slots.
fn formulas<'a>(view: &'a SheetView, model: &StripModel) -> &'a [ExprTrace] {
    let formulas = view.session.analysis_exprs.get(&model.analysis_key);
    formulas.map_or(&[], Vec::as_slice)
}

fn lanes(view: &SheetView, model: &StripModel) -> Vec<LaneSpec> {
    lane_specs(model, view.session.event_lanes.get(&model.analysis_key))
}

/// The curves and the formulas on each y axis of a pane.
fn axes<'a>(pane: &'a UnitPane<'_>) -> impl Iterator<Item = (&'a [usize], &'a [usize])> {
    let first = (&*pane.traces, &*pane.expressions);
    let others = pane.secondary.iter();
    std::iter::once(first).chain(others.map(|axis| (&*axis.traces, &*axis.expressions)))
}

/// The curves of `traces` that are on the page.
fn drawn<'a>(model: &'a StripModel, traces: &[usize]) -> impl Iterator<Item = &'a StripTrace> {
    traces
        .iter()
        .filter_map(|index| model.traces.get(*index))
        .filter(|trace| trace.visible && !trace.overlay)
}

/// What the figures on the page are drawn from.
#[derive(Default)]
pub(crate) struct Reads {
    analyses: HashMap<(DatasetId, u64), KeptResult>,
    panes: HashSet<SavedPane>,
}

impl Reads {
    /// What the page reads of an analysis, or nothing for one it does not
    /// read.
    pub fn of(&self, dataset: DatasetId, analysis: u64) -> Option<KeptResult> {
        self.analyses.get(&(dataset, analysis)).cloned()
    }

    /// The panes of saved documents that are figures of the page.
    pub fn panes(&self) -> &HashSet<SavedPane> {
        &self.panes
    }

    /// Adds a view of `result` that is a figure of the page.
    pub fn view(
        &mut self,
        runs: &[SimulationRun],
        result: &Listed,
        request: SheetRequest,
        view: &SheetView,
    ) {
        if let SheetRequest::Pane { document, pane } = request {
            self.panes.insert((document, pane));
        }
        self.read(runs, result, |reading| {
            reading.view(view);
            reading.saved_outputs();
        });
    }

    /// Adds the values beside the figures of `result`.
    pub fn values(&mut self, runs: &[SimulationRun], decks: &ExecutedDeckArchive, result: &Listed) {
        let run = &runs[result.run];
        let measured = values::measured_by(run, &result.members);
        let deck = decks.get(run.id);
        self.read(runs, result, |reading| {
            reading.measurements(deck, &measured);
        });
    }

    fn read(
        &mut self,
        runs: &[SimulationRun],
        result: &Listed,
        mut read: impl FnMut(&mut Reading<'_>),
    ) {
        let run = &runs[result.run];
        let members = result.members.iter();
        for analysis in members.filter_map(|member| run.analyses.get(*member)) {
            let mut reading = Reading {
                runs,
                run,
                analysis,
                columns: HashMap::new(),
                is_whole: false,
                elsewhere: Vec::new(),
            };
            read(&mut reading);
            let Reading {
                columns,
                is_whole,
                elsewhere,
                ..
            } = reading;
            self.keep(run, analysis, columns, is_whole);
            for (other, analysis, column) in elsewhere {
                self.keep(other, analysis, HashMap::from([(column, None)]), false);
            }
        }
    }

    fn keep(
        &mut self,
        run: &SimulationRun,
        analysis: &AnalysisResult,
        columns: HashMap<String, Option<String>>,
        is_whole: bool,
    ) {
        let place = (run.dataset_id, analysis.id);
        if is_whole {
            self.analyses.insert(place, KeptResult::Whole);
            return;
        }
        let kept =
            (self.analyses.entry(place)).or_insert_with(|| KeptResult::Signals(Default::default()));
        let KeptResult::Signals(kept) = kept else {
            return;
        };
        // A complex signal is kept in more than one column.
        let waveforms = &analysis.waveforms;
        let signals: HashSet<&str> = (waveforms.iter())
            .filter(|column| columns.contains_key(&column.name))
            .map(|column| signal_of(column))
            .collect();
        for column in waveforms.iter() {
            if signals.contains(signal_of(column)) {
                kept.keep(&column.name, None);
            }
        }
        for (column, colour) in columns {
            kept.keep(&column, colour);
        }
    }
}

/// What is read of one analysis.
struct Reading<'a> {
    runs: &'a [SimulationRun],
    run: &'a SimulationRun,
    analysis: &'a AnalysisResult,
    /// The stored columns, and `D(net)` or `E(net)` for the history of a net,
    /// each with the colour it is drawn in.
    columns: HashMap<String, Option<String>>,
    /// A figure may show anything the analysis holds.
    is_whole: bool,
    /// Columns of other runs, which a formula compares with.
    elsewhere: Vec<(&'a SimulationRun, &'a AnalysisResult, String)>,
}

impl Reading<'_> {
    fn view(&mut self, view: &SheetView) {
        match &view.content {
            SheetContent::Strips { models, .. } => match view.viewer {
                ResultViewer::Table if self.analysis.waveforms.is_empty() => self.is_whole = true,
                _ => {
                    if let Some(model) = shown_model(view, models) {
                        self.strips(view, model);
                    }
                }
            },
            SheetContent::Spectrum(fft) => self.text(fft.source_name(), &[]),
            SheetContent::Coefficients(model, _) => {
                for trace in &model.traces {
                    self.named(&trace.name);
                }
            }
            SheetContent::PhaseNoise(curves, _) => {
                for curve in curves {
                    self.phase_noise(&curve.label);
                }
            }
            SheetContent::Eye(_, folded, clock) => {
                self.text(Some(&folded.name), &[]);
                self.text(clock.as_deref(), &[]);
            }
            SheetContent::Loci(loci) => {
                for locus in loci {
                    self.named(&locus.name);
                }
                self.network();
            }
            SheetContent::Sweep(table, values) => {
                let drawn = DrawnSweep::of(table, values, &view.session.sweep);
                let output = drawn.map(|drawn| drawn.output).or(table.outputs.first());
                if let Some(output) = output
                    && output.kind != OutputKind::Measurement
                {
                    self.named(&output.name);
                }
            }
            // These show what was worked out of the run, and no signal of it.
            SheetContent::Histogram(_)
            | SheetContent::Population(_)
            | SheetContent::PoleZero(_)
            | SheetContent::Floquet(_) => {}
            SheetContent::Nyquist(..) => self.is_whole = true,
            SheetContent::Listed => match view.viewer {
                ResultViewer::Events => self.events(),
                ResultViewer::NetworkMatrix => self.network(),
                ResultViewer::Contribution | ResultViewer::TransferFunction => {}
                _ => self.is_whole = true,
            },
        }
        if view.viewer == ResultViewer::SParameters {
            self.network();
        }
        self.text(view.measured.as_deref(), &[]);
    }

    fn strips(&mut self, view: &SheetView, model: &StripModel) {
        let key = model.analysis_key;
        let layout = view.session.event_lanes.get(&key);
        let buses = layout.map_or(&[][..], |layout| &layout.user_buses);
        let is_table = view.viewer == ResultViewer::Table;
        let formulas = formulas(view, model);
        for pane in model.unit_panes() {
            for (traces, drawn_formulas) in axes(&pane) {
                for trace in drawn(model, traces) {
                    let ink = match trace.family_group_ordinal {
                        Some(_) => trace.signal_color,
                        None => trace.color,
                    };
                    // The two parts of a complex signal have a colour each,
                    // and the first is the signal's.
                    let ink = (trace.kind != TraceKind::Imaginary)
                        .then(|| format!("#{:02x}{:02x}{:02x}", ink.r(), ink.g(), ink.b()));
                    self.column(&trace.source_waveform_name, ink);
                }
                for formula in drawn_formulas.iter().filter(|_| !is_table) {
                    let formula = formulas.get(*formula);
                    self.text(formula.map(|formula| &*formula.text), buses);
                }
            }
        }
        for lane in lanes(view, model).iter().filter(|_| !is_table) {
            match lane {
                LaneSpec::Logic { signal, .. } => self.text(Some(signal), buses),
                LaneSpec::Bus { members, .. } => {
                    for member in members {
                        self.net(&member.net);
                    }
                }
            }
        }
    }

    fn column(&mut self, name: &str, colour: Option<String>) {
        let held = self.columns.entry(name.to_owned()).or_default();
        if held.is_none() {
            *held = colour;
        }
    }

    /// A digital net with the members of its bus, when it is one.
    fn net(&mut self, net: &str) {
        self.column(&format!("D({net})"), None);
    }

    /// The signal a figure calls `name`, or everything when the analysis
    /// keeps it under no name of its own.
    fn named(&mut self, name: &str) {
        let waveforms = self.analysis.waveforms.iter();
        let found = waveforms
            .map(|column| &**column)
            .find(|column| column.name == name || signal_of(column) == name)
            .or_else(|| find_waveform(&self.analysis.waveforms, name));
        match found.map(|column| column.name.clone()) {
            Some(column) => self.column(&column, None),
            None => self.is_whole = true,
        }
    }

    /// The signal or the formula `text`, where one is named.
    fn text(&mut self, text: Option<&str>, buses: &[UserLaneBus]) {
        let Some(text) = text else { return };
        let is_column = |column: &&RetainedWaveform| column.name == text;
        let waveforms = self.analysis.waveforms.iter();
        if waveforms
            .map(|column| &**column)
            .any(|column| is_column(&column))
        {
            return self.column(text, None);
        }
        let Ok(formula) = try_parse(text) else {
            return self.named(text);
        };
        let signals = formula.signals();
        let mut has_axis = false;
        for (signal, run) in &signals {
            match run {
                Some(run) => self.of_another_run(signal, run),
                None => has_axis |= self.operand(signal, buses),
            }
        }
        // A formula of no signal is drawn over the first one's times.
        if !has_axis && let Some(first) = self.analysis.waveforms.first() {
            let first = first.name.clone();
            self.column(&first, None);
        }
    }

    /// A signal that a formula names. Whether it is there.
    fn operand(&mut self, signal: &str, buses: &[UserLaneBus]) -> bool {
        let net = signal
            .strip_prefix("D(")
            .and_then(|net| net.strip_suffix(')'));
        if let Some(net) = net
            && self.word(net, buses)
        {
            return true;
        }
        let found = find_waveform(&self.analysis.waveforms, signal);
        let found = found.map(|column| column.name.clone());
        if let Some(column) = &found {
            self.column(column, None);
        }
        found.is_some()
    }

    /// The nets of the digital signal or bus `name`. Whether there are any.
    fn word(&mut self, name: &str, buses: &[UserLaneBus]) -> bool {
        let Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            digital_buses,
            ..
        }) = &self.analysis.result_payload
        else {
            return false;
        };
        let is_named = |label: &str| label.eq_ignore_ascii_case(name);
        let own = buses.iter().find(|bus| is_named(&bus.name));
        let declared = || {
            digital_buses.iter().find(|bus| {
                is_named(&bus.name) || is_named(&format!("{}[{}:{}]", bus.name, bus.msb, bus.lsb))
            })
        };
        let members: Vec<String> = if let Some(bus) = own {
            let members = bus.members.iter();
            members
                .map(|member| {
                    let net = member.strip_prefix("D(");
                    let net = net.and_then(|net| net.strip_suffix(')'));
                    net.unwrap_or(member).to_owned()
                })
                .collect()
        } else if let Some(bus) = declared() {
            bus.members.clone()
        } else {
            vec![name.to_owned()]
        };
        let nets: Vec<String> = digital_traces
            .iter()
            .filter(|trace| {
                let mut members = members.iter();
                members.any(|member| member.eq_ignore_ascii_case(&trace.node_name))
            })
            .map(|trace| trace.node_name.clone())
            .collect();
        for net in &nets {
            self.net(net);
        }
        !nets.is_empty()
    }

    fn of_another_run(&mut self, signal: &str, name: &str) {
        let datasets = RunDatasets::of(self.run, self.analysis, self.runs, None);
        let is_known =
            |names: &[String]| names.iter().any(|known| known.eq_ignore_ascii_case(name));
        if !datasets.runs.iter().any(|run| is_known(&run.names)) {
            return;
        }
        let other =
            (self.runs.iter()).find(|other| format!("Run {}", other.id).eq_ignore_ascii_case(name));
        if let Some(other) = other
            && let Ok(analysis) = counterpart(self.run, self.analysis, other)
            && let Some(column) = find_waveform(&analysis.waveforms, signal)
        {
            self.elsewhere.push((other, analysis, column.name.clone()));
        }
    }

    /// The curve `label` of a phase noise graph, which draws every analysis
    /// of its kind in the run.
    fn phase_noise(&mut self, label: &str) {
        for analysis in &self.run.analyses {
            let called = |column: &str| format!("{} \u{b7} {column}", analysis.label);
            let column = (analysis.waveforms.iter())
                .find(|column| column.name == label || called(&column.name) == label);
            let Some(column) = column.map(|column| column.name.clone()) else {
                continue;
            };
            match analysis.id == self.analysis.id {
                true => self.column(&column, None),
                false => self.elsewhere.push((self.run, analysis, column)),
            }
        }
    }

    /// The parameters of a network, which its figures have for the pointer
    /// whether or not each has a curve.
    fn network(&mut self) {
        for column in &self.analysis.waveforms {
            if column.complex.is_some() && is_parameter(signal_of(column)) {
                self.columns.entry(column.name.clone()).or_default();
            }
        }
    }

    /// Every event of the run.
    fn events(&mut self) {
        if let Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            ..
        }) = &self.analysis.result_payload
        {
            for trace in digital_traces {
                self.columns
                    .entry(format!("D({})", trace.node_name))
                    .or_default();
            }
            for trace in real_traces {
                self.columns
                    .entry(format!("E({})", trace.node_name))
                    .or_default();
            }
        }
    }

    /// The signals that the values beside the graphs are measured of.
    fn measurements(&mut self, deck: Option<&ExecutedDeck>, measured: &values::MeasuredBy) {
        for receipt in &self.analysis.saved_output_receipts {
            if measured.outputs.contains(&receipt.output_id) {
                self.sources_of(receipt);
            }
        }
        let point = deck.and_then(|deck| deck.point(0));
        let cards = point.map(|point| cards(&point.deck)).unwrap_or_default();
        let mut names: Vec<String> = measured.names.iter().cloned().collect();
        let mut seen = measured.names.clone();
        while let Some(name) = names.pop() {
            let Some(card) = cards.get(&name) else {
                continue;
            };
            for probe in probes(card) {
                self.operand(&probe, &[]);
            }
            // One measurement can be worked out of others.
            let words = card.split(|c: char| !(c.is_alphanumeric() || c == '_'));
            for word in words.map(str::to_ascii_lowercase) {
                if cards.contains_key(&word) && seen.insert(word.clone()) {
                    names.push(word);
                }
            }
        }
    }

    /// The signals that the outputs of the test which a figure shows are
    /// worked out of.
    fn saved_outputs(&mut self) {
        for receipt in &self.analysis.saved_output_receipts {
            let mut made = receipt.status.materialized_waveforms();
            if made.any(|(made, _)| self.columns.contains_key(made)) {
                self.sources_of(receipt);
            }
        }
    }

    fn sources_of(&mut self, receipt: &SavedOutputReceipt) {
        let Some(bindings) = &receipt.source_bindings else {
            return;
        };
        for source in bindings.references.values() {
            match source {
                SavedOutputBoundSource::Waveform { name } => self.column(name, None),
                SavedOutputBoundSource::DcQuantity { quantity } => {
                    let Some(AnalysisResultPayload::DcSweep { evidence }) =
                        &self.analysis.result_payload
                    else {
                        continue;
                    };
                    for curve in evidence.curve_indices() {
                        if curve.quantity == *quantity {
                            let quantity = &evidence.quantities[curve.quantity];
                            self.column(&evidence.trace_name(quantity, curve.member), None);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// The measurements a deck asks for, each whole, by name in small letters.
fn cards(deck: &DeckText) -> HashMap<String, String> {
    let mut cards: Vec<String> = Vec::new();
    let mut is_measurement = false;
    for line in deck.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('+') {
            if is_measurement && let Some(card) = cards.last_mut() {
                card.push(' ');
                card.push_str(rest);
            }
        } else if !line.starts_with('*') {
            let start = line.get(..5).unwrap_or_default();
            is_measurement = start.eq_ignore_ascii_case(".meas");
            if is_measurement {
                cards.push(line.to_owned());
            }
        }
    }
    // `.MEAS TRAN name ...`
    let named = cards.into_iter().filter_map(|card| {
        let name = card.split_whitespace().nth(2)?;
        let name = name.split('=').next()?.to_ascii_lowercase();
        Some((name, card))
    });
    named.collect()
}

/// The signals that a measurement names, as a formula would: `V(out)` of
/// `vdb(out)`, and both nets of `v(a,b)`.
fn probes(card: &str) -> Vec<String> {
    let mut probes = Vec::new();
    for (close, _) in card.match_indices(')') {
        let Some(open) = card[..close].rfind(['(', ')']) else {
            continue;
        };
        if card.as_bytes()[open] == b')' {
            continue;
        }
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let accessor = card[..open].trim_end();
        let accessor = accessor.rsplit(|c| !word(c)).next().unwrap_or_default();
        let inside = card[open + 1..close].trim();
        probes.push(format!("{accessor}({inside})"));
        let accessor = match accessor
            .chars()
            .next()
            .map(|first| first.to_ascii_uppercase())
        {
            Some(first @ ('V' | 'I' | 'D' | 'P')) => first,
            _ => continue,
        };
        let parts = inside.split(',').map(str::trim);
        probes.extend(parts.map(|part| format!("{accessor}({part})")));
    }
    // `@m1[gm]`, which a deck also spells `m1:gm`.
    for (at, _) in card.match_indices('@') {
        let end = card[at..].find(']').map(|length| at + length + 1);
        probes.extend(end.map(|end| card[at..end].to_owned()));
    }
    probes
}
