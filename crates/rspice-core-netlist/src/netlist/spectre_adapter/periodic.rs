//! Spectre's periodic steady-state analyses and the small-signal analyses
//! around them, lowered onto the dot cards RSpice runs: `pss` onto `.PSS`,
//! `hb` onto `.HB`, `pac` and `hbac` onto `.PAC`, and `pnoise` and `hbnoise`
//! onto `.PNOISE`.
//!
//! Spectre states two things on its sources that the dot cards state on the
//! analysis: which source a `pac` drives (`pacmag=`, `pacphase=`), and which
//! source each harmonic-balance fundamental belongs to (`fundname=`).
//! [`PeriodicSymbols`] reads both before any statement lowers, and each
//! analysis reads them back from there.
//!
//! Where Spectre's default differs from the dot card's and changes what is
//! reported, the lowering writes Spectre's: a `pac` or `pnoise` reports
//! sidebands -7 to 7, an `hbac` or `hbnoise` as many as the `hb` it follows
//! keeps harmonics, a one-tone `hb` keeps 10 harmonics, and a small-signal
//! analysis around an oscillator sweeps relative to its first harmonic.
//!
//! RSpice's harmonic-balance small-signal analyses read sidebands -n to n off
//! a steady state that keeps 2n harmonics of its first tone, where Spectre's
//! read them off the `maxharms` it keeps. So an `hb` that an `hbac` or
//! `hbnoise` follows keeps twice the harmonics those sidebands need: the
//! sidebands are Spectre's, and the steady state under them is only less
//! truncated.

use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

use super::values::card_value;
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, SpectreSymbols, error,
    require_no_nodes, required_assignment, spectre_frequency_variation, take_assignment,
};

/// The large-signal analysis a small-signal one linearizes around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Carrier {
    /// A shooting `pss`: `pac` and `pnoise`.
    Shooting,
    /// A harmonic-balance `hb`: `hbac` and `hbnoise`.
    HarmonicBalance,
}

impl Carrier {
    /// The dot card's `FROM=` spelling for this carrier.
    fn selector(self) -> &'static str {
        match self {
            Self::Shooting => "PSS",
            Self::HarmonicBalance => "HB",
        }
    }
}

/// Spectre's default sideband bound for a `pac`, `pnoise` or `pxf` around a
/// shooting steady state.
const SHOOTING_DEFAULT_MAX_SIDEBAND: &str = "7";

/// Harmonics a one-tone `hb` keeps when it does not say.
const ONE_TONE_DEFAULT_HARMONICS: &str = "10";

/// Harmonics each tone of a several-tone `hb` keeps when it does not say.
const MULTI_TONE_DEFAULT_HARMONICS: &str = "1";

/// A source carrying `pacmag=`: one a Spectre `pac` or `hbac` drives.
#[derive(Debug)]
struct PeriodicDrive {
    /// The instance name as the deck writes it.
    name: String,
    /// The canonical card the source lowers to.
    canonical: String,
    magnitude: String,
    phase: Option<String>,
    /// The subcircuit that declares the source, if one does.
    subcircuit: Option<String>,
}

/// A source naming its harmonic-balance fundamental with `fundname=`.
#[derive(Debug)]
struct FundamentalSource {
    name: String,
    canonical: String,
    frequency: Option<String>,
    subcircuit: Option<String>,
}

/// What a Spectre source says about periodic analysis, and what each `hb`
/// keeps, read before any statement lowers.
#[derive(Debug, Default)]
pub(super) struct PeriodicSymbols {
    /// Every source carrying a `pacmag=` that is not zero, in deck order.
    drives: Vec<PeriodicDrive>,
    /// Each fundamental name, exactly as written, with the sources naming it.
    fundamentals: BTreeMap<String, Vec<FundamentalSource>>,
    /// Each `hb` statement's line with the harmonics its first tone keeps,
    /// which is how many sidebands an `hbac` or `hbnoise` after it reports
    /// when it does not say.
    harmonic_balance: Vec<(usize, String)>,
    /// Each `hbac` or `hbnoise` statement's line with its `maxsideband=`, if
    /// it gives one: what the `hb` before it must keep harmonics for.
    harmonic_balance_sidebands: Vec<(usize, Option<String>)>,
    /// Each `pss` statement's line, and whether it solves an oscillator.
    shooting: Vec<(usize, bool)>,
}

impl PeriodicSymbols {
    /// Record what one independent source declares for periodic analysis.
    pub(super) fn record_source(
        &mut self,
        instance: &SpectreInstance,
        canonical: &str,
        subcircuit: Option<&str>,
    ) {
        let parameter = |name: &str| {
            instance
                .parameters
                .iter()
                .find(|assignment| assignment.name.eq_ignore_ascii_case(name))
                .map(|assignment| assignment.value.clone())
        };
        if let Some(magnitude) = parameter("pacmag").filter(|value| !is_literal_zero(value)) {
            self.drives.push(PeriodicDrive {
                name: instance.name.clone(),
                canonical: canonical.to_owned(),
                magnitude,
                phase: parameter("pacphase"),
                subcircuit: subcircuit.map(str::to_owned),
            });
        }
        if let Some(fundamental) = parameter("fundname") {
            self.fundamentals
                .entry(unquoted(&fundamental).to_owned())
                .or_default()
                .push(FundamentalSource {
                    name: instance.name.clone(),
                    canonical: canonical.to_owned(),
                    frequency: parameter("freq"),
                    subcircuit: subcircuit.map(str::to_owned),
                });
        }
    }

    /// Record what a periodic analysis says that another one reads: an
    /// `hb`'s harmonic count, an `hbac`'s or `hbnoise`'s sideband bound, and
    /// whether a `pss` solves an oscillator.
    pub(super) fn record_analysis(&mut self, instance: &SpectreInstance, line: usize) {
        let parameter = |name: &str| {
            instance
                .parameters
                .iter()
                .find(|assignment| assignment.name.eq_ignore_ascii_case(name))
                .map(|assignment| assignment.value.clone())
        };
        match instance.master.as_str() {
            "hb" => {}
            "hbac" | "hbnoise" => {
                self.harmonic_balance_sidebands
                    .push((line, parameter("maxsideband")));
                return;
            }
            // Terminals make a `pss` an oscillator; `lower_spectre_pss`
            // refuses the node lists it cannot read.
            "pss" => {
                self.shooting.push((line, !instance.nodes.is_empty()));
                return;
            }
            _ => return,
        }
        let array = |name: &str| parameter(name).map(|value| spectre_array(&value));
        let tones = array("funds")
            .or_else(|| array("fundfreqs"))
            .map_or(0, |tones| tones.len());
        let harmonics = match array("maxharms") {
            Some(harmonics) => harmonics.into_iter().next(),
            None => default_harmonics(tones).map(str::to_owned),
        };
        if let Some(harmonics) = harmonics {
            self.harmonic_balance.push((line, harmonics));
        }
    }

    /// The one source a `pac` or `hbac` drives.
    fn drive(
        &self,
        instance: &SpectreInstance,
        line: usize,
    ) -> Result<&PeriodicDrive, SpectreModelAdapterError> {
        let analysis = describe(instance);
        let drive = match self.drives.as_slice() {
            [drive] => drive,
            [] => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} drives the sources that carry pacmag=, and no source in this \
                         file carries one; set pacmag= on the source it should drive"
                    ),
                ));
            }
            drives => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} would drive {} together, the sources that carry pacmag=; \
                         RSpice's .PAC drives one input source, so keep pacmag= on one of them",
                        quoted_list(drives.iter().map(|drive| drive.name.as_str()))
                    ),
                ));
            }
        };
        if let Some(subcircuit) = &drive.subcircuit {
            return Err(error(
                line,
                format!(
                    "{analysis} drives source '{}' inside subcircuit '{subcircuit}'; RSpice's .PAC \
                     drives a source at the top of the deck, so carry pacmag= on one there",
                    drive.name
                ),
            ));
        }
        if let Some(phase) = drive
            .phase
            .as_deref()
            .filter(|phase| !is_literal_zero(phase))
        {
            return Err(error(
                line,
                format!(
                    "{analysis} drives source '{}' at pacphase={phase}; RSpice's .PAC drives its \
                     input at zero phase, so remove pacphase= or set it to 0",
                    drive.name
                ),
            ));
        }
        Ok(drive)
    }

    /// The harmonics kept by the `hb` an `hbac` or `hbnoise` at `line`
    /// follows.
    fn preceding_harmonics(
        &self,
        instance: &SpectreInstance,
        line: usize,
    ) -> Result<&str, SpectreModelAdapterError> {
        self.harmonic_balance
            .iter()
            .rev()
            .find(|(hb_line, _)| *hb_line < line)
            .map(|(_, harmonics)| harmonics.as_str())
            .ok_or_else(|| {
                error(
                    line,
                    format!(
                        "{} follows no hb analysis in this file; it is solved around the \
                         harmonic-balance steady state of the hb before it",
                        describe(instance)
                    ),
                )
            })
    }

    /// Whether the `pss` a `pac` or `pnoise` at `line` follows solves an
    /// oscillator.
    fn follows_an_oscillator(&self, line: usize) -> bool {
        self.shooting
            .iter()
            .rev()
            .find(|(pss_line, _)| *pss_line < line)
            .is_some_and(|(_, oscillator)| *oscillator)
    }

    /// The harmonics the first tone of the `hb` at `line`, which keeps
    /// `harmonics`, needs for the `hbac` and `hbnoise` statements after it:
    /// twice the widest sideband bound they read, which is their own
    /// `maxsideband=` up to `harmonics`, or `harmonics` when they give none.
    /// `None` when none follows it, or a count is not a plain number.
    fn harmonics_for_sidebands(&self, line: usize, harmonics: &str) -> Option<u64> {
        let kept = integer(harmonics)?;
        let next = self
            .harmonic_balance
            .iter()
            .map(|(hb_line, _)| *hb_line)
            .filter(|hb_line| *hb_line > line)
            .min()
            .unwrap_or(usize::MAX);
        let mut widest: Option<u64> = None;
        for (_, bound) in self
            .harmonic_balance_sidebands
            .iter()
            .filter(|(analysis_line, _)| (line + 1..next).contains(analysis_line))
        {
            let sidebands = match bound {
                Some(bound) => integer(bound)?.min(kept),
                None => kept,
            };
            widest = Some(widest.map_or(sidebands, |widest| widest.max(sidebands)));
        }
        widest.map(|sidebands| sidebands.saturating_mul(2))
    }
}

/// `value` as a count, when it is written as one.
fn integer(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

/// Take off a source the parameters only a periodic analysis reads. They
/// were recorded into [`PeriodicSymbols`] before any statement lowered, and
/// the analysis that reads them refuses what it cannot honour; a deck with
/// no such analysis never reads them, in Spectre or here.
pub(super) fn take_source_parameters(parameters: &mut Vec<SpectreModelAssignment>) {
    for name in ["pacmag", "pacphase", "fundname"] {
        let _ = take_assignment(parameters, name);
    }
}

/// Lower `pss` to `.PSS`.
///
/// Without terminals the circuit is driven, at the period `fund=` or
/// `period=` states. With `(p)` or `(p 0)` it is an oscillator whose period
/// is detected on `p`, and `fund=` or `period=` only seeds the search.
pub(super) fn lower_spectre_pss(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let oscillator = match instance.nodes.as_slice() {
        [] => None,
        [node] => Some(node),
        [node, reference] if reference == "0" => Some(node),
        [node, reference] => {
            return Err(error(
                line,
                format!(
                    "{} detects its oscillation between '{node}' and '{reference}'; RSpice's .PSS \
                     detects the period on one node against ground, so name it as '({node} 0)'",
                    describe(instance)
                ),
            ));
        }
        nodes => {
            return Err(error(
                line,
                format!(
                    "{} names {} nodes; an oscillator names one node, or a node and ground",
                    describe(instance),
                    nodes.len()
                ),
            ));
        }
    };
    let fund = take_assignment(parameters, "fund").map(|assignment| assignment.value);
    let period = take_assignment(parameters, "period").map(|assignment| assignment.value);
    let mut card = String::from(".PSS");
    match (fund, period) {
        (Some(_), Some(_)) => {
            return Err(error(
                line,
                format!(
                    "{} gives both fund= and period=, which state one period; give one",
                    describe(instance)
                ),
            ));
        }
        (None, None) => {
            return Err(error(
                line,
                format!("{} requires fund= or period=", describe(instance)),
            ));
        }
        (Some(fund), None) => card.push_str(&format!(" FUND={}", card_value(&fund))),
        // An oscillator's period is a seed, which `.PSS` takes as a period.
        (None, Some(period)) if oscillator.is_some() => {
            card.push_str(&format!(" PERIODGUESS={}", card_value(&period)));
        }
        // A driven period is exact, which `.PSS` takes as a frequency.
        (None, Some(period)) => card.push_str(&format!(" FUND={{1/({period})}}")),
    }
    if let Some(node) = oscillator {
        card.push_str(&format!(" OSCNODE={node}"));
    }
    if let Some(harmonics) = take_assignment(parameters, "harms") {
        card.push_str(&format!(" HARMS={}", card_value(&harmonics.value)));
    }
    if let Some(tstab) = take_assignment(parameters, "tstab") {
        card.push_str(&format!(" TSTAB={}", card_value(&tstab.value)));
    }
    Ok(card)
}

/// Lower `hb` to `.HB`.
///
/// Each tone is a fundamental `funds=` names, at the frequency of the sources
/// declaring it with `fundname=`, or a frequency `fundfreqs=` lists. When
/// both are given they pair by position. `maxharms=` gives each tone's
/// harmonics.
pub(super) fn lower_spectre_hb(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    if !instance.nodes.is_empty() {
        return Err(error(
            line,
            format!(
                "{} names oscillator nodes; RSpice's harmonic balance solves driven circuits, \
                 so analyse an oscillator with pss and its nodes instead",
                describe(instance)
            ),
        ));
    }
    let tones = hb_tones(instance, &symbols.periodic, parameters, line)?;
    let mut harmonics = match take_assignment(parameters, "maxharms") {
        Some(assignment) => {
            let harmonics = spectre_array(&assignment.value);
            if harmonics.len() != tones.len() {
                return Err(error(
                    line,
                    format!(
                        "{} lists {} in maxharms= for {}; give one for each",
                        describe(instance),
                        counted(harmonics.len(), "harmonic count", "harmonic counts"),
                        counted(tones.len(), "fundamental", "fundamentals")
                    ),
                ));
            }
            harmonics
        }
        None => vec![
            default_harmonics(tones.len())
                .expect("hb_tones returns at least one tone")
                .to_owned();
            tones.len()
        ],
    };
    // Keep the harmonics the `hbac` and `hbnoise` after this `hb` read their
    // sidebands off.
    if let Some(first) = harmonics.first_mut()
        && let Some(needed) = symbols.periodic.harmonics_for_sidebands(line, first)
        && integer(first).is_some_and(|kept| kept < needed)
    {
        *first = needed.to_string();
    }

    let mut card = String::from(".HB");
    for (frequency, _) in &tones {
        card.push(' ');
        card.push_str(&card_value(frequency));
    }
    card.push_str(" HARMS=");
    card.push_str(
        &harmonics
            .iter()
            .map(|count| card_value(count))
            .collect::<Vec<_>>()
            .join(","),
    );
    for (index, (_, source)) in tones.iter().enumerate() {
        if let Some(source) = source {
            card.push_str(&format!(" SOURCE{}={source}", index + 1));
        }
    }
    Ok(card)
}

/// The tones of an `hb`: each one's frequency, and the source it drives when
/// one source alone declares its fundamental.
fn hb_tones(
    instance: &SpectreInstance,
    periodic: &PeriodicSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<Vec<(String, Option<String>)>, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let names = take_assignment(parameters, "funds").map(|names| {
        spectre_array(&names.value)
            .iter()
            .map(|name| unquoted(name).to_owned())
            .collect::<Vec<_>>()
    });
    let frequencies = take_assignment(parameters, "fundfreqs")
        .map(|frequencies| spectre_array(&frequencies.value));
    if let (Some(names), Some(frequencies)) = (&names, &frequencies)
        && names.len() != frequencies.len()
    {
        return Err(error(
            line,
            format!(
                "{analysis} names {} in funds= and {} in fundfreqs=; they pair by \
                 position, so give as many of each",
                counted(names.len(), "fundamental", "fundamentals"),
                counted(frequencies.len(), "frequency", "frequencies")
            ),
        ));
    }
    let Some(names) = names else {
        return match frequencies {
            Some(frequencies) if !frequencies.is_empty() => Ok(frequencies
                .into_iter()
                .map(|frequency| (frequency, None))
                .collect()),
            _ => Err(error(
                line,
                format!(
                    "{analysis} names no fundamental; give funds= naming the fundname= of its \
                     sources, or fundfreqs="
                ),
            )),
        };
    };
    if names.is_empty() {
        return Err(error(
            line,
            format!("{analysis} lists no fundamental in funds="),
        ));
    }
    // Spectre refuses a fundamental a source declares and the analysis
    // leaves out, so a deck that does that is not one Spectre runs.
    if let Some((fundamental, sources)) = periodic
        .fundamentals
        .iter()
        .find(|(fundamental, _)| !names.contains(fundamental))
    {
        return Err(error(
            line,
            format!(
                "source '{}' declares fundname=\"{fundamental}\", which {analysis} leaves out of \
                 funds=; list every fundamental the sources declare",
                sources[0].name
            ),
        ));
    }

    let mut tones = Vec::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        let sources = periodic
            .fundamentals
            .get(name)
            .map_or(&[][..], Vec::as_slice);
        if let Some(source) = sources.iter().find(|source| source.subcircuit.is_some()) {
            return Err(error(
                line,
                format!(
                    "source '{}' inside subcircuit '{}' declares fundamental '{name}'; RSpice binds \
                     a harmonic-balance tone to a source at the top of the deck",
                    source.name,
                    source.subcircuit.as_deref().unwrap_or_default()
                ),
            ));
        }
        let frequency = match frequencies.as_ref().map(|frequencies| &frequencies[index]) {
            Some(frequency) => frequency.clone(),
            None => fundamental_frequency(&analysis, name, sources, line)?,
        };
        let source = match sources {
            [source] => Some(source.canonical.clone()),
            _ => None,
        };
        tones.push((frequency, source));
    }
    Ok(tones)
}

/// The frequency of a fundamental, read from the sources declaring it.
fn fundamental_frequency(
    analysis: &str,
    fundamental: &str,
    sources: &[FundamentalSource],
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let Some(first) = sources.first() else {
        return Err(error(
            line,
            format!(
                "{analysis} names fundamental '{fundamental}' in funds=, and no source in this \
                 file declares it with fundname=; declare it on its source, or give fundfreqs="
            ),
        ));
    };
    let frequency = |source: &FundamentalSource| {
        source.frequency.clone().ok_or_else(|| {
            error(
                line,
                format!(
                    "source '{}' declares fundamental '{fundamental}' but gives no freq=; RSpice \
                     reads a fundamental's frequency from its sources' freq=",
                    source.name
                ),
            )
        })
    };
    let expected = frequency(first)?;
    for source in &sources[1..] {
        let other = frequency(source)?;
        if other != expected {
            return Err(error(
                line,
                format!(
                    "sources '{}' and '{}' declare fundamental '{fundamental}' at freq={expected} \
                     and freq={other}; RSpice reads one frequency for each fundamental, so give \
                     them the same freq=, or give the frequency in fundfreqs=",
                    first.name, source.name
                ),
            ));
        }
    }
    Ok(expected)
}

/// Lower `pac` (around a `pss`) or `hbac` (around an `hb`) to `.PAC`.
///
/// Spectre's analysis names neither its input nor its output: it drives the
/// source carrying `pacmag=` and reports every node, which is the `.PAC` card
/// with `INPUT=` and no `OUT=`.
pub(super) fn lower_spectre_periodic_ac(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
) -> Result<String, SpectreModelAdapterError> {
    require_no_nodes(instance, line)?;
    let start = required_assignment(parameters, "start", line, instance)?;
    let stop = required_assignment(parameters, "stop", line, instance)?;
    let (variation, points) = spectre_frequency_variation(instance, parameters, line)?;
    let drive = symbols.periodic.drive(instance, line)?;
    let max_sideband = max_sideband(instance, symbols, parameters, line, carrier)?;
    let mut card = format!(
        ".PAC {variation} {} {} {} INPUT={} PACMAG={} MAXSIDEBAND={}",
        card_value(&points),
        card_value(&start),
        card_value(&stop),
        drive.canonical,
        card_value(&drive.magnitude),
        card_value(&max_sideband),
    );
    let oscillator = carrier == Carrier::Shooting && symbols.periodic.follows_an_oscillator(line);
    if let Some(harmonic) = relative_harmonic(instance, parameters, line, carrier, oscillator)? {
        card.push_str(&format!(
            " SWEEPTYPE=RELATIVE RELHARMNUM={}",
            card_value(&harmonic)
        ));
    }
    card.push_str(&format!(" FROM={}", carrier.selector()));
    Ok(card)
}

/// Lower `pnoise` (around a `pss`) or `hbnoise` (around an `hb`) to
/// `.PNOISE`.
///
/// The output is the analysis's node or node pair. `iprobe=` refers the noise
/// to that source, at the input sideband `refsideband=` names. A relative
/// sweep reads the noise at the swept offset from a harmonic, which is the
/// output sideband `.PNOISE` names.
pub(super) fn lower_spectre_periodic_noise(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let probe = take_assignment(parameters, "oprobe");
    let output = match (instance.nodes.as_slice(), probe) {
        // A pair referred to ground is the node's own voltage, the form
        // the engine reads.
        ([node], None) => format!("V({node})"),
        ([node, reference], None) if reference == "0" => format!("V({node})"),
        ([node, reference], None) => format!("V({node},{reference})"),
        ([], Some(probe)) => {
            return Err(error(
                line,
                format!(
                    "{analysis} measures the noise of oprobe='{}'; RSpice's .PNOISE measures a \
                     node voltage, so name the output as '{} (p n) {} ...'",
                    probe.value, instance.name, instance.master
                ),
            ));
        }
        ([], None) => {
            return Err(error(
                line,
                format!(
                    "{analysis} names no output: give its node or node pair as '{} (p n) {} ...'",
                    instance.name, instance.master
                ),
            ));
        }
        (_, Some(_)) => {
            return Err(error(
                line,
                format!("{analysis} names both a node list and oprobe=; it measures one output"),
            ));
        }
        (nodes, None) => {
            return Err(error(
                line,
                format!(
                    "{analysis} names {} nodes; its output is one node or a node pair",
                    nodes.len()
                ),
            ));
        }
    };
    let start = required_assignment(parameters, "start", line, instance)?;
    let stop = required_assignment(parameters, "stop", line, instance)?;
    let (variation, points) = spectre_frequency_variation(instance, parameters, line)?;
    if let Some(kind) = take_assignment(parameters, "noisetype")
        .filter(|kind| !unquoted(&kind.value).eq_ignore_ascii_case("timeaverage"))
    {
        return Err(error(
            line,
            format!(
                "{analysis} asks for noisetype={}; RSpice reads a Spectre deck's time-averaged \
                 noise only",
                kind.value
            ),
        ));
    }
    let max_sideband = max_sideband(instance, symbols, parameters, line, carrier)?;
    let mut card = format!(
        ".PNOISE {variation} {} {} {} OUT={output} MAXSIDEBAND={}",
        card_value(&points),
        card_value(&start),
        card_value(&stop),
        card_value(&max_sideband),
    );
    let oscillator = carrier == Carrier::Shooting && symbols.periodic.follows_an_oscillator(line);
    let harmonic = relative_harmonic(instance, parameters, line, carrier, oscillator)?;
    // The output sideband `.PNOISE` names. Around an oscillator RSpice reads
    // the noise at offsets from the first harmonic, which is the one relative
    // sweep an oscillator's noise takes there.
    let output_sideband = match (oscillator, harmonic) {
        (false, harmonic) => harmonic,
        (true, Some(harmonic)) if integer(&harmonic) == Some(1) => None,
        (true, Some(harmonic)) => {
            return Err(error(
                line,
                format!(
                    "{analysis} sweeps relative to harmonic {harmonic} of an oscillator; RSpice \
                     reads an oscillator's noise at offsets from its first harmonic, so give \
                     relharmnum=1"
                ),
            ));
        }
        (true, None) => {
            return Err(error(
                line,
                format!(
                    "{analysis} sweeps absolute frequencies around an oscillator; RSpice reads \
                     an oscillator's noise at offsets from its first harmonic, so give \
                     sweeptype=relative relharmnum=1, Spectre's default there"
                ),
            ));
        }
    };
    let input = take_assignment(parameters, "iprobe");
    let input_sideband = take_assignment(parameters, "refsideband");
    match (input, input_sideband) {
        (Some(input), sideband) => {
            let source = symbols
                .sources
                .get(&input.value.to_ascii_lowercase())
                .ok_or_else(|| {
                    error(
                        line,
                        format!(
                            "{analysis} names iprobe='{}', which is not an independent source \
                             declared in this file; RSpice refers noise to a source",
                            input.value
                        ),
                    )
                })?;
            card.push_str(&format!(" INPUT={source}"));
            if let Some(sideband) = sideband {
                let sideband = one_value(
                    &analysis,
                    "refsideband",
                    &sideband.value,
                    ("sideband", "sidebands"),
                    line,
                )?;
                // Spectre counts `refsideband=` from the output frequency,
                // and `.PNOISE` counts both sidebands from the swept offset.
                let sideband = match &output_sideband {
                    Some(output_sideband) => sideband_sum(output_sideband, &sideband),
                    None => sideband,
                };
                card.push_str(&format!(" INPUTSIDEBAND={}", card_value(&sideband)));
            }
        }
        (None, Some(_)) => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives refsideband=, the input sideband of input-referred noise, \
                     without iprobe= naming the input"
                ),
            ));
        }
        (None, None) => {}
    }
    if let Some(harmonic) = output_sideband {
        card.push_str(&format!(" OUTSIDEBAND={}", card_value(&harmonic)));
    }
    card.push_str(&format!(" FROM={}", carrier.selector()));
    Ok(card)
}

/// The sideband bound an analysis reports: its own `maxsideband=`, or
/// Spectre's default for its carrier.
fn max_sideband(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
) -> Result<String, SpectreModelAdapterError> {
    let bound = take_assignment(parameters, "maxsideband").map(|bound| bound.value);
    match (carrier, bound) {
        (Carrier::Shooting, Some(bound)) => Ok(bound),
        (Carrier::Shooting, None) => Ok(SHOOTING_DEFAULT_MAX_SIDEBAND.to_owned()),
        (Carrier::HarmonicBalance, bound) => {
            let harmonics = symbols.periodic.preceding_harmonics(instance, line)?;
            // Spectre reads no more sidebands than the `hb` keeps harmonics.
            Ok(match bound {
                Some(bound)
                    if integer(&bound)
                        .zip(integer(harmonics))
                        .is_some_and(|(bound, harmonics)| bound > harmonics) =>
                {
                    harmonics.to_owned()
                }
                Some(bound) => bound,
                None => harmonics.to_owned(),
            })
        }
    }
}

/// The harmonic a relative sweep counts from, or `None` for an absolute
/// sweep. A harmonic-balance analysis may spell it `relharmvec=[k]`.
///
/// Spectre's sweep type defaults to `unspecified`, which sweeps relative to
/// the first harmonic around an `oscillator`, whose frequency is not known
/// until it is solved, and absolute frequencies otherwise.
fn relative_harmonic(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
    oscillator: bool,
) -> Result<Option<String>, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let sweep = take_assignment(parameters, "sweeptype").map(|sweep| sweep.value);
    let number = take_assignment(parameters, "relharmnum");
    let vector = match carrier {
        Carrier::HarmonicBalance => take_assignment(parameters, "relharmvec"),
        Carrier::Shooting => None,
    };
    let harmonic = match (number, vector) {
        (Some(_), Some(_)) => {
            return Err(error(
                line,
                format!("{analysis} gives both relharmnum= and relharmvec=; give one"),
            ));
        }
        (Some(number), None) => Some(number.value),
        (None, Some(vector)) => Some(one_value(
            &analysis,
            "relharmvec",
            &vector.value,
            ("harmonic", "harmonics"),
            line,
        )?),
        (None, None) => None,
    };
    let relative = match sweep.as_deref().map(unquoted) {
        None => oscillator,
        Some(sweep) if sweep.eq_ignore_ascii_case("unspecified") => oscillator,
        Some(sweep) if sweep.eq_ignore_ascii_case("absolute") => false,
        Some(sweep) if sweep.eq_ignore_ascii_case("relative") => true,
        Some(sweep) => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives sweeptype={sweep}; RSpice reads absolute, relative or \
                     unspecified"
                ),
            ));
        }
    };
    match (relative, harmonic) {
        (true, harmonic) => Ok(Some(harmonic.unwrap_or_else(|| "1".to_owned()))),
        (false, None) => Ok(None),
        (false, Some(_)) => Err(error(
            line,
            format!(
                "{analysis} names the harmonic of a relative sweep for an absolute one; set \
                 sweeptype=relative, or remove the harmonic"
            ),
        )),
    }
}

/// `count` and the noun that agrees with it: "1 fundamental", "2 fundamentals".
fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The one value a scalar or a one-element vector names: a harmonic or a
/// sideband of the first fundamental, as `one` and `many` call it.
fn one_value(
    analysis: &str,
    parameter: &str,
    value: &str,
    (one, many): (&str, &str),
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    match <[String; 1]>::try_from(spectre_array(value)) {
        Ok([value]) => Ok(value),
        Err(values) => Err(error(
            line,
            format!(
                "{analysis} gives {parameter}={value}, {}; RSpice reads one {one} of the first \
                 fundamental",
                counted(values.len(), one, many)
            ),
        )),
    }
}

/// `a + b`, as a number when both are written as one, else as an expression.
fn sideband_sum(a: &str, b: &str) -> String {
    match (a.trim().parse::<i64>(), b.trim().parse::<i64>()) {
        (Ok(a), Ok(b)) => a.saturating_add(b).to_string(),
        _ => format!("({a})+({b})"),
    }
}

/// Spectre's harmonic count for each tone of an `hb` with `tones` tones that
/// does not say, or `None` when it names no tone.
fn default_harmonics(tones: usize) -> Option<&'static str> {
    match tones {
        0 => None,
        1 => Some(ONE_TONE_DEFAULT_HARMONICS),
        _ => Some(MULTI_TONE_DEFAULT_HARMONICS),
    }
}

/// How a refusal names the statement: `Spectre pac analysis 'pac1'`.
fn describe(instance: &SpectreInstance) -> String {
    format!("Spectre {} analysis '{}'", instance.master, instance.name)
}

/// The elements of a Spectre array value, `[a b c]`, each without the
/// parentheses a netlister may write around it (`fundfreqs=[(1G)]`). A
/// value without brackets is one element.
fn spectre_array(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(trimmed);
    let mut elements = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote = None;
    for character in inner.chars() {
        match (quote, character) {
            (Some(open), _) => {
                current.push(character);
                if character == open {
                    quote = None;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(character);
                current.push(character);
            }
            (None, '(') => {
                depth += 1;
                current.push(character);
            }
            (None, ')') => {
                depth = depth.saturating_sub(1);
                current.push(character);
            }
            (None, character) if depth == 0 && (character.is_whitespace() || character == ',') => {
                if !current.is_empty() {
                    elements.push(std::mem::take(&mut current));
                }
            }
            (None, _) => current.push(character),
        }
    }
    if !current.is_empty() {
        elements.push(current);
    }
    elements
        .into_iter()
        .map(|element| {
            match element
                .strip_prefix('(')
                .and_then(|inner| inner.strip_suffix(')'))
            {
                Some(inner) => inner.trim().to_owned(),
                None => element,
            }
        })
        .collect()
}

/// A Spectre string value without its quotes.
fn unquoted(value: &str) -> &str {
    let value = value.trim();
    ['"', '\'']
        .iter()
        .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
        .unwrap_or(value)
}

/// Whether a lowered value is the number zero.
fn is_literal_zero(value: &str) -> bool {
    value
        .trim()
        .parse::<f64>()
        .is_ok_and(|number| number == 0.0)
}

/// Names as a refusal lists them: `'V1' and 'V2'`, or `'V1', 'V2' and 'V3'`.
fn quoted_list<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names = names.map(|name| format!("'{name}'")).collect::<Vec<_>>();
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}
