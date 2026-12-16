//! Bind names to the elaborated module that declared the path, not the
//! potentially shared signal that happened to connect to one of its pins.

use super::numbers::Selection;
use super::reader::{self, Edge, Guard, Pin, Record, Target};
use rspice_veriloga::ast::TimingCheckEvent;
use rspice_veriloga::canonical_ir::digital::{
    CanonicalDigitalPlan, DigitalCheckEvent, DigitalEdge, DigitalPathDelay, DigitalScopeId,
    DigitalScopeKind, DigitalTimingCheckKind as Kind, DigitalTimingTarget,
};
use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Clone, Debug, Default)]
pub(in super::super) struct Changes {
    pub paths: BTreeMap<usize, ([u64; 12], Option<[u64; 2]>)>,
    pub checks: BTreeMap<usize, [i64; 2]>,
}

fn update(prior: u64, ticks: Option<i64>, incremental: bool) -> Result<u64, String> {
    let Some(ticks) = ticks else { return Ok(prior) };
    let next = if incremental {
        prior.checked_add_signed(ticks)
    } else {
        u64::try_from(ticks).ok()
    };
    next.ok_or_else(|| format!("negative or overflowing SDF delay ({ticks} ticks)"))
}

fn event_matches(pin: Pin<'_>, name: &str, event: DigitalCheckEvent) -> bool {
    pin.name == name
        && event.bits.is_none()
        && pin.edge.is_none_or(|edge| {
            let mask = match edge {
                Edge::Rise => TimingCheckEvent::POSEDGE,
                Edge::Fall => TimingCheckEvent::NEGEDGE,
            };
            event.edges == Some(mask)
        })
}

fn check_kind(name: &str) -> Option<Kind> {
    Some(match name.to_ascii_uppercase().as_str() {
        "SETUP" => Kind::Setup,
        "HOLD" => Kind::Hold,
        "SETUPHOLD" => Kind::SetupHold,
        "RECOVERY" => Kind::Recovery,
        "REMOVAL" => Kind::Removal,
        "RECREM" => Kind::RecRem,
        "SKEW" => Kind::Skew,
        "WIDTH" => Kind::Width,
        "PERIOD" => Kind::Period,
        "NOCHANGE" => Kind::NoChange,
        _ => return None,
    })
}

impl Changes {
    fn transitions(record: &Record<'_>, values: &mut [u64; 12]) -> Result<(), String> {
        let delays = DigitalPathDelay::transition_values(&record.ticks)
            .ok_or("invalid SDF transition list")?;
        for (delay, ticks) in values.iter_mut().zip(delays) {
            *delay = update(*delay, ticks, record.incremental)?;
        }
        Ok(())
    }

    fn apply(
        &mut self,
        plan: &CanonicalDigitalPlan,
        record: &Record<'_>,
        site: &DigitalTimingTarget,
    ) -> Result<bool, String> {
        match site {
            DigitalTimingTarget::Port { .. } | DigitalTimingTarget::Output { .. } => {
                return Ok(false);
            }
            DigitalTimingTarget::Path {
                index,
                source,
                destination,
                condition,
            } => {
                let index = *index as usize;
                let path = &plan.delays.paths[index];
                match record.target {
                    Target::Path {
                        input,
                        output,
                        guard,
                    } => {
                        if source != input.name
                            || destination != output
                            || input.edge.is_some_and(|edge| {
                                path.edge
                                    != Some(match edge {
                                        Edge::Rise => DigitalEdge::Posedge,
                                        Edge::Fall => DigitalEdge::Negedge,
                                    })
                            })
                            || !match guard {
                                Guard::All => true,
                                Guard::If(pin) => condition.as_deref() == Some(pin),
                                Guard::Else => path.ifnone,
                            }
                        {
                            return Ok(false);
                        }
                    }
                    Target::Pulse { path: pair }
                        if pair.is_none_or(|(a, b)| source == a && destination == b) => {}
                    _ => return Ok(false),
                }
                let precision = plan.timing.precision_exponent;
                let shift = i32::from(path.delay.exponent) - i32::from(precision);
                let scale = 10u64
                    .checked_pow(shift as u32)
                    .ok_or("SDF path precision overflow")?;
                let (values, pulse) = self.paths.entry(index).or_insert((
                    path.delay
                        .ticks_at(precision)
                        .ok_or("SDF path delay overflow")?,
                    path.pulse_limits
                        .map(|pair| pair.map(|ticks| ticks.saturating_mul(scale))),
                ));
                if matches!(record.target, Target::Pulse { .. }) {
                    let reject = update(
                        0,
                        Some(record.ticks[0].ok_or("missing PATHPULSE rejection limit")?),
                        false,
                    )?;
                    let x = update(reject, record.ticks.get(1).copied().flatten(), false)?;
                    *pulse = Some([reject, x.max(reject)]);
                } else {
                    Self::transitions(record, values)?;
                }
            }
            DigitalTimingTarget::Check {
                index,
                reference,
                data,
            } => {
                let Target::Check {
                    kind,
                    first,
                    second,
                } = record.target
                else {
                    return Ok(false);
                };
                let index = *index as usize;
                let check = &plan.delays.checks[index];
                let expected = check_kind(kind).ok_or("unsupported SDF check")?;
                let (reference_pin, data_pin) = if matches!(expected, Kind::Setup | Kind::SetupHold)
                {
                    (second.ok_or("missing SDF clock pin")?, Some(first))
                } else {
                    (first, second)
                };
                if !event_matches(reference_pin, reference, check.reference)
                    || !match (data_pin, data, check.data) {
                        (None, None, None) => true,
                        (Some(pin), Some(name), Some(event)) => event_matches(pin, name, event),
                        _ => false,
                    }
                {
                    return Ok(false);
                }
                let (from, to, count) = match (expected, check.kind) {
                    (a, b) if a == b => (0, 0, record.ticks.len()),
                    (Kind::Setup, Kind::SetupHold) | (Kind::Recovery, Kind::RecRem) => (0, 0, 1),
                    (Kind::Hold, Kind::SetupHold) | (Kind::Removal, Kind::RecRem) => (0, 1, 1),
                    (Kind::SetupHold, Kind::Setup) | (Kind::RecRem, Kind::Recovery) => (0, 0, 1),
                    (Kind::SetupHold, Kind::Hold) | (Kind::RecRem, Kind::Removal) => (1, 0, 1),
                    _ => return Ok(false),
                };
                if check.delays != [0, 0] {
                    return Err(
                        "cannot annotate a check with delayed negative-limit signals".into(),
                    );
                }
                let shift = i32::from(check.exponent) - i32::from(plan.timing.precision_exponent);
                let scale = 10i64
                    .checked_pow(shift as u32)
                    .ok_or("SDF check precision overflow")?;
                let values = self
                    .checks
                    .entry(index)
                    .or_insert(check.limits.map(|ticks| ticks.saturating_mul(scale)));
                for i in 0..count {
                    if let Some(ticks) = record.ticks[from + i] {
                        if ticks < 0 && expected != Kind::NoChange {
                            return Err("negative SDF timing-check limits are unsupported".into());
                        }
                        values[to + i] = ticks;
                    }
                }
            }
        }
        Ok(true)
    }

    /// Parse and bind into a private copy. Even diagnostics in the final
    /// cell leave all previously active timing and scheduled events intact.
    pub(super) fn bind(
        &self,
        plan: &CanonicalDigitalPlan,
        root: DigitalScopeId,
        source: &str,
        selection: Selection,
    ) -> Result<(Self, String), String> {
        let root = plan
            .scopes
            .get(root.index())
            .filter(|s| s.kind == DigitalScopeKind::Module)
            .ok_or("SDF root is not a module instance")?;
        let scopes: BTreeMap<_, _> = plan
            .scopes
            .iter()
            .filter(|s| s.kind == DigitalScopeKind::Module)
            .map(|s| (s.path.as_str(), s))
            .collect();
        let mut sites = BTreeMap::<_, Vec<_>>::new();
        let mut ports = BTreeMap::new();
        let mut outputs = BTreeMap::new();
        for site in &plan.delays.sites {
            match &site.target {
                DigitalTimingTarget::Port { index, pin } => {
                    ports.insert((site.scope, pin.as_str()), *index as usize);
                }
                DigitalTimingTarget::Output { signal, pin } => {
                    outputs.insert((site.scope, pin.as_str()), *signal);
                }
                _ => sites.entry(site.scope).or_default().push(&site.target),
            }
        }
        let mut changes = self.clone();
        let mut report = String::new();
        reader::read(source, selection, |cell| {
            let matches = |name: &str| {
                name == cell.kind
                    || name
                        .rsplit_once('.')
                        .is_some_and(|(_, kind)| kind == cell.kind)
            };
            let targets = if cell.instance == "*" {
                let prefix = format!("{}.", root.path);
                scopes
                    .values()
                    .copied()
                    .filter(|s| {
                        (s.id == root.id || s.path.starts_with(&prefix)) && matches(&s.module)
                    })
                    .collect::<Vec<_>>()
            } else {
                let name = if cell.instance.is_empty() {
                    root.path.to_string()
                } else {
                    format!("{}.{}", root.path, cell.instance.replace(cell.divider, "."))
                };
                let scope = scopes.get(name.as_str()).ok_or_else(|| {
                    format!("line {}: unmatched SDF INSTANCE '{name}'", cell.line)
                })?;
                if !matches(&scope.module) {
                    return Err(format!(
                        "line {}: CELLTYPE '{}' does not match '{}' at {name}",
                        cell.line, cell.kind, scope.module
                    ));
                }
                vec![*scope]
            };
            if targets.is_empty() {
                return Err(format!(
                    "line {}: no instances of CELLTYPE '{}' in {}",
                    cell.line, cell.kind, root.path
                ));
            }
            for scope in targets {
                for record in &cell.records {
                    let mut count = 0;
                    if let Target::Wire { source, receiver } = record.target {
                        let resolve_scope = |name: &str| {
                            let Some((path, _)) = name.rsplit_once(cell.divider) else {
                                return Some(scope.id);
                            };
                            let absolute =
                                format!("{}.{}", scope.path, path.replace(cell.divider, "."));
                            scopes.get(absolute.as_str()).map(|s| s.id)
                        };
                        let receiver_scope = resolve_scope(receiver);
                        let pin = receiver.rsplit(cell.divider).next().unwrap_or_default();
                        if let Some(&index) = receiver_scope.and_then(|id| ports.get(&(id, pin))) {
                            let path = &plan.delays.paths[index];
                            let connected = source.is_none_or(|driver| {
                                let Some(id) = resolve_scope(driver) else {
                                    return false;
                                };
                                let pin = driver.rsplit(cell.divider).next().unwrap_or_default();
                                if let Some(signal) = outputs.get(&(id, pin)) {
                                    return *signal == path.source;
                                }
                                // A local source port can be the net itself.
                                !driver.contains(cell.divider)
                                    && plan.signals[usize::from(path.source)].name == driver
                            });
                            if connected {
                                let (values, _) =
                                    changes.paths.entry(index).or_insert(([0; 12], None));
                                Self::transitions(record, values).map_err(|e| {
                                    format!("line {}: {}: {e}", record.line, scope.path)
                                })?;
                                count = 1;
                            }
                        }
                    } else {
                        for site in sites.get(&scope.id).into_iter().flatten() {
                            if changes.apply(plan, record, site).map_err(|error| {
                                format!("line {}: {}: {error}", record.line, scope.path)
                            })? {
                                count += 1;
                            }
                        }
                    }
                    if count == 0 {
                        return Err(format!(
                            "line {}: unmatched SDF record {:?} at {}",
                            record.line, record.target, scope.path
                        ));
                    }
                    writeln!(
                        report,
                        "line {}: {} matched {count} {:?}",
                        record.line, scope.path, record.target
                    )
                    .unwrap();
                }
            }
            Ok(())
        })?;
        if report.is_empty() {
            return Err("SDF file contains no timing records".into());
        }
        Ok((changes, report))
    }
}

#[test]
fn a_bad_trailing_cell_cannot_publish_earlier_matches() {
    let plan=rspice_veriloga::VerilogACompiler::default().compile_canonical_ir(
        "`timescale 1ns/1ps\nmodule g(input a,output y); assign y=a; specify (a => y)=1; endspecify endmodule"
    ).unwrap().digital;
    let selection = Selection::new(-12, 1, "", "", "").unwrap();
    let good = r#"(DELAYFILE (SDFVERSION "3.0")
(CELL (CELLTYPE "g") (INSTANCE) (DELAY (INCREMENT (IOPATH a y (2)))))"#;
    let (prior, _) = Changes::default()
        .bind(&plan, plan.scopes[0].id, &format!("{good})"), selection)
        .unwrap();
    let bad = format!(
        "{good}\n(CELL (CELLTYPE \"g\") (INSTANCE) (DELAY (ABSOLUTE (IOPATH a missing (4))))))"
    );
    let error = prior
        .bind(&plan, plan.scopes[0].id, &bad, selection)
        .unwrap_err();
    assert!(error.contains("line 3: unmatched SDF record"), "{error}");
    assert_eq!(prior.paths[&0].0, [3000; 12]);
}
