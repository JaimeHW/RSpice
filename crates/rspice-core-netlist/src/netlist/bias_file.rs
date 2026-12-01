//! LTspice's `.SAVEBIAS` and `.LOADBIAS`: an operating point written to a
//! file as one `.NODESET` card, and read back to start a later solve there.
//!
//! A file a run writes has LTspice's layout: a `* .SAVEBIAS from circuit:`
//! line, a `* temp=` (kelvin) or `* step=` line when the card picked the
//! point by them, a blank line, a `* time=` line for a transient point after
//! the start, then the `.nodeset` card. Every value is the shortest decimal
//! that reads back as the same number, so a file read back starts the solve
//! exactly where the run that wrote it ended.
//!
//! A file read back may hold `*` comments, `.NODESET` cards and `.IC` cards
//! (LTspice's help tells users to edit `.nodeset` into `.ic` to start a
//! transient from the state); any other line is refused by its line number.
//! Its cards are checked as the deck's own startup cards are, so a node the
//! circuit does not have is named in a warning. A missing file is an error,
//! as it is in LTspice.
//!
//! A `.LOADBIAS` card in a subcircuit's body is read for that subcircuit
//! alone, as LTspice reads it: its file's cards name the subcircuit's own
//! nodes and set them at every instance of it. `.SAVEBIAS` saves a point of
//! the whole deck, so it is written only at the deck's top.

use std::path::{Path, PathBuf};

use super::{
    IncludeProcessor, Netlist, NetlistSourceLocation, ParseError, ParseWithAbortError,
    StartupDirectiveKind, ensure_parse_not_aborted, map_abort_parse_error, parser,
    poll_parse_abort, poll_parse_text,
};
use crate::abort_signal::AbortSignal;

/// One `.SAVEBIAS` card: which solved point to write, and where.
#[derive(Debug, Clone, PartialEq)]
pub struct BiasSave {
    /// The file as the card names it. The host decides where it lands: a
    /// relative name lands in the deck's folder.
    pub path: String,
    /// `internal`: the devices' internal nodes too, under RSpice's names
    /// (`Q1.__bint`).
    pub internal: bool,
    /// `temp=`: only the point solved at this temperature, in °C.
    pub temperature: Option<f64>,
    /// `time=`: in a transient, the first accepted point at or after it.
    pub time: Option<f64>,
    /// `repeat`: in a transient, the point at or after every multiple of
    /// `time`, the file keeping the latest.
    pub repeat: bool,
    /// `step=`: only the point of this `.STEP` coordinate, counted from 0.
    pub step: Option<usize>,
    /// `DC1=`, `DC2=`, `DC3=`: in a DC sweep, only the point at these
    /// values of the first, second and third swept source.
    pub sweep: [Option<f64>; 3],
    /// Where the card was written.
    pub origin: NetlistSourceLocation,
}

/// One `.LOADBIAS` card: a file of startup cards the solve starts from.
#[derive(Debug, Clone, PartialEq)]
pub struct BiasLoad {
    /// The file as the card names it, from the deck's folder.
    pub path: String,
    /// Where the card was written.
    pub origin: NetlistSourceLocation,
    /// The subcircuit whose body holds the card, by its qualified name, as
    /// LTspice reads such a card: its file's cards name that subcircuit's own
    /// nodes and set them at every instance of it. `None` at the deck's top.
    pub subcircuit: Option<String>,
    /// The file the parse read, once a source provider found it. A deck
    /// parsed from memory leaves it unread, and refuses to run.
    pub resolved_path: Option<PathBuf>,
}

/// A deck's `.SAVEBIAS` and `.LOADBIAS` cards, in deck order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BiasFileCards {
    pub saves: Vec<BiasSave>,
    pub loads: Vec<BiasLoad>,
}

impl BiasFileCards {
    pub fn is_empty(&self) -> bool {
        self.saves.is_empty() && self.loads.is_empty()
    }
}

/// Why a `.LOADBIAS` file could not be read.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BiasFileError {
    #[error("{origin}: could not open the .LOADBIAS file {requested_path}")]
    SourceUnavailable {
        origin: NetlistSourceLocation,
        requested_path: String,
    },
    #[error(
        "{record_origin}: the .LOADBIAS file {requested_path} (named at {origin}) holds only \
         comments, .NODESET and .IC cards: {detail}"
    )]
    MalformedSource {
        origin: NetlistSourceLocation,
        requested_path: String,
        record_origin: NetlistSourceLocation,
        detail: String,
    },
    #[error(
        "{origin}: the .LOADBIAS file {requested_path} was not read: the deck was not read from \
         a file, so its folder is unknown"
    )]
    UnresolvedSource {
        origin: NetlistSourceLocation,
        requested_path: String,
    },
}

impl BiasFileError {
    /// The card that named the file.
    pub fn origin(&self) -> &NetlistSourceLocation {
        match self {
            Self::SourceUnavailable { origin, .. }
            | Self::MalformedSource { origin, .. }
            | Self::UnresolvedSource { origin, .. } => origin,
        }
    }
}

/// Where a solved point sits in its run: what a `.SAVEBIAS` card's
/// `temp=` and `step=` pick on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiasCoordinate {
    /// The circuit temperature the point was solved at, in °C.
    pub temperature: f64,
    /// Its `.STEP` coordinate, counted from 0; 0 in a run without `.STEP`.
    pub step: usize,
}

/// The point a `.SAVEBIAS` card writes, as its file's header states it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiasPoint {
    pub coordinate: BiasCoordinate,
    /// The transient time the point was accepted at; `None` for an
    /// operating point.
    pub time: Option<f64>,
}

impl BiasSave {
    /// Whether the card writes points of `coordinate`: its `temp=` and
    /// `step=`, where given, are the coordinate's.
    pub fn selects(&self, coordinate: BiasCoordinate) -> bool {
        self.temperature
            .is_none_or(|temperature| same_value(temperature, coordinate.temperature))
            && self.step.is_none_or(|step| step == coordinate.step)
    }

    /// Whether the card writes the DC sweep point at `sweep` (the first
    /// swept source's value first): every `DCn=` it gives is that source's
    /// value. A card that gives none writes the sweep's first point.
    pub fn selects_sweep_point(&self, index: usize, sweep: &[f64]) -> bool {
        if self.sweep.iter().all(Option::is_none) {
            return index == 0;
        }
        self.sweep.iter().enumerate().all(|(axis, wanted)| {
            wanted.is_none_or(|wanted| {
                sweep
                    .get(axis)
                    .is_some_and(|&value| same_value(wanted, value))
            })
        })
    }

    /// The transient point the card writes, by its index in `times` (the
    /// accepted times, increasing): the first at or after `time=`, or with
    /// `repeat` the first at or after the latest multiple of it the run
    /// reached. Without `time=` it is the operating point the run starts
    /// from.
    pub fn transient_point(&self, times: &[f64]) -> Option<usize> {
        let threshold = self.transient_threshold(*times.last()?)?;
        let row = times.partition_point(|&accepted| accepted < threshold);
        (row < times.len()).then_some(row)
    }

    /// The time [`Self::transient_point`] writes the first point at or
    /// after, for a run whose last accepted time is `last`; `None` when the
    /// run never reached a `repeat` card's first period.
    pub fn transient_threshold(&self, last: f64) -> Option<f64> {
        let Some(time) = self.time.filter(|time| *time > 0.0) else {
            return Some(f64::NEG_INFINITY);
        };
        let target = if self.repeat {
            let periods = (last / time * (1.0 + TIME_TOLERANCE)).floor();
            if periods < 1.0 {
                return None;
            }
            periods * time
        } else {
            time
        };
        Some(target * (1.0 - TIME_TOLERANCE))
    }

    /// The file's text for `point`, with `nodes` (name and volts) in the
    /// order the solver numbers them. `circuit` names the deck.
    pub fn file_text(&self, circuit: &str, point: BiasPoint, nodes: &[(String, f64)]) -> String {
        let mut text = format!("* .SAVEBIAS from circuit: {circuit}\n");
        if self.temperature.is_some() {
            text.push_str(&format!(
                "* temp={}\n",
                exact_number(point.coordinate.temperature + KELVIN_OFFSET)
            ));
        }
        if self.step.is_some() {
            text.push_str(&format!("* step={}\n", point.coordinate.step));
        }
        text.push('\n');
        if let Some(time) = point.time.filter(|time| *time > 0.0) {
            text.push_str(&format!("* time={}\n", exact_number(time)));
        }
        text.push_str(".nodeset");
        for (name, volts) in nodes {
            text.push_str(&format!(" V({name})={}", exact_number(*volts)));
        }
        text.push('\n');
        text
    }
}

/// Whether a solver node is a device's internal node, which RSpice names
/// `<device>.__<role>` (`Q1.__bint`, `D1.__aint`).
pub fn is_device_internal_node(name: &str) -> bool {
    name.rsplit_once(['.', ':'])
        .is_some_and(|(owner, role)| !owner.is_empty() && role.starts_with("__"))
}

/// The shortest decimal that reads back as `value`: plain for ordinary
/// magnitudes, with an exponent for very small or very large ones.
pub fn exact_number(value: f64) -> String {
    let magnitude = value.abs();
    if value == 0.0 || (1e-4..1e15).contains(&magnitude) {
        format!("{value}")
    } else {
        format!("{value:e}")
    }
}

const KELVIN_OFFSET: f64 = 273.15;

/// The relative tolerance a requested time is reached within: a breakpoint
/// the run lands on can sit a rounding error short of it.
const TIME_TOLERANCE: f64 = 1e-9;

/// Whether a requested temperature or sweep value is the solved one, within
/// the rounding a stepped value picks up.
fn same_value(requested: f64, solved: f64) -> bool {
    (requested - solved).abs() <= 1e-9 * requested.abs().max(solved.abs()) + 1e-15
}

/// Source-provider boundary for `.LOADBIAS`: the file a deck names, from
/// the deck's folder.
///
/// File-backed callers use [`IncludeProcessor`], which reads UTF-8,
/// UTF-16 with a byte-order mark and LTspice's BOM-less UTF-16LE. A sealed
/// bundle answers from the edge its deck holds for the name.
pub trait BiasFileSourceProvider {
    fn load_bias_file_with_abort(
        &self,
        deck: &Path,
        requested_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<(PathBuf, std::sync::Arc<str>), ParseWithAbortError>;
}

impl BiasFileSourceProvider for IncludeProcessor {
    fn load_bias_file_with_abort(
        &self,
        deck: &Path,
        requested_path: &str,
        abort: &dyn AbortSignal,
    ) -> Result<(PathBuf, std::sync::Arc<str>), ParseWithAbortError> {
        let resolved = self.resolve_deck_relative_path_with_abort(deck, requested_path, abort)?;
        let content = self.read_source_with_abort(&resolved, requested_path, abort)?;
        Ok((resolved, content))
    }
}

impl Netlist {
    /// Read every `.LOADBIAS` file through `provider` and append its cards to
    /// the deck's startup cards, after the deck's own. Transactional: a file
    /// that cannot be read or holds another kind of line leaves the deck as
    /// it was.
    pub fn resolve_bias_loads_with_abort(
        &mut self,
        provider: &dyn BiasFileSourceProvider,
        abort: &dyn AbortSignal,
    ) -> Result<(), ParseWithAbortError> {
        ensure_parse_not_aborted(abort)?;
        if self
            .bias_files
            .loads
            .iter()
            .all(|load| load.resolved_path.is_some())
        {
            return Ok(());
        }
        let mut loads = self.bias_files.loads.clone();
        let mut records = Vec::new();
        for load in &mut loads {
            if load.resolved_path.is_some() {
                continue;
            }
            let deck = self
                .source_path
                .as_deref()
                .or(load.origin.path.as_deref())
                .unwrap_or_else(|| Path::new("."));
            let (resolved, content) = provider
                .load_bias_file_with_abort(deck, &load.path, abort)
                .map_err(|error| {
                    map_abort_parse_error(error, |error| match error {
                        // A deck kept as text that does not keep the file
                        // names it at the card, as an include line does, so
                        // its checker can offer to add the file there.
                        ParseError::SourceNotInDeck {
                            origin: None,
                            requested,
                            outside,
                        } => ParseError::SourceNotInDeck {
                            origin: Some(load.origin.clone()),
                            requested,
                            outside,
                        },
                        _ => ParseError::BiasFile(Box::new(BiasFileError::SourceUnavailable {
                            origin: load.origin.clone(),
                            requested_path: load.path.clone(),
                        })),
                    })
                })?;
            records.extend(self.bias_file_records(load, &resolved, &content, abort)?);
            load.resolved_path = Some(resolved);
        }
        ensure_parse_not_aborted(abort)?;
        for record in records {
            // A card read for a subcircuit joins that subcircuit's own, as a
            // card written in its body does.
            let owner = match &record.scope {
                super::StartupDirectiveScope::TopLevel => {
                    Some((&mut self.initial_conditions, &mut self.node_sets))
                }
                super::StartupDirectiveScope::Subcircuit {
                    qualified_definition,
                    ..
                } => self
                    .subcircuits
                    .iter_mut()
                    .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case(qualified_definition))
                    .map(|subcircuit| {
                        (
                            &mut subcircuit.initial_conditions,
                            &mut subcircuit.node_sets,
                        )
                    }),
            };
            if let Some((initial_conditions, node_sets)) = owner {
                super::startup::append_applied_entries(&record, initial_conditions, node_sets);
            }
            self.startup_directives.push(record);
        }
        self.bias_files.loads = loads;
        super::validate_startup_directives_with_abort(self, abort)
    }

    /// The startup cards of one `.LOADBIAS` file, each located at its line.
    fn bias_file_records(
        &self,
        load: &BiasLoad,
        resolved: &Path,
        content: &str,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<super::StartupDirectiveRecord>, ParseWithAbortError> {
        let malformed = |line: usize, detail: String| {
            ParseWithAbortError::from(ParseError::BiasFile(Box::new(
                BiasFileError::MalformedSource {
                    origin: load.origin.clone(),
                    requested_path: load.path.clone(),
                    record_origin: NetlistSourceLocation::in_file(resolved, line),
                    detail,
                },
            )))
        };
        // Logical cards: a `+` line continues the card before it.
        let mut cards: Vec<(usize, String)> = Vec::new();
        for (index, raw) in content.lines().enumerate() {
            poll_parse_abort(abort, index)?;
            poll_parse_text(abort, raw)?;
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with('*') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('+') {
                match cards.last_mut() {
                    Some((_, card)) => {
                        card.push(' ');
                        card.push_str(rest);
                    }
                    None => {
                        return Err(malformed(
                            index + 1,
                            "a '+' line continues no card".to_owned(),
                        ));
                    }
                }
                continue;
            }
            cards.push((index + 1, line.to_owned()));
        }
        let mut records = Vec::with_capacity(cards.len());
        for (line, card) in cards {
            ensure_parse_not_aborted(abort)?;
            let (head, body) = card
                .split_once(char::is_whitespace)
                .unwrap_or((card.as_str(), ""));
            let kind = if head.eq_ignore_ascii_case(".nodeset") {
                StartupDirectiveKind::NodeSet
            } else if head.eq_ignore_ascii_case(".ic") {
                StartupDirectiveKind::Ic
            } else {
                return Err(malformed(line, format!("line {line} is '{head}'")));
            };
            let origin = NetlistSourceLocation::in_file(resolved, line);
            let mut record = parser::parse_bias_file_card(body, line, &self.params, kind, &origin)
                .map_err(|error| malformed(line, error.to_string()))?;
            if let Some(subcircuit) = &load.subcircuit {
                record.scope = super::StartupDirectiveScope::Subcircuit {
                    qualified_definition: subcircuit.clone(),
                    qualified_instances: Vec::new(),
                };
            }
            records.push(record);
        }
        Ok(records)
    }

    /// Refuse a deck whose `.LOADBIAS` file was never read: one parsed from
    /// memory has no folder to read it from.
    pub fn ensure_bias_loads_resolved(&self) -> Result<(), ParseError> {
        match self
            .bias_files
            .loads
            .iter()
            .find(|load| load.resolved_path.is_none())
        {
            Some(load) => Err(ParseError::BiasFile(Box::new(
                BiasFileError::UnresolvedSource {
                    origin: load.origin.clone(),
                    requested_path: load.path.clone(),
                },
            ))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(time: Option<f64>, repeat: bool) -> BiasSave {
        BiasSave {
            path: "bias.txt".to_owned(),
            internal: false,
            temperature: None,
            time,
            repeat,
            step: None,
            sweep: [None; 3],
            origin: NetlistSourceLocation::in_memory(1),
        }
    }

    const NOMINAL: BiasCoordinate = BiasCoordinate {
        temperature: 27.0,
        step: 0,
    };

    #[test]
    fn the_file_has_ltspice_layout_and_reads_back_exactly() {
        let nodes = vec![
            ("in".to_owned(), 10.0),
            ("a".to_owned(), 3.166_200_778_459_188),
            ("tiny".to_owned(), 1.25e-13),
        ];
        let text = save(None, false).file_text(
            "rc.cir",
            BiasPoint {
                coordinate: NOMINAL,
                time: None,
            },
            &nodes,
        );
        assert_eq!(
            text,
            "* .SAVEBIAS from circuit: rc.cir\n\n\
             .nodeset V(in)=10 V(a)=3.166200778459188 V(tiny)=1.25e-13\n"
        );
        for (_, value) in &nodes {
            assert_eq!(exact_number(*value).parse::<f64>().unwrap(), *value);
        }
    }

    #[test]
    fn a_transient_point_states_its_time_and_a_picked_point_its_coordinate() {
        let mut card = save(Some(5e-4), false);
        card.temperature = Some(85.0);
        card.step = Some(2);
        let text = card.file_text(
            "rc.cir",
            BiasPoint {
                coordinate: BiasCoordinate {
                    temperature: 85.0,
                    step: 2,
                },
                time: Some(5.01409e-4),
            },
            &[("out".to_owned(), 1.5)],
        );
        assert_eq!(
            text,
            "* .SAVEBIAS from circuit: rc.cir\n* temp=358.15\n* step=2\n\n\
             * time=0.000501409\n.nodeset V(out)=1.5\n"
        );
    }

    #[test]
    fn time_picks_the_first_point_at_or_after_it_and_repeat_the_latest_period() {
        let times = [
            0.0,
            0.2e-3,
            // A breakpoint a rounding error short of 0.5 ms.
            0.5e-3 * (1.0 - 2e-14),
            0.7e-3,
            1.4e-3,
            2.1e-3,
            2.801e-3,
            3e-3,
        ];
        assert_eq!(save(None, false).transient_point(&times), Some(0));
        assert_eq!(save(Some(0.0), true).transient_point(&times), Some(0));
        assert_eq!(save(Some(0.5e-3), false).transient_point(&times), Some(2));
        assert_eq!(save(Some(0.6e-3), false).transient_point(&times), Some(3));
        assert_eq!(save(Some(5e-3), false).transient_point(&times), None);
        // Periods of 0.7 ms reach 2.8 ms; the first point at or after it is 2.801 ms.
        assert_eq!(save(Some(0.7e-3), true).transient_point(&times), Some(6));
        assert_eq!(save(Some(5e-3), true).transient_point(&times), None);
    }

    #[test]
    fn temp_step_and_dc_values_pick_their_point() {
        let mut card = save(None, false);
        assert!(card.selects(NOMINAL));
        assert!(card.selects_sweep_point(0, &[0.0]));
        assert!(!card.selects_sweep_point(1, &[0.5]));
        card.temperature = Some(85.0);
        card.step = Some(1);
        assert!(!card.selects(NOMINAL));
        assert!(card.selects(BiasCoordinate {
            temperature: 85.000_000_000_001,
            step: 1,
        }));
        card.sweep = [Some(2.5), None, Some(1.0)];
        assert!(card.selects_sweep_point(7, &[2.5 + 2.0 * f64::EPSILON, 3.0, 1.0]));
        assert!(!card.selects_sweep_point(7, &[2.5, 3.0, 0.5]));
        assert!(!card.selects_sweep_point(0, &[2.5]));
    }

    #[test]
    fn internal_nodes_are_named_after_their_device() {
        assert!(is_device_internal_node("Q1.__bint"));
        assert!(is_device_internal_node("X1.M3.__dint"));
        assert!(!is_device_internal_node("X1.mid"));
        assert!(!is_device_internal_node("__top"));
        assert!(!is_device_internal_node("out"));
    }

    fn deck_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rspice-bias-{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("deck folder");
        dir
    }

    const DIVIDER: &str = "divider\nV1 in 0 5\nR1 in out 1k\nR2 out 0 1k\n";

    fn parse_in(dir: &Path, cards: &str) -> Result<Netlist, ParseError> {
        let source = format!("{DIVIDER}{cards}.op\n.end\n");
        let deck = dir.join("deck.cir");
        std::fs::write(&deck, &source).expect("deck");
        Netlist::parse_with_path(&source, &deck)
    }

    fn node_set(netlist: &Netlist, node: &str) -> Option<f64> {
        netlist
            .node_sets
            .iter()
            .rev()
            .find(|set| set.node.eq_ignore_ascii_case(node))
            .map(|set| set.voltage)
    }

    #[test]
    fn savebias_takes_every_ltspice_keyword_once() {
        let netlist = Netlist::parse(&format!(
            "{DIVIDER}.savebias \"op point.txt\" internal temp=85 time=0.5m repeat step=2 \
             DC1=2.5 dc3=-1\n.savebias plain.txt\n.op\n.end\n"
        ))
        .expect("cards parse");
        let [full, plain] = netlist.bias_files.saves.as_slice() else {
            panic!("two cards");
        };
        assert_eq!(full.path, "op point.txt");
        assert!(full.internal && full.repeat);
        assert_eq!(full.temperature, Some(85.0));
        assert_eq!(full.time, Some(0.5e-3));
        assert_eq!(full.step, Some(2));
        assert_eq!(full.sweep, [Some(2.5), None, Some(-1.0)]);
        assert_eq!(full.origin.line, 5);
        assert_eq!(plain.path, "plain.txt");
        assert!(!plain.internal && plain.time.is_none());

        for (card, refusal) in [
            (".savebias\n", "needs the name of its file"),
            (".savebias b.txt temp=1 temp=2\n", "gives temp= twice"),
            (".savebias b.txt tol=1\n", "has no tol="),
            (".savebias b.txt repeat\n", "give time="),
            (".savebias b.txt step=1.5\n", "counts .STEP points"),
            (".savebias b.txt now\n", "not 'now'"),
            (".loadbias\n", "needs the name of its file"),
            (".loadbias a.txt b.txt\n", "only the name of its file"),
            (
                ".subckt cell a b\nR1 a b 1k\n.savebias b.txt\n.ends\n",
                "inside a .SUBCKT body",
            ),
        ] {
            let error = Netlist::parse(&format!("{DIVIDER}{card}.op\n.end\n"))
                .expect_err(card)
                .to_string();
            assert!(error.contains(refusal), "{card}: {error}");
        }
    }

    #[test]
    fn a_bare_file_name_runs_to_the_next_space_whatever_it_starts_with() {
        let netlist = Netlist::parse(&format!(
            "{DIVIDER}.savebias /tmp/run/op.txt internal\n.savebias ../bias/op-2.txt time=1m\n\
             .op\n.end\n"
        ))
        .expect("cards parse");
        let saves = netlist.bias_files.saves.as_slice();
        assert_eq!(
            saves
                .iter()
                .map(|save| save.path.as_str())
                .collect::<Vec<_>>(),
            ["/tmp/run/op.txt", "../bias/op-2.txt"]
        );
        assert!(saves[0].internal);
        assert_eq!(saves[1].time, Some(1e-3));
        let netlist = Netlist::parse(&format!("{DIVIDER}.loadbias /run/bias.txt\n.op\n.end\n"))
            .expect("a load card naming an absolute path parses");
        assert_eq!(netlist.bias_files.loads[0].path, "/run/bias.txt");
    }

    #[test]
    fn loadbias_reads_ltspice_utf16_and_its_ic_lines_from_the_deck_folder() {
        let dir = deck_dir("utf16");
        // LTspice writes UTF-16LE without a byte-order mark.
        let text = "* .SAVEBIAS from circuit: C:\\x\\deck.cir\r\n\r\n.nodeset V(in)=5 \
                    V(out)=2.5\r\n.ic V(out)=2.4\r\n";
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        std::fs::write(dir.join("lt.txt"), bytes).expect("bias file");
        let netlist = parse_in(&dir, ".loadbias lt.txt\n").expect("deck reads its bias file");
        assert_eq!(node_set(&netlist, "in"), Some(5.0));
        assert_eq!(node_set(&netlist, "out"), Some(2.5));
        assert_eq!(
            netlist
                .initial_conditions
                .iter()
                .map(|ic| (ic.node.to_ascii_lowercase(), ic.voltage))
                .collect::<Vec<_>>(),
            [("out".to_owned(), 2.4)]
        );
        let load = &netlist.bias_files.loads[0];
        assert!(load.resolved_path.as_deref().is_some_and(Path::is_file));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_written_by_savebias_reads_back_to_the_same_values() {
        let dir = deck_dir("roundtrip");
        let card = save(None, false);
        let nodes = vec![
            ("in".to_owned(), 5.0),
            ("out".to_owned(), 2.499_999_999_999_999_6),
        ];
        let text = card.file_text(
            "deck.cir",
            BiasPoint {
                coordinate: NOMINAL,
                time: None,
            },
            &nodes,
        );
        std::fs::write(dir.join("bias.txt"), text).expect("bias file");
        let netlist = parse_in(&dir, ".loadbias bias.txt\n").expect("reads back");
        assert_eq!(node_set(&netlist, "out"), Some(2.499_999_999_999_999_6));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unknown_node_is_named_and_any_other_line_is_refused_by_its_number() {
        let dir = deck_dir("unknown");
        std::fs::write(
            dir.join("bias.txt"),
            "* saved\n.nodeset V(out)=2.5 V(gone)=1\n",
        )
        .expect("bias file");
        let netlist = parse_in(&dir, ".loadbias bias.txt\n").expect("an unknown node warns");
        let warning = netlist
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "startup-undefined-node")
            .expect("the unknown node is named");
        assert!(warning.message.contains("GONE"), "{}", warning.message);
        assert_eq!(
            warning.origin.as_ref().map(|origin| origin.line),
            Some(2),
            "the warning points at the file's line"
        );
        assert_eq!(node_set(&netlist, "out"), Some(2.5));

        std::fs::write(
            dir.join("bad.txt"),
            "* saved\n\n.nodeset V(out)=2.5\n.param x=1\n",
        )
        .expect("bias file");
        let error = parse_in(&dir, ".loadbias bad.txt\n")
            .expect_err("a .param line is refused")
            .to_string();
        assert!(
            error.contains("bad.txt:4") && error.contains("'.param'"),
            "{error}"
        );

        let error = parse_in(&dir, ".loadbias missing.txt\n")
            .expect_err("a missing file is an error, as in LTspice")
            .to_string();
        assert!(
            error.contains("could not open the .LOADBIAS file missing.txt"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A deck kept as text that does not keep the file its card names says
    /// so at the card, as a missing include does, so its checker can offer
    /// to add the file where the card reads it.
    #[test]
    fn a_kept_deck_without_the_file_names_it_at_the_card() {
        let deck = PathBuf::from("/decks/top.cir");
        let source = format!("{DIVIDER}.loadbias bias/start.txt\n.op\n.end\n");
        let bundle =
            super::super::SealedSourceBundle::try_new_relative([(deck.clone(), source.clone())])
                .expect("the deck alone");
        let error = Netlist::parse_with_path_and_sealed_sources_and_options_and_abort(
            &source,
            &deck,
            bundle,
            Default::default(),
            &crate::abort_signal::NoAbort,
        )
        .expect_err("the deck keeps no bias file");
        let ParseWithAbortError::Parse(ParseError::SourceNotInDeck {
            origin: Some(origin),
            requested,
            outside: false,
        }) = error
        else {
            panic!("{error}");
        };
        assert_eq!((origin.line, requested.as_str()), (5, "bias/start.txt"));
    }

    /// A card in a subcircuit's body is read for that subcircuit alone, as
    /// LTspice reads it: its file's cards name the subcircuit's own nodes
    /// and set them at every instance, and a node only the top has is set
    /// nowhere. A solved point is still saved for the whole deck alone.
    #[test]
    fn a_card_in_a_subcircuits_body_sets_its_own_nodes_at_every_instance() {
        let dir = deck_dir("subckt");
        std::fs::write(
            dir.join("cell.txt"),
            "* the cell's own start\n.nodeset V(mid)=0.5\n.ic V(out1)=1\n",
        )
        .expect("bias file");
        let source = "cells\nV1 in 0 1\nX1 in out1 cell\nX2 in out2 cell\nR1 out1 0 1k\n\
                      R2 out2 0 1k\n.subckt cell a b\nR3 a mid 1k\nR4 mid b 1k\n\
                      .loadbias cell.txt\n.ends cell\n.op\n.end\n";
        let deck = dir.join("cells.cir");
        std::fs::write(&deck, source).expect("deck");
        let netlist = Netlist::parse_with_path(source, &deck).expect("the body's card is read");
        let [load] = netlist.bias_files.loads.as_slice() else {
            panic!("one card");
        };
        assert!(
            load.subcircuit
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case("cell")),
            "{load:?}"
        );
        assert!(load.resolved_path.as_deref().is_some_and(Path::is_file));
        assert!(netlist.node_sets.is_empty() && netlist.initial_conditions.is_empty());

        let from_file = |kind| {
            netlist
                .startup_directives
                .iter()
                .find(|record| record.kind == kind && record.origin.path.is_some())
                .expect("the file's card")
        };
        let node_set = from_file(StartupDirectiveKind::NodeSet);
        let super::super::StartupDirectiveScope::Subcircuit {
            qualified_instances,
            ..
        } = &node_set.scope
        else {
            panic!("the cell's own card: {node_set:?}");
        };
        assert_eq!(qualified_instances, &["X1", "X2"]);
        assert_eq!(node_set.entries[0].qualified_nodes, ["X1.MID", "X2.MID"]);
        assert!(matches!(
            from_file(StartupDirectiveKind::Ic).entries[0].disposition,
            super::super::StartupDirectiveDisposition::Ignored(
                super::super::StartupDiagnosticCode::UndefinedNode
            )
        ));
        let flattened = super::super::flatten_netlist_with_models(&netlist).expect("flattens");
        assert_eq!(flattened.scoped_node_sets.len(), 2);
        assert!(
            flattened
                .scoped_node_sets
                .iter()
                .all(|set| set.node.ends_with(".MID") && set.voltage == 0.5)
        );
        assert!(flattened.scoped_initial_conditions.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_deck_read_from_memory_cannot_run_its_loadbias() {
        let netlist =
            Netlist::parse(&format!("{DIVIDER}.loadbias bias.txt\n.op\n.end\n")).expect("parses");
        let error = super::super::flatten_netlist(&netlist)
            .expect_err("the file was never read")
            .to_string();
        assert!(error.contains("was not read"), "{error}");
    }
}
