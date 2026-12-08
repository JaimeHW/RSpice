//! Spectre's periodic steady-state analyses and the small-signal analyses
//! around them, lowered onto the dot cards RSpice runs: `pss` onto `.PSS`,
//! a one-tone `hb` onto `.HB`, `pac` and `hbac` onto `.PAC`, and `pnoise` and
//! `hbnoise` onto `.PNOISE`.
//!
//! An `hb` of several tones is quasi-periodic in Spectre: each tone keeps its
//! own phase and its own harmonics. It lowers onto `.QPSS`, which solves it
//! the same way, and the `hbac` and `hbnoise` after it lower onto `.QPAC` and
//! `.QPNOISE`. Those number a sideband as Spectre does there, as a vector of
//! one harmonic per tone: the first tone's within `maxsideband`, and every
//! other tone's within its `maxharms`. Spectre's own quasi-periodic
//! analyses, `qpss` and those after it, lower onto the same cards; the
//! `quasi` module says how.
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
//! truncated. A count Spectre gives as a parameter is carried as an
//! expression, so the doubling and the bound hold for whatever value the
//! parameter takes.
//!
//! Around an oscillator, RSpice reads periodic noise as phase noise: the
//! carrier-normalized single-sideband spectrum L(f) in dBc/Hz, and the noise
//! that puts on the output in V²/Hz. Spectre's oscillator `pnoise` reports
//! that output noise with its amplitude part added. RSpice leaves the
//! amplitude part out, so it refuses a deck that asks for the amplitude part
//! alone (`noiseout=am`), and an `iprobe=`, since an oscillator has no input
//! to refer its noise to.

use std::collections::BTreeMap;

mod quasi;
mod scattering;
#[cfg(test)]
mod tests;

pub(super) use quasi::{
    lower_spectre_qpac, lower_spectre_qpnoise, lower_spectre_qpsp, lower_spectre_qpss,
    lower_spectre_qpxf,
};
pub(super) use scattering::lower_spectre_periodic_scattering;

use super::values::card_value;
use super::{
    SpectreInstance, SpectreModelAdapterError, SpectreModelAssignment, SpectreSymbols, error,
    require_no_nodes, required_assignment, spectre_frequency_variation, take_assignment,
};
use crate::netlist::lexer::parse_spice_value_complete;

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

/// Harmonics each tone of a `qpss` keeps when it does not say.
const QUASI_PERIODIC_DEFAULT_HARMONICS: &str = "1";

/// The first tone's sidebands a `qpac`, `qpnoise` or `qpxf` reads when it
/// gives no `clockmaxharm=`.
const DEFAULT_CLOCK_MAX_HARMONIC: &str = "7";

/// A source carrying `pacmag=`: one a Spectre `pac` or `hbac` drives.
#[derive(Debug)]
struct PeriodicDrive {
    /// The instance name as the deck writes it.
    name: String,
    /// The canonical card the source lowers to.
    canonical: String,
    magnitude: String,
    phase: Option<SpectreModelAssignment>,
    /// The subcircuit that declares the source, if one does.
    subcircuit: Option<String>,
}

/// A source naming its harmonic-balance fundamental with `fundname=`, or a
/// two-tone sine naming its second tone's with `fundname2=`.
#[derive(Debug)]
struct FundamentalSource {
    name: String,
    canonical: String,
    /// The parameter that names the fundamental: `fundname` or `fundname2`.
    naming: &'static str,
    /// The parameter giving the tone's frequency: `freq` or `freq2`.
    frequency_parameter: &'static str,
    frequency: Option<SpectreModelAssignment>,
    subcircuit: Option<String>,
}

/// One `hb` statement, as the analyses after it read it.
#[derive(Debug)]
struct HarmonicBalanceRecord {
    line: usize,
    /// The harmonics each tone keeps, as written or by Spectre's default.
    /// The first tone's is how many sidebands an `hbac` or `hbnoise` after
    /// it reports when it does not say.
    harmonics: Vec<String>,
}

impl HarmonicBalanceRecord {
    /// Whether it solves several tones, and so lowers onto `.QPSS`.
    fn quasi_periodic(&self) -> bool {
        self.harmonics.len() > 1
    }
}

/// What a Spectre source says about periodic analysis, and what each `hb`
/// keeps, read before any statement lowers.
#[derive(Debug, Default)]
pub(super) struct PeriodicSymbols {
    /// Every source carrying a `pacmag=` that is not zero, in deck order.
    drives: Vec<PeriodicDrive>,
    /// Each fundamental name, exactly as written, with the sources naming it.
    fundamentals: BTreeMap<String, Vec<FundamentalSource>>,
    /// Each `hb` statement, in deck order.
    harmonic_balance: Vec<HarmonicBalanceRecord>,
    /// Each `hbac`, `hbnoise` or `hbxf` statement's line with the widest
    /// sideband it bounds itself to, if it gives one: what the `hb` before it
    /// must keep harmonics for.
    harmonic_balance_sidebands: Vec<(usize, Option<String>)>,
    /// Each `pss` statement's line, and whether it solves an oscillator.
    shooting: Vec<(usize, bool)>,
    /// Each `qpss` statement, with the harmonics each tone keeps as written
    /// or by Spectre's default, in deck order.
    quasi_periodic: Vec<HarmonicBalanceRecord>,
    /// Each `qpac`, `qpnoise` or `qpxf` statement's line with the first
    /// tone's sidebands it reads, its `clockmaxharm=`: what the `qpss`
    /// before it must keep harmonics for.
    quasi_periodic_sidebands: Vec<(usize, String)>,
}

impl PeriodicSymbols {
    /// Record what a `port` declares for periodic analysis. Its levels are
    /// what it puts across a load equal to its resistance, so the source
    /// behind the resistance drives twice its `pacmag=`.
    pub(super) fn record_port(
        &mut self,
        instance: &SpectreInstance,
        canonical: &str,
        subcircuit: Option<&str>,
    ) {
        let drives = self.drives.len();
        self.record_source(instance, canonical, subcircuit);
        for drive in &mut self.drives[drives..] {
            drive.magnitude = super::ports::doubled(&drive.magnitude);
        }
    }

    /// Record what one independent source declares for periodic analysis.
    pub(super) fn record_source(
        &mut self,
        instance: &SpectreInstance,
        canonical: &str,
        subcircuit: Option<&str>,
    ) {
        let assignment = |name: &str| {
            instance
                .parameters
                .iter()
                .find(|assignment| assignment.name.eq_ignore_ascii_case(name))
                .cloned()
        };
        let parameter = |name: &str| assignment(name).map(|assignment| assignment.value);
        if let Some(magnitude) = parameter("pacmag").filter(|value| !is_literal_zero(value)) {
            self.drives.push(PeriodicDrive {
                name: instance.name.clone(),
                canonical: canonical.to_owned(),
                magnitude,
                phase: assignment("pacphase"),
                subcircuit: subcircuit.map(str::to_owned),
            });
        }
        for (naming, frequency_parameter) in [("fundname", "freq"), ("fundname2", "freq2")] {
            if let Some(fundamental) = parameter(naming) {
                self.fundamentals
                    .entry(unquoted(&fundamental).to_owned())
                    .or_default()
                    .push(FundamentalSource {
                        name: instance.name.clone(),
                        canonical: canonical.to_owned(),
                        naming,
                        frequency_parameter,
                        frequency: assignment(frequency_parameter),
                        subcircuit: subcircuit.map(str::to_owned),
                    });
            }
        }
    }

    /// Record what a periodic analysis says that another one reads: an
    /// `hb`'s harmonic count, an `hbac`'s, `hbnoise`'s, `hbsp`'s or `hbxf`'s sideband
    /// bound, and whether a `pss` solves an oscillator.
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
            "hbac" | "hbnoise" | "hbsp" => {
                self.harmonic_balance_sidebands
                    .push((line, parameter("maxsideband")));
                return;
            }
            // An `hbxf` that lists its sidebands reads out to the farthest.
            // A list written with parameters counts as no bound, so the `hb`
            // keeps harmonics for every sideband it can read.
            "hbxf" => {
                let listed = parameter("sidevec").and_then(|sidebands| {
                    spectre_array(&sidebands)
                        .iter()
                        .map(|sideband| sideband.trim().parse::<i64>().ok())
                        .collect::<Option<Vec<_>>>()?
                        .into_iter()
                        .map(i64::unsigned_abs)
                        .max()
                        .map(|widest| widest.to_string())
                });
                self.harmonic_balance_sidebands
                    .push((line, parameter("maxsideband").or(listed)));
                return;
            }
            // Terminals make a `pss` an oscillator; `lower_spectre_pss`
            // refuses the node lists it cannot read.
            "pss" => {
                self.shooting.push((line, !instance.nodes.is_empty()));
                return;
            }
            "qpss" => {
                let tones = parameter("funds").map_or(0, |tones| spectre_array(&tones).len());
                let harmonics = parameter("maxharms").map_or_else(
                    || vec![QUASI_PERIODIC_DEFAULT_HARMONICS.to_owned(); tones],
                    |harmonics| spectre_array(&harmonics),
                );
                if !harmonics.is_empty() {
                    self.quasi_periodic
                        .push(HarmonicBalanceRecord { line, harmonics });
                }
                return;
            }
            "qpac" | "qpnoise" | "qpxf" => {
                self.quasi_periodic_sidebands.push((
                    line,
                    parameter("clockmaxharm")
                        .unwrap_or_else(|| DEFAULT_CLOCK_MAX_HARMONIC.to_owned()),
                ));
                return;
            }
            // A qpsp's noise reads the large tone out to its clockmaxharm=;
            // its S-parameters need no more than the qpss keeps.
            "qpsp" => {
                let quiet = parameter("donoise")
                    .is_some_and(|donoise| unquoted(&donoise).eq_ignore_ascii_case("no"))
                    && parameter("oprobe").is_none();
                if !quiet {
                    self.quasi_periodic_sidebands.push((
                        line,
                        parameter("clockmaxharm")
                            .unwrap_or_else(|| DEFAULT_CLOCK_MAX_HARMONIC.to_owned()),
                    ));
                }
                return;
            }
            _ => return,
        }
        let array = |name: &str| parameter(name).map(|value| spectre_array(&value));
        let tones = array("funds")
            .or_else(|| array("fundfreqs"))
            .map_or(0, |tones| tones.len());
        let harmonics = match array("maxharms") {
            Some(harmonics) => harmonics,
            None => default_harmonics(tones)
                .map(|harmonics| vec![harmonics.to_owned(); tones])
                .unwrap_or_default(),
        };
        if !harmonics.is_empty() {
            self.harmonic_balance
                .push(HarmonicBalanceRecord { line, harmonics });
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
        Ok(drive)
    }

    /// The `hb` an `hbac` or `hbnoise` at `line` follows.
    fn preceding_harmonic_balance(
        &self,
        instance: &SpectreInstance,
        line: usize,
    ) -> Result<&HarmonicBalanceRecord, SpectreModelAdapterError> {
        let hb = self
            .harmonic_balance
            .iter()
            .rev()
            .find(|hb| hb.line < line)
            .ok_or_else(|| {
                error(
                    line,
                    format!(
                        "{} follows no hb analysis in this file; it is solved around the \
                         harmonic-balance steady state of the hb before it",
                        describe(instance)
                    ),
                )
            })?;
        // Both lower onto `.QPSS`, and RSpice reads a quasi-periodic analysis
        // around the latest one.
        if hb.quasi_periodic()
            && let Some(qpss) = self
                .quasi_periodic
                .iter()
                .find(|qpss| hb.line < qpss.line && qpss.line < line)
        {
            return Err(error(
                line,
                format!(
                    "{} is solved around the several-tone hb at line {}, and the qpss at line {} \
                     comes between them; RSpice reads a quasi-periodic analysis around the latest \
                     quasi-periodic steady state, so move it before that qpss",
                    describe(instance),
                    hb.line,
                    qpss.line
                ),
            ));
        }
        Ok(hb)
    }

    /// Check that the `hb` an `hbstb` at `line` follows solves one tone,
    /// which `.STB FROM=HB` reads a loop gain around.
    pub(super) fn require_one_tone_harmonic_balance(
        &self,
        instance: &SpectreInstance,
        line: usize,
    ) -> Result<(), SpectreModelAdapterError> {
        let hb = self.preceding_harmonic_balance(instance, line)?;
        if hb.quasi_periodic() {
            return Err(error(
                line,
                format!(
                    "{} follows an hb of {}; RSpice reads a loop gain around the steady state of \
                     a one-tone hb, so give that hb one fundamental",
                    describe(instance),
                    counted(hb.harmonics.len(), "tone", "tones")
                ),
            ));
        }
        Ok(())
    }

    /// The `qpss` a `qpac`, `qpnoise`, `qpxf` or `qpsp` at `line` follows,
    /// keeping the harmonics `.QPSS` keeps for it: each tone's `maxharms`,
    /// and for the first tone, at least the widest `clockmaxharm` of the
    /// analyses that follow it. Spectre's `qpss` integrates its first tone
    /// in time, so its small-signal analyses read that tone's sidebands to
    /// any order, and `.QPSS` keeps them as harmonics.
    fn preceding_quasi_periodic(
        &self,
        instance: &SpectreInstance,
        line: usize,
    ) -> Result<HarmonicBalanceRecord, SpectreModelAdapterError> {
        let analysis = describe(instance);
        let Some(qpss) = self
            .quasi_periodic
            .iter()
            .rev()
            .find(|qpss| qpss.line < line)
        else {
            return Err(error(
                line,
                format!(
                    "{analysis} follows no qpss analysis in this file; it is solved around the \
                     quasi-periodic steady state of the qpss before it"
                ),
            ));
        };
        if let Some(hb) = self
            .harmonic_balance
            .iter()
            .find(|hb| hb.quasi_periodic() && qpss.line < hb.line && hb.line < line)
        {
            return Err(error(
                line,
                format!(
                    "{analysis} is solved around the qpss at line {}, and the several-tone hb at \
                     line {} comes between them; RSpice reads a quasi-periodic analysis around the \
                     latest quasi-periodic steady state, so move it before that hb",
                    qpss.line, hb.line
                ),
            ));
        }
        Ok(HarmonicBalanceRecord {
            line: qpss.line,
            harmonics: self.kept_quasi_periodic_harmonics(qpss.line, &qpss.harmonics),
        })
    }

    /// The harmonics `.QPSS` keeps for the `qpss` at `line`, which keeps
    /// `harmonics` in Spectre: the first tone's raised to the widest
    /// `clockmaxharm` of the analyses solved around it.
    fn kept_quasi_periodic_harmonics(&self, line: usize, harmonics: &[String]) -> Vec<String> {
        let next = self
            .quasi_periodic
            .iter()
            .map(|other| other.line)
            .chain(
                self.harmonic_balance
                    .iter()
                    .filter(|hb| hb.quasi_periodic())
                    .map(|hb| hb.line),
            )
            .filter(|other| *other > line)
            .min()
            .unwrap_or(usize::MAX);
        let mut kept = harmonics.to_vec();
        if let Some(first) = kept.first_mut() {
            let bounds = self
                .quasi_periodic_sidebands
                .iter()
                .filter(|(analysis_line, _)| (line + 1..next).contains(analysis_line))
                .map(|(_, bound)| bound.as_str());
            *first = widest(std::iter::once(first.as_str()).chain(bounds));
        }
        kept
    }

    /// Check that a `pstb` at `line` follows a `pss` of a driven circuit,
    /// which `.STB FROM=PSS` reads a loop gain around.
    pub(super) fn require_driven_shooting(
        &self,
        instance: &SpectreInstance,
        line: usize,
    ) -> Result<(), SpectreModelAdapterError> {
        let analysis = describe(instance);
        match self
            .shooting
            .iter()
            .rev()
            .find(|(pss_line, _)| *pss_line < line)
        {
            None => Err(error(
                line,
                format!(
                    "{analysis} follows no pss analysis in this file; it is solved around the \
                     periodic steady state of the pss before it"
                ),
            )),
            Some((pss_line, true)) => Err(error(
                line,
                format!(
                    "{analysis} follows the oscillator pss at line {pss_line}; RSpice reads a \
                     loop gain around the steady state of a driven circuit, so drive the \
                     circuit and remove the oscillator nodes from that pss"
                ),
            )),
            Some((_, false)) => Ok(()),
        }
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

    /// The harmonics a one-tone `hb` at `line`, which keeps `kept`, must keep
    /// instead for the `hbac` and `hbnoise` statements after it: twice the
    /// widest sideband bound they read, which is their own `maxsideband=` up
    /// to `kept`, or `kept` when they give none. `None` when `kept` already
    /// suffices or no such statement follows it. A count that is not a plain
    /// number makes the answer an expression, which the card evaluates.
    fn harmonics_for_sidebands(&self, line: usize, kept: &str) -> Option<String> {
        let next = self
            .harmonic_balance
            .iter()
            .map(|hb| hb.line)
            .filter(|hb_line| *hb_line > line)
            .min()
            .unwrap_or(usize::MAX);
        let bounds = self
            .harmonic_balance_sidebands
            .iter()
            .filter(|(analysis_line, _)| (line + 1..next).contains(analysis_line))
            .map(|(_, bound)| bound.as_deref())
            .collect::<Vec<_>>();
        if bounds.is_empty() {
            return None;
        }
        // One that gives no bound reads `kept` sidebands, the widest any
        // can read, so the rest do not matter.
        let Some(bounds) = bounds.into_iter().collect::<Option<Vec<_>>>() else {
            return Some(match integer(kept) {
                Some(kept) => kept.saturating_mul(2).to_string(),
                None => format!("2*{}", operand(kept)),
            });
        };
        let literal = bounds
            .iter()
            .map(|bound| integer(bound))
            .collect::<Option<Vec<_>>>()
            .zip(integer(kept));
        match literal {
            Some((bounds, kept)) => {
                let widest = bounds.into_iter().map(|bound| bound.min(kept)).max()?;
                let needed = widest.saturating_mul(2);
                (needed > kept).then(|| needed.to_string())
            }
            None => {
                let bounds = bounds
                    .iter()
                    .map(|bound| at_most(bound, kept))
                    .collect::<Vec<_>>();
                let widest = match bounds.as_slice() {
                    [bound] => operand(bound),
                    bounds => format!("max({})", bounds.join(",")),
                };
                Some(format!("max({},2*{widest})", operand(kept)))
            }
        }
    }
}

/// `value` as a count, when it is written as one.
fn integer(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

/// The largest of `counts`, as a number when each is written as one, else
/// as an expression the card evaluates.
fn widest<'a>(counts: impl Iterator<Item = &'a str>) -> String {
    let counts = counts.collect::<Vec<_>>();
    match counts
        .iter()
        .map(|count| integer(count))
        .collect::<Option<Vec<_>>>()
        .and_then(|counts| counts.into_iter().max())
    {
        Some(widest) => widest.to_string(),
        None => {
            let mut distinct = Vec::<&str>::new();
            for count in counts {
                if !distinct.iter().any(|seen| seen.trim() == count.trim()) {
                    distinct.push(count);
                }
            }
            match distinct.as_slice() {
                [one] => (*one).to_owned(),
                many => format!(
                    "max({})",
                    many.iter()
                        .map(|count| operand(count))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            }
        }
    }
}

/// Take off a source the parameters only a periodic analysis reads. They
/// were recorded into [`PeriodicSymbols`] before any statement lowered, and
/// the analysis that reads them refuses what it cannot honour; a deck with
/// no such analysis never reads them, in Spectre or here.
pub(super) fn take_source_parameters(parameters: &mut Vec<SpectreModelAssignment>) {
    for name in ["pacmag", "pacphase", "fundname", "fundname2"] {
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

/// Lower `hb` to `.HB`, or to `.QPSS` when it solves several tones.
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
    let frequencies = tones
        .iter()
        .map(|(frequency, _)| card_value(frequency))
        .collect::<Vec<_>>()
        .join(" ");
    if tones.len() > 1 {
        // `.QPSS` keeps each tone's phase apart, as Spectre does, and clocks
        // each source by its own frequency, so the card names no source. The
        // analyses after it read their sidebands off the lattice it keeps,
        // which is Spectre's.
        return Ok(format!(
            ".QPSS {frequencies} HARMS={}",
            tuple_text(&harmonics)
        ));
    }

    // Keep the harmonics the `hbac` and `hbnoise` after this `hb` read their
    // sidebands off.
    if let Some(first) = harmonics.first_mut()
        && let Some(needed) = symbols.periodic.harmonics_for_sidebands(line, first)
    {
        *first = needed;
    }
    let mut card = format!(".HB {frequencies} HARMS={}", card_value(&harmonics[0]));
    if let Some((_, Some(source))) = tones.first() {
        card.push_str(&format!(" SOURCE1={source}"));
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
                "source '{}' declares {}=\"{fundamental}\", which {analysis} leaves out of \
                 funds=; list every fundamental the sources declare",
                sources[0].name, sources[0].naming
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
                    "source '{}' declares fundamental '{fundamental}' but gives no {}=; RSpice \
                     reads a fundamental's frequency from its sources' {}=",
                    source.name, source.frequency_parameter, source.frequency_parameter
                ),
            )
        })
    };
    let expected = frequency(first)?;
    for source in &sources[1..] {
        let other = frequency(source)?;
        let same = match (
            parse_spice_value_complete(&expected.value),
            parse_spice_value_complete(&other.value),
        ) {
            (Ok(expected), Ok(other)) => expected == other,
            _ => expected.value.trim() == other.value.trim(),
        };
        if !same {
            return Err(error(
                line,
                format!(
                    "sources '{}' and '{}' declare fundamental '{fundamental}' at {}={} and \
                     {}={}; RSpice reads one frequency for each fundamental, so give them the \
                     same {}, or give the frequency in fundfreqs=",
                    first.name,
                    source.name,
                    first.frequency_parameter,
                    expected.written,
                    source.frequency_parameter,
                    other.written,
                    if first.frequency_parameter == source.frequency_parameter {
                        format!("{}=", first.frequency_parameter)
                    } else {
                        "frequency".to_owned()
                    }
                ),
            ));
        }
    }
    Ok(expected.value)
}

/// Lower `pac` (around a `pss`) or `hbac` (around an `hb`) to `.PAC`, or an
/// `hbac` around a several-tone `hb` to `.QPAC`.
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
    let sweep = frequency_sweep(instance, parameters, line)?;
    let drive = symbols.periodic.drive(instance, line)?;
    if carrier == Carrier::HarmonicBalance {
        let hb = symbols
            .periodic
            .preceding_harmonic_balance(instance, line)?;
        if hb.quasi_periodic() {
            let lattice = Lattice::around_harmonic_balance(hb, parameters);
            return lower_quasi_periodic_ac(instance, &lattice, drive, parameters, &sweep, line);
        }
    }
    if let Some(phase) = drive
        .phase
        .as_ref()
        .filter(|phase| !is_literal_zero(&phase.value))
    {
        return Err(error(
            line,
            format!(
                "{} drives source '{}' at pacphase={}; RSpice's .PAC drives its input at zero \
                 phase, so remove pacphase= or set it to 0",
                describe(instance),
                drive.name,
                phase.written
            ),
        ));
    }
    let max_sideband = max_sideband(instance, symbols, parameters, line, carrier)?;
    let mut card = format!(
        ".PAC {sweep} INPUT={} PACMAG={} MAXSIDEBAND={}",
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

/// A several-tone steady state, as a small-signal analysis around it reads
/// its sidebands: the first tone's within `first` of the analysis's center,
/// and every other tone's within the harmonics the steady state keeps.
struct Lattice {
    /// The harmonics `.QPSS` keeps for each tone.
    harmonics: Vec<String>,
    /// The statement that solves it, as a refusal names it: `hb` or `qpss`.
    master: &'static str,
    /// The same with its article: `an hb` or `a qpss`.
    named: &'static str,
    /// How far from its center the analysis reads the first tone's harmonic.
    first: String,
    /// The parameter that bounds `first`: `maxsideband` or `clockmaxharm`.
    bound: &'static str,
}

impl Lattice {
    /// The lattice an `hbac`, `hbnoise` or `hbxf` reads around a
    /// several-tone `hb`, bounding the first tone by its `maxsideband=`.
    fn around_harmonic_balance(
        hb: &HarmonicBalanceRecord,
        parameters: &mut Vec<SpectreModelAssignment>,
    ) -> Self {
        Self {
            harmonics: hb.harmonics.clone(),
            master: "hb",
            named: "an hb",
            first: first_tone_sidebands(parameters, hb),
            bound: "maxsideband",
        }
    }
}

/// Lower an `hbac` around a several-tone `hb`, or a `qpac` around a `qpss`,
/// to `.QPAC`.
///
/// The input is the source carrying `pacmag=`, at the swept frequency or at
/// its offset from the harmonic vector a relative sweep names. Every node is
/// reported at each sideband Spectre reports: the first tone's harmonic
/// within the lattice's bound of the input's, and every other tone's within
/// its harmonics.
fn lower_quasi_periodic_ac(
    instance: &SpectreInstance,
    lattice: &Lattice,
    drive: &PeriodicDrive,
    parameters: &mut Vec<SpectreModelAssignment>,
    sweep: &str,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let input = relative_tuple(instance, parameters, lattice, line)?;
    let input = input.unwrap_or_else(|| vec!["0".to_owned(); lattice.harmonics.len()]);
    let mut card = format!(
        ".QPAC {sweep} SOURCE={} INLATTICE={}",
        drive.canonical,
        tuple_text(&input)
    );
    if let Some((minimum, maximum)) = sideband_window(&input, &lattice.first, &lattice.harmonics) {
        card.push_str(&format!(
            " MINLATTICE={} MAXLATTICE={}",
            tuple_text(&minimum),
            tuple_text(&maximum)
        ));
    }
    card.push_str(&format!(" MAG={}", card_value(&drive.magnitude)));
    if let Some(phase) = drive
        .phase
        .as_ref()
        .filter(|phase| !is_literal_zero(&phase.value))
    {
        card.push_str(&format!(" PHASE={}", card_value(&phase.value)));
    }
    card.push_str(" FROM=QPSS");
    Ok(card)
}

/// Lower `pnoise` (around a `pss`) or `hbnoise` (around an `hb`) to
/// `.PNOISE`, or an `hbnoise` around a several-tone `hb` to `.QPNOISE`.
///
/// The output is the analysis's node or node pair. `iprobe=` refers the noise
/// to that source, at the input sideband `refsideband=` names, which Spectre
/// counts from the output frequency and takes as 0 when unsaid. A relative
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
    let output = noise_output(&analysis, instance, parameters, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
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
    check_reference_option(&analysis, parameters, line)?;
    let oscillator = carrier == Carrier::Shooting && symbols.periodic.follows_an_oscillator(line);
    check_noise_parts(&analysis, parameters, oscillator, line)?;
    let input = take_assignment(parameters, "iprobe");
    if oscillator && let Some(input) = &input {
        return Err(error(
            line,
            format!(
                "{analysis} names iprobe='{}' around an oscillator; an oscillator has no input to \
                 refer its noise to, so remove iprobe= and read its phase noise",
                input.written
            ),
        ));
    }
    let input = input
        .map(|input| noise_input(&analysis, symbols, &input.value, line))
        .transpose()?;
    let reference = noise_reference(&analysis, parameters, input.is_some(), line)?;
    if carrier == Carrier::HarmonicBalance {
        let hb = symbols
            .periodic
            .preceding_harmonic_balance(instance, line)?;
        if hb.quasi_periodic() {
            let ends = NoiseEnds {
                output,
                input,
                reference,
            };
            let lattice = Lattice::around_harmonic_balance(hb, parameters);
            return lower_quasi_periodic_noise(instance, &lattice, parameters, &sweep, ends, line);
        }
    }
    let max_sideband = max_sideband(instance, symbols, parameters, line, carrier)?;
    let mut card = format!(
        ".PNOISE {sweep} OUT={output} MAXSIDEBAND={}",
        card_value(&max_sideband),
    );
    let harmonic = relative_harmonic(instance, parameters, line, carrier, oscillator)?;
    // The output sideband `.PNOISE` names. Around an oscillator RSpice reads
    // phase noise at offsets from the first harmonic, which is the one
    // relative sweep an oscillator's noise takes there.
    let output_sideband = match (oscillator, harmonic) {
        (false, harmonic) => harmonic,
        (true, Some(harmonic)) if integer(&harmonic) == Some(1) => None,
        (true, Some(harmonic)) => {
            return Err(error(
                line,
                format!(
                    "{analysis} sweeps relative to harmonic {harmonic} of an oscillator; RSpice \
                     reads an oscillator's phase noise at offsets from its first harmonic, so \
                     give relharmnum=1"
                ),
            ));
        }
        (true, None) => {
            return Err(error(
                line,
                format!(
                    "{analysis} sweeps absolute frequencies around an oscillator; RSpice reads \
                     an oscillator's phase noise at offsets from its first harmonic, so give \
                     sweeptype=relative relharmnum=1, Spectre's default there"
                ),
            ));
        }
    };
    if let Some(source) = input {
        card.push_str(&format!(" INPUT={source}"));
        let reference = reference
            .map(|reference| {
                one_value(
                    &analysis,
                    "refsideband",
                    &reference.value,
                    ("sideband", "sidebands"),
                    line,
                )
            })
            .transpose()?;
        // Spectre counts `refsideband=` from the output frequency, and takes
        // it as 0 when unsaid; `.PNOISE` counts both sidebands from the swept
        // offset.
        let input_sideband = match (&output_sideband, reference) {
            (Some(output_sideband), Some(reference)) => {
                Some(sideband_sum(output_sideband, &reference))
            }
            (Some(output_sideband), None) => Some(output_sideband.clone()),
            (None, reference) => reference,
        };
        if let Some(sideband) = input_sideband {
            card.push_str(&format!(" INPUTSIDEBAND={}", card_value(&sideband)));
        }
    }
    if let Some(harmonic) = output_sideband {
        card.push_str(&format!(" OUTSIDEBAND={}", card_value(&harmonic)));
    }
    card.push_str(&format!(" FROM={}", carrier.selector()));
    Ok(card)
}

/// The output a noise analysis reads, and the source and sideband it refers
/// its noise to, if it does.
struct NoiseEnds {
    /// The output as the cards write it: `V(p)` or `V(p,n)`.
    output: String,
    /// The canonical name of the source `iprobe=` names.
    input: Option<String>,
    /// `refsideband=`, if it is given.
    reference: Option<SpectreModelAssignment>,
}

/// Lower an `hbnoise` around a several-tone `hb`, or a `qpnoise` around a
/// `qpss`, to `.QPNOISE`.
///
/// The output is read at the swept frequency, or at its offset from the
/// harmonic vector a relative sweep names. Noise is folded in from each
/// sideband Spectre folds it from: the first tone's harmonic within the
/// lattice's bound of the output's, and every other tone's within its
/// harmonics. `iprobe=` refers the noise to a source at the sideband vector
/// `refsideband=` names, counted from the output as Spectre counts it.
fn lower_quasi_periodic_noise(
    instance: &SpectreInstance,
    lattice: &Lattice,
    parameters: &mut Vec<SpectreModelAssignment>,
    sweep: &str,
    ends: NoiseEnds,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let tones = lattice.harmonics.len();
    let relative = relative_tuple(instance, parameters, lattice, line)?;
    let output = relative
        .clone()
        .unwrap_or_else(|| vec!["0".to_owned(); tones]);
    let mut card = format!(
        ".QPNOISE {sweep} OUT={} OUTLATTICE={}",
        ends.output,
        tuple_text(&output)
    );
    // A relative sweep's values are offsets from the output harmonic, which
    // `.QPNOISE` reads when its axis is anchored at the zero tuple; an
    // absolute sweep's are output frequencies, its own default.
    if relative.is_some() {
        card.push_str(" AXIS=OFFSET");
    }
    if let Some(source) = ends.input {
        let reference = match ends.reference {
            Some(reference) => {
                let sidebands = spectre_array(&reference.value);
                if sidebands.len() != tones {
                    return Err(error(
                        line,
                        format!(
                            "{analysis} gives refsideband={}, {}; the {} before it solves {}, \
                             so give one harmonic for each",
                            reference.written,
                            counted(sidebands.len(), "harmonic", "harmonics"),
                            lattice.master,
                            counted(tones, "tone", "tones")
                        ),
                    ));
                }
                sidebands
            }
            None => vec!["0".to_owned(); tones],
        };
        let input = output
            .iter()
            .zip(&reference)
            .map(|(output, reference)| sideband_sum(output, reference))
            .collect::<Vec<_>>();
        card.push_str(&format!(
            " SOURCE={source} INLATTICE={}",
            tuple_text(&input)
        ));
    }
    if let Some((minimum, maximum)) = sideband_window(&output, &lattice.first, &lattice.harmonics) {
        card.push_str(&format!(
            " MINLATTICE={} MAXLATTICE={}",
            tuple_text(&minimum),
            tuple_text(&maximum)
        ));
    }
    card.push_str(" FROM=QPSS");
    Ok(card)
}

/// The output a periodic noise analysis measures, as the cards write it:
/// its node, or its node pair.
fn noise_output(
    analysis: &str,
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let probe = take_assignment(parameters, "oprobe");
    match (instance.nodes.as_slice(), probe) {
        // A pair referred to ground is the node's own voltage, the form
        // the engine reads.
        ([node], None) => Ok(format!("V({node})")),
        ([node, reference], None) if reference == "0" => Ok(format!("V({node})")),
        ([node, reference], None) => Ok(format!("V({node},{reference})")),
        ([], Some(probe)) => Err(error(
            line,
            format!(
                "{analysis} measures the noise of oprobe='{}'; RSpice measures periodic noise at \
                 a node voltage, so name the output as '{} (p n) {} ...'",
                probe.value, instance.name, instance.master
            ),
        )),
        ([], None) => Err(error(
            line,
            format!(
                "{analysis} names no output: give its node or node pair as '{} (p n) {} ...'",
                instance.name, instance.master
            ),
        )),
        (_, Some(_)) => Err(error(
            line,
            format!("{analysis} names both a node list and oprobe=; it measures one output"),
        )),
        (nodes, None) => Err(error(
            line,
            format!(
                "{analysis} names {} nodes; its output is one node or a node pair",
                nodes.len()
            ),
        )),
    }
}

/// Check that `refsidebandoption=` reads `refsideband=` as one sideband,
/// Spectre's `individual` and its default.
fn check_reference_option(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<(), SpectreModelAdapterError> {
    match take_assignment(parameters, "refsidebandoption")
        .filter(|option| !unquoted(&option.value).eq_ignore_ascii_case("individual"))
    {
        Some(option) => Err(error(
            line,
            format!(
                "{analysis} gives refsidebandoption={}; RSpice reads refsideband= as one \
                 sideband, which is Spectre's individual",
                option.written
            ),
        )),
        None => Ok(()),
    }
}

/// `refsideband=`, which only input-referred noise reads.
fn noise_reference(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    referred: bool,
    line: usize,
) -> Result<Option<SpectreModelAssignment>, SpectreModelAdapterError> {
    let reference = take_assignment(parameters, "refsideband");
    if !referred && reference.is_some() {
        return Err(error(
            line,
            format!(
                "{analysis} gives refsideband=, the input sideband of input-referred noise, \
                 without iprobe= naming the input"
            ),
        ));
    }
    Ok(reference)
}

/// The output a transfer analysis reads into, as the cards write it: its
/// node or node pair, or the current through the source `probe=` names.
fn transfer_output(
    analysis: &str,
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let probe = take_assignment(parameters, "probe");
    match (instance.nodes.as_slice(), probe) {
        ([node], None) => Ok(format!("V({node})")),
        ([node, reference], None) if reference == "0" => Ok(format!("V({node})")),
        ([node, reference], None) => Ok(format!("V({node},{reference})")),
        ([], Some(probe)) => {
            let source = symbols
                .network
                .current_probe(&symbols.sources, &probe.value);
            let Some(source) = source else {
                return Err(error(
                    line,
                    format!(
                        "{analysis} reads its transfers into probe='{}', which is not a voltage \
                         source or an iprobe declared in this file; RSpice reads an output \
                         current through a voltage source, so name one, or give the output as a \
                         node pair",
                        probe.written
                    ),
                ));
            };
            Ok(format!("I({source})"))
        }
        ([], None) => Err(error(
            line,
            format!(
                "{analysis} names no output: give its node or node pair as '{} (p n) {} ...', or \
                 a voltage source to read the current through as probe=",
                instance.name, instance.master
            ),
        )),
        (_, Some(_)) => Err(error(
            line,
            format!("{analysis} names both a node list and probe=; it reads one output"),
        )),
        (nodes, None) => Err(error(
            line,
            format!(
                "{analysis} names {} nodes; give its output as one node or a node pair",
                nodes.len()
            ),
        )),
    }
}

/// Check that `stimuli=` drives from every independent source, Spectre's
/// `sources` and its default.
fn check_stimuli(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<(), SpectreModelAdapterError> {
    match take_assignment(parameters, "stimuli")
        .filter(|stimuli| !unquoted(&stimuli.value).eq_ignore_ascii_case("sources"))
    {
        Some(stimuli) => Err(error(
            line,
            format!(
                "{analysis} gives stimuli={}; RSpice reads the transfer from every independent \
                 source, which is Spectre's stimuli=sources, so give sources or remove stimuli=",
                stimuli.written
            ),
        )),
        None => Ok(()),
    }
}

/// Lower `pxf` to `.PXF` with `SOURCES=ALL` around a `pss`, and `hbxf` to
/// it around a one-tone `hb` or to `.QPXF` with `SOURCES=ALL` around a
/// several-tone one.
///
/// Spectre's analysis reads the transfer from every independent source, at
/// each input sideband, into one output at the swept frequency: the node or
/// node pair it names, or the current through the voltage source `probe=`
/// names. Input sideband `k` drives at the output frequency plus `k`
/// fundamentals, which is how both cards count it. Around a `pss` it reads
/// sidebands -7 to 7 unless told, and around an `hb` as many as the `hb`
/// keeps harmonics.
pub(super) fn lower_spectre_source_transfers(
    instance: &SpectreInstance,
    symbols: &SpectreSymbols,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let output = transfer_output(&analysis, instance, symbols, parameters, line)?;
    let sweep = frequency_sweep(instance, parameters, line)?;
    check_stimuli(&analysis, parameters, line)?;
    let axis = take_assignment(parameters, "freqaxis");
    // The harmonics the steady state keeps, which bound the sidebands read
    // around an `hb`; a shooting orbit keeps every harmonic.
    let kept = match carrier {
        Carrier::Shooting => None,
        Carrier::HarmonicBalance => {
            let hb = symbols
                .periodic
                .preceding_harmonic_balance(instance, line)?;
            if hb.quasi_periodic() {
                let lattice = Lattice::around_harmonic_balance(hb, parameters);
                return lower_quasi_periodic_transfer(
                    instance, &lattice, parameters, &sweep, &output, axis, line,
                );
            }
            Some(hb.harmonics[0].clone())
        }
    };
    let axis = match axis {
        None => None,
        Some(axis) => match unquoted(&axis.value).to_ascii_lowercase().as_str() {
            "absin" => None,
            "in" => Some("IN"),
            "out" => Some("OUT"),
            _ => {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives freqaxis={}; RSpice reads absin, in or out",
                        axis.written
                    ),
                ));
            }
        },
    };
    let sidebands = match (
        take_assignment(parameters, "maxsideband"),
        take_assignment(parameters, "sidevec"),
    ) {
        (Some(_), Some(_)) => {
            return Err(error(
                line,
                format!(
                    "{analysis} gives both maxsideband= and sidevec=, which each choose the input \
                     sidebands; give one"
                ),
            ));
        }
        (None, Some(listed)) => {
            let sidebands = spectre_array(&listed.value);
            if sidebands.is_empty() {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives sidevec={}, which names no sideband",
                        listed.written
                    ),
                ));
            }
            // The `hb` keeps the harmonics for every sideband it keeps; one
            // past them would read a frequency it does not hold.
            let beyond = kept.as_deref().and_then(integer).and_then(|kept| {
                sidebands.iter().find_map(|sideband| {
                    let sideband = sideband.trim().parse::<i64>().ok()?;
                    (sideband.unsigned_abs() > kept).then_some(sideband)
                })
            });
            if let Some(sideband) = beyond {
                return Err(error(
                    line,
                    format!(
                        "{analysis} gives sidevec={}, which names sideband {sideband}, beyond \
                         the {kept} harmonics the hb before it keeps; RSpice reads no sideband \
                         past them, so give that hb maxharms=[{}] or more",
                        listed.written,
                        sideband.unsigned_abs(),
                        kept = kept.as_deref().unwrap_or_default(),
                    ),
                ));
            }
            format!(
                " SIDEBANDS=({})",
                sidebands
                    .iter()
                    .map(|sideband| card_value(sideband))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
        (Some(bound), None) => format!(
            " MAXSIDEBAND={}",
            card_value(&match &kept {
                Some(kept) => at_most(&bound.value, kept),
                None => bound.value,
            })
        ),
        (None, None) => format!(
            " MAXSIDEBAND={}",
            card_value(kept.as_deref().unwrap_or(SHOOTING_DEFAULT_MAX_SIDEBAND))
        ),
    };
    let oscillator = carrier == Carrier::Shooting && symbols.periodic.follows_an_oscillator(line);
    let harmonic = relative_harmonic(instance, parameters, line, carrier, oscillator)?;
    let mut card = format!(".PXF {sweep} OUT={output} SOURCES=ALL{sidebands}");
    if let Some(harmonic) = harmonic {
        card.push_str(&format!(
            " SWEEPTYPE=RELATIVE RELHARMNUM={}",
            card_value(&harmonic)
        ));
    }
    if let Some(axis) = axis {
        card.push_str(&format!(" FREQAXIS={axis}"));
    }
    card.push_str(&format!(" FROM={}", carrier.selector()));
    Ok(card)
}

/// Lower an `hbxf` around a several-tone `hb`, or a `qpxf` around a `qpss`,
/// to `.QPXF`.
///
/// The output is read at the swept frequency, or at its offset from the
/// harmonic vector a relative sweep names. Every source is read at each input
/// sideband Spectre reads: the first tone's harmonic within the lattice's
/// bound of the output's, and every other tone's within its harmonics, among
/// those the steady state keeps.
fn lower_quasi_periodic_transfer(
    instance: &SpectreInstance,
    lattice: &Lattice,
    parameters: &mut Vec<SpectreModelAssignment>,
    sweep: &str,
    output: &str,
    axis: Option<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let (master, bound) = (lattice.master, lattice.bound);
    let tones = lattice.harmonics.len();
    if let Some(axis) = axis.filter(|axis| !unquoted(&axis.value).eq_ignore_ascii_case("out")) {
        return Err(error(
            line,
            format!(
                "{analysis} gives freqaxis={}; RSpice states a several-tone transfer against its \
                 output frequency, which is Spectre's freqaxis=out, so give out or remove \
                 freqaxis=",
                axis.written
            ),
        ));
    }
    if let Some(listed) = take_assignment(parameters, "sidevec") {
        return Err(error(
            line,
            format!(
                "{analysis} gives sidevec={}, sidebands of one tone, and the {master} before it \
                 solves {}; bound the first tone's sidebands with {bound}=",
                listed.written,
                counted(tones, "tone", "tones")
            ),
        ));
    }
    let relative = relative_tuple(instance, parameters, lattice, line)?;
    let (first, harmonics) = (&lattice.first, &lattice.harmonics);
    let center = relative
        .clone()
        .unwrap_or_else(|| vec!["0".to_owned(); tones]);
    let inputs = match (&relative, sideband_window(&center, first, harmonics)) {
        (_, None) => "INLATTICES=ALL".to_owned(),
        // Centred on the zero tuple, the window is a bound on each tone's
        // order.
        (None, Some((_, maximum))) => format!("MAXORDERS={}", tuple_text(&maximum)),
        // Around another tuple, the cards list each input tuple the `hb`
        // keeps.
        (Some(_), Some(_)) => {
            let tuples = window_tuples(&center, first, harmonics).ok_or_else(|| {
                error(
                    line,
                    format!(
                        "{analysis} sweeps relative to a harmonic vector around {} whose counts \
                         are not numbers; RSpice lists the input sidebands of such a transfer one \
                         by one, so give relharmvec=, {bound}= and the {master}'s maxharms= as \
                         numbers",
                        lattice.named
                    ),
                )
            })?;
            if tuples.is_empty() {
                return Err(error(
                    line,
                    format!(
                        "{analysis} reads no input sideband the {master} before it keeps; bring \
                         relharmvec= within that {master}'s maxharms="
                    ),
                ));
            }
            format!(
                "INLATTICES=({})",
                tuples
                    .iter()
                    .map(|tuple| format!(
                        "({})",
                        tuple
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }
    };
    let mut card = format!(
        ".QPXF {sweep} OUT={output} OUTLATTICE={}",
        tuple_text(&center)
    );
    // As for `.QPNOISE`: a relative sweep's values are offsets from the
    // output tuple, read when the axis is anchored at the zero tuple.
    if relative.is_some() {
        card.push_str(" AXIS=OFFSET");
    }
    card.push_str(&format!(" SOURCES=ALL {inputs} FROM=QPSS"));
    Ok(card)
}

/// Every tuple the `hb` keeps within the window around `center`, the first
/// tone within `first` of it and every other within its own harmonics, in
/// order with the first tone slowest. `None` when a count is not a number.
fn window_tuples(center: &[String], first: &str, harmonics: &[String]) -> Option<Vec<Vec<i64>>> {
    let number = |value: &str| value.trim().parse::<i64>().ok();
    let spans = std::iter::once(first).chain(harmonics[1..].iter().map(String::as_str));
    let ranges = center
        .iter()
        .zip(spans)
        .zip(harmonics)
        .map(|((center, span), kept)| {
            let (center, span, kept) = (number(center)?, number(span)?, number(kept)?);
            Some((center - span).max(-kept)..=(center + span).min(kept))
        })
        .collect::<Option<Vec<_>>>()?;
    let mut tuples: Vec<Vec<i64>> = vec![vec![]];
    for range in ranges {
        tuples = tuples
            .into_iter()
            .flat_map(|tuple| {
                range.clone().map(move |harmonic| {
                    let mut tuple = tuple.clone();
                    tuple.push(harmonic);
                    tuple
                })
            })
            .collect();
    }
    Some(tuples)
}

/// Check that `noiseout=` asks for noise RSpice reports. A driven circuit's
/// periodic noise is the density at the output frequency, Spectre's `usb`.
/// An oscillator's is its phase noise, which Spectre's `pm` names and which
/// its sidebands share alike.
fn check_noise_parts(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    oscillator: bool,
    line: usize,
) -> Result<(), SpectreModelAdapterError> {
    let Some(parts) = take_assignment(parameters, "noiseout") else {
        return Ok(());
    };
    for part in spectre_array(&parts.value) {
        let part = unquoted(&part).to_ascii_lowercase();
        let honoured = match part.as_str() {
            "usb" => true,
            "lsb" | "pm" => oscillator,
            _ => false,
        };
        if honoured {
            continue;
        }
        return Err(error(
            line,
            if oscillator {
                format!(
                    "{analysis} asks for noiseout={part}; RSpice reports an oscillator's phase \
                     noise and the output noise it causes, not its amplitude noise, so give \
                     noiseout=pm"
                )
            } else {
                format!(
                    "{analysis} asks for noiseout={part}; RSpice reports a driven circuit's noise \
                     at the output frequency, which is Spectre's usb, so give noiseout=usb"
                )
            },
        ));
    }
    Ok(())
}

/// The canonical name of the source `iprobe=` names.
fn noise_input(
    analysis: &str,
    symbols: &SpectreSymbols,
    input: &str,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    symbols
        .sources
        .get(&input.to_ascii_lowercase())
        .cloned()
        .ok_or_else(|| {
            error(
                line,
                format!(
                    "{analysis} names iprobe='{input}', which is not an independent source \
                     declared in this file; RSpice refers noise to a source"
                ),
            )
        })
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
            let hb = symbols
                .periodic
                .preceding_harmonic_balance(instance, line)?;
            let harmonics = &hb.harmonics[0];
            // Spectre reads no more sidebands than the `hb` keeps harmonics.
            Ok(match bound {
                Some(bound) => at_most(&bound, harmonics),
                None => harmonics.clone(),
            })
        }
    }
}

/// The sweep a periodic small-signal card writes first: `DEC 5 1k 100k`.
pub(super) fn frequency_sweep(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
) -> Result<String, SpectreModelAdapterError> {
    let start = required_assignment(parameters, "start", line, instance)?;
    let stop = required_assignment(parameters, "stop", line, instance)?;
    let (variation, points) = spectre_frequency_variation(instance, parameters, line)?;
    Ok(format!(
        "{variation} {} {} {}",
        card_value(&points),
        card_value(&start),
        card_value(&stop)
    ))
}

/// How far from its center a several-tone analysis reads the first tone's
/// harmonic: its `maxsideband=` up to the harmonics the `hb` keeps, or those
/// harmonics when it does not say.
fn first_tone_sidebands(
    parameters: &mut Vec<SpectreModelAssignment>,
    hb: &HarmonicBalanceRecord,
) -> String {
    match take_assignment(parameters, "maxsideband") {
        Some(bound) => at_most(&bound.value, &hb.harmonics[0]),
        None => hb.harmonics[0].clone(),
    }
}

/// The harmonic vector a relative sweep around a several-tone steady state
/// counts from, or `None` for an absolute sweep, which is Spectre's default
/// around a driven one.
fn relative_tuple(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    lattice: &Lattice,
    line: usize,
) -> Result<Option<Vec<String>>, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let master = lattice.master;
    let tones = lattice.harmonics.len();
    let relative = sweep_is_relative(&analysis, parameters, false, line)?;
    if let Some(number) = take_assignment(parameters, "relharmnum") {
        return Err(error(
            line,
            format!(
                "{analysis} gives relharmnum={}, a harmonic of one tone, and the {master} before \
                 it solves {}; name the harmonic of each as relharmvec=[...]",
                number.written,
                counted(tones, "tone", "tones")
            ),
        ));
    }
    let vector = take_assignment(parameters, "relharmvec");
    match (relative, vector) {
        (false, None) => Ok(None),
        (false, Some(_)) => Err(error(
            line,
            format!(
                "{analysis} names the harmonic of a relative sweep for an absolute one; set \
                 sweeptype=relative, or remove the harmonic"
            ),
        )),
        (true, None) => Err(error(
            line,
            format!(
                "{analysis} sweeps relative to a harmonic it does not name; give relharmvec=[...] \
                 with one harmonic for each of the {tones} tones"
            ),
        )),
        (true, Some(vector)) => {
            let harmonics = spectre_array(&vector.value);
            if harmonics.len() == tones {
                Ok(Some(harmonics))
            } else {
                Err(error(
                    line,
                    format!(
                        "{analysis} gives relharmvec={}, {}; the {master} before it solves {}, so \
                         give one harmonic for each",
                        vector.written,
                        counted(harmonics.len(), "harmonic", "harmonics"),
                        counted(tones, "tone", "tones")
                    ),
                ))
            }
        }
    }
}

/// The tuples a several-tone analysis reads around `center`: the first
/// tone's harmonic within `first` of the center's, and every other tone's
/// within its own harmonics. `None` when that is every tuple the `hb` keeps.
fn sideband_window(
    center: &[String],
    first: &str,
    harmonics: &[String],
) -> Option<(Vec<String>, Vec<String>)> {
    let whole = center.iter().all(|harmonic| is_literal_zero(harmonic))
        && (first == harmonics[0]
            || integer(first).is_some_and(|first| Some(first) == integer(&harmonics[0])));
    if whole {
        return None;
    }
    let spans = std::iter::once(first).chain(harmonics[1..].iter().map(String::as_str));
    Some(
        center
            .iter()
            .zip(spans)
            .map(|(center, span)| {
                (
                    sideband_sum(center, &negated(span)),
                    sideband_sum(center, span),
                )
            })
            .unzip(),
    )
}

/// `-value`, as a number when it is written as one.
fn negated(value: &str) -> String {
    match value.trim().parse::<i64>() {
        Ok(value) => value.saturating_neg().to_string(),
        Err(_) => format!("-{}", operand(value)),
    }
}

/// `value` no greater than `limit`, as a number when both are written as
/// one, else as an expression.
fn at_most(value: &str, limit: &str) -> String {
    match (integer(value), integer(limit)) {
        (Some(value), Some(limit)) => value.min(limit).to_string(),
        _ if value.trim() == limit.trim() => value.to_owned(),
        _ => format!("min({},{})", operand(value), operand(limit)),
    }
}

/// `value` as one operand of an expression: bare when it is a number or a
/// name, else in parentheses.
fn operand(value: &str) -> String {
    let value = value.trim();
    if !value.is_empty()
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_.".contains(character))
    {
        value.to_owned()
    } else {
        format!("({value})")
    }
}

/// A tuple as the cards write it: `(1,0)`, each value a card token.
fn tuple_text(values: &[String]) -> String {
    format!(
        "({})",
        values
            .iter()
            .map(|value| card_value(value))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// The harmonic a relative sweep counts from, or `None` for an absolute
/// sweep. A harmonic-balance analysis may spell it `relharmvec=[k]`; a
/// relative sweep that names none counts from the first harmonic.
fn relative_harmonic(
    instance: &SpectreInstance,
    parameters: &mut Vec<SpectreModelAssignment>,
    line: usize,
    carrier: Carrier,
    oscillator: bool,
) -> Result<Option<String>, SpectreModelAdapterError> {
    let analysis = describe(instance);
    let relative = sweep_is_relative(&analysis, parameters, oscillator, line)?;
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

/// Whether an analysis's `sweeptype=` sweeps relative to a harmonic.
///
/// Spectre's sweep type defaults to `unspecified`, which sweeps relative to
/// the first harmonic around an `oscillator`, whose frequency is not known
/// until it is solved, and absolute frequencies otherwise.
fn sweep_is_relative(
    analysis: &str,
    parameters: &mut Vec<SpectreModelAssignment>,
    oscillator: bool,
    line: usize,
) -> Result<bool, SpectreModelAdapterError> {
    let sweep = take_assignment(parameters, "sweeptype").map(|sweep| sweep.value);
    match sweep.as_deref().map(unquoted) {
        None => Ok(oscillator),
        Some(sweep) if sweep.eq_ignore_ascii_case("unspecified") => Ok(oscillator),
        Some(sweep) if sweep.eq_ignore_ascii_case("absolute") => Ok(false),
        Some(sweep) if sweep.eq_ignore_ascii_case("relative") => Ok(true),
        Some(sweep) => Err(error(
            line,
            format!(
                "{analysis} gives sweeptype={sweep}; RSpice reads absolute, relative or \
                 unspecified"
            ),
        )),
    }
}

/// `count` and the noun that agrees with it: "1 fundamental", "2 fundamentals".
pub(super) fn counted(count: usize, one: &str, many: &str) -> String {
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
        (Ok(0), _) => b.to_owned(),
        (_, Ok(0)) => a.to_owned(),
        _ => format!("{}+{}", operand(a), operand(b)),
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
pub(super) fn describe(instance: &SpectreInstance) -> String {
    format!("Spectre {} analysis '{}'", instance.master, instance.name)
}

/// The elements of a Spectre array value, `[a b c]`, each without the
/// parentheses a netlister may write around it (`fundfreqs=[(1G)]`). A
/// value without brackets is one element.
pub(super) fn spectre_array(value: &str) -> Vec<String> {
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
pub(super) fn unquoted(value: &str) -> &str {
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
