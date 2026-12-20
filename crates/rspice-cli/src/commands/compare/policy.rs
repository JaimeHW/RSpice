//! Strict numeric comparison rules and the evidence used by JSON and JUnit.
use super::*;
use crate::commands::waveform_io;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema_version: u32,
    #[serde(default)]
    required: Vec<String>,
    #[serde(default)]
    signal: Vec<Rule>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    name: String,
    section: Option<String>,
    unit: Option<String>,
    axis_unit: Option<String>,
    abstol: Option<f64>,
    reltol: Option<f64>,
    start: Option<f64>,
    stop: Option<f64>,
}

#[derive(Debug)]
pub(crate) struct Policy {
    pub(super) path: PathBuf,
    rules: Vec<Rule>,
    // The empty scope matches every section and therefore cannot coexist
    // with any scoped entry for the same quantity.
    by_probe: HashMap<selection::VariableKey, HashMap<String, usize>>,
}

impl Policy {
    pub(crate) fn load(
        path: PathBuf,
        limits: rspice_core::ResourceLimits,
    ) -> Result<Arc<Self>, CliError> {
        let invalid = |detail: String| CliError::ConfigError {
            message: format!("comparison policy '{}': {detail}", path.display()),
        };
        let text = waveform_io::read_utf8_input_limited(&path, limits.max_external_data_bytes)?;
        let document: File = toml::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        if document.schema_version != 1 {
            return Err(invalid("expected schema_version = 1".into()));
        }
        let mut rules = document.signal;
        rules.extend(document.required.into_iter().map(|name| Rule {
            name,
            ..Default::default()
        }));
        if rules.is_empty() {
            return Err(invalid("supply required probes or [[signal]] rules".into()));
        }
        waveform_io::enforce_table_value_limits(&path, rules.len(), limits)?;
        let mut by_probe = HashMap::<_, HashMap<String, usize>>::new();
        for (index, rule) in rules.iter().enumerate() {
            let name = &rule.name;
            for field in [
                Some(name),
                rule.unit.as_ref(),
                rule.axis_unit.as_ref(),
                rule.section.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                if field.trim().is_empty()
                    || field.trim() != field
                    || field.chars().any(char::is_control)
                {
                    return Err(invalid(format!(
                        "rule {} requires nonempty exact names and units",
                        index + 1
                    )));
                }
            }
            for (label, value) in [("abstol", rule.abstol), ("reltol", rule.reltol)] {
                if value.is_some_and(|value| value < 0.0 || !value.is_finite()) {
                    return Err(invalid(format!(
                        "'{name}' requires a finite nonnegative {label}"
                    )));
                }
            }
            if rule.start.is_some_and(|x| !x.is_finite())
                || rule.stop.is_some_and(|x| !x.is_finite())
                || matches!((rule.start, rule.stop), (Some(a), Some(b)) if a > b)
            {
                return Err(invalid(format!(
                    "'{name}' requires a finite ordered window"
                )));
            }
            let scopes = by_probe.entry(parse_variable_name(name).key).or_default();
            let scope = rule.section.as_deref().unwrap_or_default();
            if scopes.contains_key("")
                || (scope.is_empty() && !scopes.is_empty())
                || scopes.insert(scope.to_owned(), index).is_some()
            {
                return Err(invalid(format!(
                    "duplicate or conflicting rule for '{name}'"
                )));
            }
        }
        Ok(Arc::new(Self {
            path,
            rules,
            by_probe,
        }))
    }

    fn rule(&self, name: &str, section: &str) -> Option<(usize, &Rule)> {
        let scopes = self.by_probe.get(&parse_variable_name(name).key)?;
        let index = *scopes.get(section).or_else(|| scopes.get(""))?;
        Some((index, &self.rules[index]))
    }

    pub(super) fn required_id(&self, name: &str, section: &str) -> Option<usize> {
        self.rule(name, section).map(|(index, _)| index + 1)
    }

    /// Required probes must actually run. A selector, waiver or missing
    /// section cannot turn an unapplied policy into a successful verdict.
    pub(super) fn enforce(&self, report: &mut CompareResult) {
        let mut seen = vec![false; self.rules.len()];
        for check in &mut report.checks {
            if check.status == Status::Skipped && !report.passed {
                check.rule = self.required_id(&check.signal, &check.section);
            }
            if let Some(id) = check.rule {
                seen[id - 1] = true;
            }
        }
        for (i, rule) in self.rules.iter().enumerate() {
            if seen[i] {
                continue;
            }
            let section = rule.section.as_deref().unwrap_or_default();
            let reason = format!(
                "required signal '{}' was not tested in {}",
                rule.name,
                if section.is_empty() {
                    "the comparison"
                } else {
                    section
                }
            );
            report.passed = false;
            report.record_problem(reason.clone());
            let mut check = Check::issue(&rule.name, Status::Failed, reason);
            check.section = section.to_string();
            check.rule = Some(i + 1);
            report.checks.push(check);
        }
    }
}

#[derive(Debug, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    #[default]
    Passed,
    Failed,
    Skipped,
    Waived,
}

#[derive(Debug, Serialize, Default)]
pub(crate) struct Check {
    pub id: usize,
    pub section_index: usize,
    pub section: String,
    pub signal: String,
    pub status: Status,
    pub reason: Option<String>,
    pub rule: Option<usize>,
    pub abstol: f64,
    pub reltol: f64,
    unit: Option<String>,
    axis_unit: Option<String>,
    start: Option<f64>,
    stop: Option<f64>,
    pub tested_range: Option<[f64; 2]>,
    pub matched_points: usize,
    pub ignored_points: usize,
    pub differences: usize,
    pub max_abs_diff: f64,
    pub max_rel_diff: f64,
    pub max_index: Option<usize>,
    pub max_coordinate: Option<f64>,
}

impl Check {
    pub(super) fn series(
        name: &str,
        points: usize,
        differences: usize,
        failure: Option<&String>,
    ) -> Self {
        Self {
            signal: name.into(),
            matched_points: points,
            differences,
            status: if differences != 0 || failure.is_some() {
                Status::Failed
            } else {
                Status::Passed
            },
            reason: failure.cloned(),
            ..Default::default()
        }
    }

    pub(super) fn issue(name: &str, status: Status, reason: String) -> Self {
        Self {
            signal: name.to_owned(),
            status,
            reason: Some(reason),
            ..Default::default()
        }
    }

    pub(super) fn numeric(
        args: &CompareArgs,
        section: &str,
        result: &WaveformData,
        i: usize,
        golden: &WaveformData,
        j: usize,
    ) -> Self {
        let name = &result.variables[i];
        let mut check = Self {
            signal: name.clone(),
            abstol: args.abstol,
            reltol: args.reltol,
            ..Default::default()
        };
        let unit = |table: &WaveformData, col: usize| {
            table.units[col]
                .clone()
                .or_else(|| quantity_type(&table.variable_types[col]))
        };
        let left = unit(result, i);
        let right = unit(golden, j);
        let left_axis = unit(result, 0);
        let right_axis = unit(golden, 0);
        if let Some((index, rule)) = args.policy.as_ref().and_then(|p| p.rule(name, section)) {
            check.rule = Some(index + 1);
            check.abstol = rule.abstol.unwrap_or(args.abstol);
            check.reltol = rule.reltol.unwrap_or(args.reltol);
            check.start = rule.start;
            check.stop = rule.stop;
            for (what, required, actual, reference) in [
                ("signal", &rule.unit, &left, &right),
                ("axis", &rule.axis_unit, &left_axis, &right_axis),
            ] {
                if let Some(required) = required
                    && (actual.as_ref() != Some(required) || reference.as_ref() != Some(required))
                {
                    check.fail(format!(
                        "'{name}': policy requires {what} unit '{required}' on both inputs"
                    ));
                    break;
                }
            }
        }
        check.unit = right.or(left);
        check.axis_unit = right_axis.or(left_axis);
        check
    }

    pub(super) fn fail(&mut self, reason: String) {
        self.status = Status::Failed;
        self.reason = Some(reason);
    }

    pub(super) fn includes(&mut self, x: f64) -> bool {
        if self.start.is_some_and(|start| x < start) || self.stop.is_some_and(|stop| x > stop) {
            return false;
        }
        let range = self.tested_range.get_or_insert([x, x]);
        range[0] = range[0].min(x);
        range[1] = range[1].max(x);
        self.ignored_points -= 1;
        true
    }

    pub(super) fn observe(&mut self, index: usize, coordinate: f64, metric: (bool, f64, f64)) {
        self.matched_points += 1;
        let (differs, absolute, relative) = metric;
        if differs {
            self.status = Status::Failed;
            self.differences += 1;
        }
        if self.max_index.is_none() || absolute > self.max_abs_diff {
            self.max_index = Some(index);
            self.max_coordinate = Some(coordinate);
            self.max_abs_diff = absolute;
        }
        self.max_rel_diff = self.max_rel_diff.max(relative);
    }
}

impl CompareResult {
    /// A mismatch can arise outside a probe's numeric samples, e.g. when
    /// axis values, section identities or transform provenance differ.
    /// Never serialize a passing suite for a failing comparison.
    pub(super) fn finish_checks(&mut self) {
        if !self.passed && !self.checks.iter().any(|c| c.status == Status::Failed) {
            let reason = self.problems.first().cloned().unwrap_or_else(|| {
                format!(
                    "{} difference(s) on '{}'",
                    self.num_differences, self.max_diff_variable
                )
            });
            self.checks
                .push(Check::issue("comparison", Status::Failed, reason));
        }
        for (index, check) in self.checks.iter_mut().enumerate() {
            check.id = index + 1;
        }
    }
}
