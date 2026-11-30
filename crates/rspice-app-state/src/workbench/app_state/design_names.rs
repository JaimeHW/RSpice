//! The design's names an analysis field can refer to, by kind, and what a
//! name the design does not hold is called.
//!
//! The nets and parts are read off the drawing the deck is written from,
//! every occurrence of it, so a net inside an instance is listed in the
//! address the engine knows it by: `x1.out`. The form offers these lists, the
//! check before a run refuses a name outside them, and both say it in the
//! same words: "No net vref in ota2s".

use std::sync::Arc;

use rspice_simulation_contract::design_names::DesignNameKind;
use rspice_vocabulary::hierarchy_path::{InstancePath, ProbeTarget};

use super::model::Model;

/// The names of the design a test runs, by kind, in the address the engine
/// knows each by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesignNames {
    /// The cell the test runs, which a stale name is said to be missing from.
    design: String,
    nets: Vec<String>,
    sources: Vec<String>,
    parts: Vec<String>,
    probes: Vec<String>,
    /// The differential loop probes among `probes`.
    differential_probes: Vec<String>,
    /// The models the design's parts are bound to, by card name.
    models: Vec<String>,
    /// `V(net)` for every net and `I(part)` for every part.
    signals: Vec<String>,
    /// Why the design could not be read, when it could not be. No name is
    /// called stale then: there is nothing to look it up in.
    unavailable: Option<String>,
}

impl DesignNames {
    /// The lists as given, each in the order a reader scans: the root's
    /// names first, then each instance's.
    #[must_use]
    pub fn listed(
        design: impl Into<String>,
        nets: Vec<String>,
        sources: Vec<String>,
        parts: Vec<String>,
        probes: Vec<String>,
    ) -> Self {
        let signals = nets
            .iter()
            .filter(|net| *net != "0")
            .map(|net| format!("V({net})"))
            .chain(parts.iter().map(|part| format!("I({part})")))
            .collect();
        Self {
            design: design.into(),
            nets,
            sources,
            parts,
            probes,
            differential_probes: Vec::new(),
            models: Vec::new(),
            signals,
            unavailable: None,
        }
    }

    /// The same names, with the models the design's parts are bound to.
    #[must_use]
    pub fn with_models(mut self, models: Vec<String>) -> Self {
        self.models = models;
        self
    }

    /// The models the design's parts are bound to, by card name.
    #[must_use]
    pub fn models(&self) -> &[String] {
        &self.models
    }

    /// The same names, with the differential loop probes among the probes.
    #[must_use]
    pub fn with_differential_probes(mut self, differential_probes: Vec<String>) -> Self {
        self.differential_probes = differential_probes;
        self
    }

    /// Whether `name` is a placed differential loop probe, by its drawn name
    /// or by the card it writes.
    #[must_use]
    pub fn is_differential_probe(&self, name: &str) -> bool {
        rspice_design::schematic::component_edit::placed_loop_probe(&self.differential_probes, name)
            .is_some()
    }

    /// No design: nothing listed and nothing called stale.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            design: String::new(),
            nets: Vec::new(),
            sources: Vec::new(),
            parts: Vec::new(),
            probes: Vec::new(),
            differential_probes: Vec::new(),
            models: Vec::new(),
            signals: Vec::new(),
            unavailable: None,
        }
    }

    /// A design that could not be read, and why.
    #[must_use]
    pub fn unavailable(design: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            design: design.into(),
            unavailable: Some(reason.into()),
            ..Self::default()
        }
    }

    /// The cell the test runs.
    #[must_use]
    pub fn design(&self) -> &str {
        &self.design
    }

    /// Why the design could not be read, when it could not be.
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable.as_deref()
    }

    /// What a field of `kind` offers, all of it.
    #[must_use]
    pub fn offered(&self, kind: DesignNameKind) -> &[String] {
        match kind {
            DesignNameKind::Net => &self.nets,
            DesignNameKind::Signal => &self.signals,
            DesignNameKind::Source | DesignNameKind::Swept => &self.sources,
            DesignNameKind::Instance => &self.parts,
            DesignNameKind::Probe => &self.probes,
        }
    }

    /// The first name `value` holds that the design does not, said as its
    /// field says it. `list` splits the value at commas; `variables` are the
    /// test's design variables, which a DC sweep may step.
    #[must_use]
    pub fn stale(
        &self,
        kind: DesignNameKind,
        list: bool,
        value: &str,
        variables: &[String],
    ) -> Option<String> {
        if self.unavailable.is_some() || self.design.is_empty() {
            return None;
        }
        let names: Vec<&str> = if list {
            value.split(',').collect()
        } else {
            vec![value]
        };
        names
            .into_iter()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .find_map(|name| self.stale_name(kind, name, variables))
    }

    fn stale_name(&self, kind: DesignNameKind, name: &str, variables: &[String]) -> Option<String> {
        let missing = |what: &str| Some(format!("No {what} {name} in {}", self.design));
        match kind {
            DesignNameKind::Net => (!self.holds_net(name)).then(|| missing("net")).flatten(),
            DesignNameKind::Source => (!holds(&self.sources, name))
                .then(|| missing("source"))
                .flatten(),
            DesignNameKind::Instance => (!holds(&self.parts, name))
                .then(|| missing("part"))
                .flatten(),
            // A loop probe may be saved under its drawn name (`LOOP1`) as
            // well as the card it writes (`VLOOP1`).
            DesignNameKind::Probe => {
                (rspice_design::schematic::component_edit::placed_loop_probe(&self.probes, name)
                    .is_none()
                    && !holds(&self.sources, name))
                .then(|| missing("loop probe"))
                .flatten()
            }
            DesignNameKind::Signal => self.stale_signal(name),
            DesignNameKind::Swept => {
                if name.eq_ignore_ascii_case("TEMP")
                    || name.eq_ignore_ascii_case("TEMPER")
                    || holds(variables, name)
                    || name.contains('@')
                {
                    None
                } else if let Some((part, _)) = name.split_once(':') {
                    // A model's parameter is its card's to check, and the
                    // engine refuses one the card does not state by name.
                    (!holds(&self.parts, part) && !holds(&self.models, part))
                        .then(|| format!("No part or model {} in {}", part.trim(), self.design))
                } else {
                    (!holds(&self.sources, name))
                        .then(|| missing("source or design variable"))
                        .flatten()
                }
            }
        }
    }

    /// A probe names only nodes and parts the design holds: a raw probe,
    /// `V(a)`, `V(a, b)`, `I(R1)` or `@M1[id]`, or an expression of them. An
    /// expression neither grammar reads is its own field's problem, not a
    /// missing name.
    fn stale_signal(&self, expression: &str) -> Option<String> {
        let expression = expression.trim();
        if let Some((device, _)) = rspice_vocabulary::raw_probe::device_current_probe(expression) {
            return self.stale_argument(false, device);
        }
        if rspice_vocabulary::raw_probe::validate_raw_probe(expression).is_ok() {
            let open = expression.find('(')?;
            let voltage = expression[..open].trim().eq_ignore_ascii_case("V");
            return expression[open + 1..expression.len() - 1]
                .split(',')
                .find_map(|name| self.stale_argument(voltage, name));
        }
        let arguments = rspice_results::calculator::parser::Parser::new(
            expression,
            rspice_results::spice_value::parse_spice_value_checked,
        )
        .try_parse_probe_arguments()
        .ok()?;
        arguments
            .into_iter()
            .find_map(|argument| self.stale_argument(argument.voltage, &argument.name))
    }

    /// A voltage probe's node, or a current probe's part, the design does
    /// not hold.
    fn stale_argument(&self, voltage: bool, name: &str) -> Option<String> {
        let name = name.trim();
        if voltage {
            (!self.holds_net(name)).then(|| format!("No net {name} in {}", self.design))
        } else {
            (!holds(&self.parts, name)).then(|| format!("No part {name} in {}", self.design))
        }
    }

    /// Ground is every design's, and a net may be written in the design's
    /// address (`/X1/out`) as well as the engine's (`x1.out`).
    fn holds_net(&self, name: &str) -> bool {
        name == "0"
            || holds(&self.nets, name)
            || ProbeTarget::parse(name)
                .ok()
                .and_then(|target| target.engine_name().ok())
                .is_some_and(|engine| holds(&self.nets, &engine))
    }
}

fn holds(list: &[String], name: &str) -> bool {
    list.iter().any(|held| held.eq_ignore_ascii_case(name))
}

/// `leaf` inside `occurrence`, in the engine's address: bare at the root,
/// `x1.out` below it.
fn address(occurrence: &InstancePath, leaf: &str) -> Option<String> {
    if occurrence.is_root() {
        Some(leaf.to_owned())
    } else {
        occurrence.engine_name_for(leaf).ok()
    }
}

/// Whether the deck writes `written` as an independent source.
fn is_independent_source(written: &str) -> bool {
    written
        .chars()
        .next()
        .is_some_and(|first| matches!(first.to_ascii_uppercase(), 'V' | 'I'))
}

impl Model {
    /// The names of the design the active test runs, listed once per design
    /// and kept while it is unchanged.
    pub fn design_names(&self) -> Arc<DesignNames> {
        type Listed = (usize, [Vec<String>; 3], Arc<DesignNames>);
        thread_local! {
            /// The occurrence list and probes last asked about, and the
            /// names read from them.
            static LISTED: std::cell::RefCell<Option<Listed>> =
                const { std::cell::RefCell::new(None) };
        }
        let design = self.plan_root_reference().cell;
        let probes = [
            self.schematic.placed_loop_probe_names(),
            self.schematic.placed_differential_probe_names(),
            self.schematic.bound_model_names(),
        ];
        let occurrences = match self.simulation_occurrence_nets() {
            Ok(occurrences) => occurrences,
            Err(reason) => return Arc::new(DesignNames::unavailable(design, reason)),
        };
        let key = Arc::as_ptr(&occurrences) as usize;
        let held = LISTED.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(at, kept, names)| *at == key && *kept == probes && names.design == design)
                .map(|(_, _, names)| Arc::clone(names))
        });
        if let Some(names) = held {
            return names;
        }
        let mut nets = vec!["0".to_owned()];
        let mut sources = Vec::new();
        let mut parts = Vec::new();
        for place in occurrences.iter() {
            let occurrence = place.occurrence();
            nets.extend(
                place
                    .nets()
                    .iter()
                    .filter(|net| net.name != "0")
                    .filter_map(|net| address(occurrence, &net.name)),
            );
            for device in place.devices() {
                let Some(name) = address(occurrence, &device.written) else {
                    continue;
                };
                if is_independent_source(&device.written) {
                    sources.push(name.clone());
                }
                parts.push(name);
            }
        }
        nets.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        let names = Arc::new(
            DesignNames::listed(design, nets, sources, parts, probes[0].clone())
                .with_differential_probes(probes[1].clone())
                .with_models(probes[2].clone()),
        );
        LISTED.with_borrow_mut(|slot| *slot = Some((key, probes, Arc::clone(&names))));
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> DesignNames {
        DesignNames::listed(
            "ota2s",
            vec!["0".into(), "out".into(), "x1.out".into()],
            vec!["VIN".into()],
            vec!["VIN".into(), "R1".into(), "x1.m1".into()],
            vec!["VLOOP1".into()],
        )
    }

    #[test]
    fn a_name_the_design_does_not_hold_says_what_is_missing_from_where() {
        let names = names();
        assert_eq!(
            names.stale(DesignNameKind::Net, false, "vref", &[]),
            Some("No net vref in ota2s".to_owned())
        );
        assert_eq!(names.stale(DesignNameKind::Net, false, "X1.OUT", &[]), None);
        assert_eq!(
            names.stale(DesignNameKind::Net, false, "/X1/out", &[]),
            None
        );
        assert_eq!(names.stale(DesignNameKind::Net, true, "out, 0", &[]), None);
        assert_eq!(
            names.stale(DesignNameKind::Source, false, "V9", &[]),
            Some("No source V9 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "V(out)-V(x1.nope)", &[]),
            Some("No net x1.nope in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "V(out, vref)", &[]),
            Some("No net vref in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "@M7[id]", &[]),
            Some("No part M7 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Signal, false, "I(R1)", &[]),
            None
        );
        assert_eq!(names.stale(DesignNameKind::Probe, false, "VIN", &[]), None);
        assert_eq!(
            names.stale(DesignNameKind::Probe, false, "LOOP1", &[]),
            None
        );
        assert_eq!(
            names.stale(DesignNameKind::Probe, false, "LOOP9", &[]),
            Some("No loop probe LOOP9 in ota2s".to_owned())
        );
        assert_eq!(
            names.stale(DesignNameKind::Swept, false, "R2:R", &[]),
            Some("No part or model R2 in ota2s".to_owned())
        );
        // A parameter of a model the design's parts are bound to.
        let modelled = names.clone().with_models(vec!["NM".into()]);
        assert_eq!(
            modelled.stale(DesignNameKind::Swept, false, "nm:vto", &[]),
            None
        );
        assert_eq!(
            names.stale(DesignNameKind::Swept, false, "rload", &["RLOAD".into()]),
            None
        );
        assert_eq!(names.stale(DesignNameKind::Swept, false, "temp", &[]), None);
    }

    /// A differential loop probe is offered with the loop probes and known
    /// as differential by either of its names; a one-probe loop is not.
    #[test]
    fn a_differential_probe_is_known_by_either_name() {
        let names = DesignNames::listed(
            "fda",
            vec!["0".into()],
            Vec::new(),
            Vec::new(),
            vec!["VDLOOP1".into(), "VLOOP1".into()],
        )
        .with_differential_probes(vec!["VDLOOP1".into()]);
        assert!(names.is_differential_probe("VDLOOP1"));
        assert!(names.is_differential_probe("dloop1"));
        assert!(!names.is_differential_probe("VLOOP1"));
        assert_eq!(
            names.stale(DesignNameKind::Probe, false, "VDLOOP1", &[]),
            None
        );
    }

    #[test]
    fn an_unreadable_design_calls_no_name_stale() {
        let names = DesignNames::unavailable("ota2s", "the cell does not resolve");
        assert_eq!(names.stale(DesignNameKind::Net, false, "vref", &[]), None);
        assert_eq!(
            names.unavailable_reason(),
            Some("the cell does not resolve")
        );
    }
}
