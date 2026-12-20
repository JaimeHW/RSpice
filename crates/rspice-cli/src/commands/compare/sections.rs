//! Pair complete result containers by section identity and occurrence.
use super::*;
use std::collections::{HashMap, VecDeque};

pub(super) struct ComparisonInput {
    included: Vec<(String, ComparisonData)>,
    excluded: Vec<String>,
    pub(super) steps: Option<crate::commands::waveform_io::StepLog>,
}

impl ComparisonInput {
    pub(super) fn events(document: rspice_core::io::VcdDocument) -> Self {
        Self {
            included: vec![(String::new(), ComparisonData::Events(Box::new(document)))],
            excluded: Vec::new(),
            steps: None,
        }
    }

    /// Touchstone can derive its port count from the destination filename.
    pub(super) fn same_tables(&self, other: &Self) -> bool {
        self.included.len() == other.included.len() && self.included.iter()
            .zip(&other.included)
            .all(|((name, left), (other_name, right))| name == other_name
                && matches!((left, right), (ComparisonData::Waveform(a), ComparisonData::Waveform(b)) if a == b))
    }
}

pub(super) fn comparison_data(
    path: &std::path::Path,
    sections: ImportedSections,
) -> Result<ComparisonInput, CliError> {
    let included = sections
        .included
        .into_iter()
        .map(|(name, data)| Ok((name, section_data(path, data)?)))
        .collect::<Result<_, CliError>>()?;
    Ok(ComparisonInput {
        included,
        excluded: sections.excluded,
        steps: sections.steps,
    })
}

#[derive(Debug, Default, serde::Serialize)]
pub(super) struct SectionReport {
    matched: SignalList,
    excluded_result: SignalList,
    excluded_golden: SignalList,
    missing: SignalList,
    untested: SignalList,
    details: Vec<SectionDetail>,
}

impl SectionReport {
    pub(super) fn describe(&self) -> Result<(), CliError> {
        for (label, sections) in [
            ("Compared sections", &self.matched),
            ("Excluded result sections", &self.excluded_result),
            ("Excluded golden sections", &self.excluded_golden),
            ("Untested sections", &self.untested),
        ] {
            if sections.count > 0 {
                crate::console::line(format_args!(
                    "  {label} ({}): {}",
                    sections.count,
                    sections.names.join(", ")
                ))?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, serde::Serialize)]
struct SectionDetail {
    result: String,
    golden: String,
    num_points: usize,
    comparison_passed: bool,
    coverage: Coverage,
}

impl SignalList {
    fn append(&mut self, other: &Self) {
        self.count += other.count;
        self.names
            .extend(other.names.iter().take(100 - self.names.len()).cloned());
    }
}

impl CompareResult {
    fn append_section(&mut self, result: &str, golden: &str, part: CompareResult, multiple: bool) {
        let name = if golden.is_empty() { result } else { golden };
        if !name.is_empty() {
            self.sections.matched.add(name);
            if self.sections.details.len() < 100 {
                self.sections.details.push(SectionDetail {
                    result: result.into(),
                    golden: golden.into(),
                    num_points: part.num_points,
                    comparison_passed: part.passed,
                    coverage: part.coverage.clone(),
                });
            }
        }
        self.passed &= part.passed;
        self.timeline = part.timeline;
        self.num_variables += part.num_variables;
        self.num_signals += part.num_signals;
        self.num_points += part.num_points;
        self.num_differences += part.num_differences;
        if part.max_abs_diff > self.max_abs_diff {
            self.max_abs_diff = part.max_abs_diff;
            self.max_diff_variable = part.max_diff_variable;
        }
        self.max_rel_diff = self.max_rel_diff.max(part.max_rel_diff);
        self.waived_count += part.waived_count;
        let scoped = |message: String| {
            if multiple {
                format!("{name}: {message}")
            } else {
                message
            }
        };
        for mut issue in part
            .waived_problems
            .into_iter()
            .take(10 - self.waived_problems.len())
        {
            issue.problem = scoped(issue.problem);
            self.waived_problems.push(issue);
        }
        self.problems.extend(
            part.problems
                .into_iter()
                .take(100 - self.problems.len())
                .map(scoped),
        );
        for mut difference in part
            .differences
            .into_iter()
            .take(10 - self.differences.len())
        {
            difference.section = (!name.is_empty()).then(|| name.to_owned());
            self.differences.push(difference);
        }
        if multiple {
            self.coverage.matched.append(&part.coverage.matched);
            self.coverage.excluded.append(&part.coverage.excluded);
            self.coverage.untested.append(&part.coverage.untested);
            self.coverage
                .missing_from_result
                .append(&part.coverage.missing_from_result);
            self.coverage
                .missing_from_golden
                .append(&part.coverage.missing_from_golden);
        } else {
            self.coverage = part.coverage;
        }
    }
}

pub(super) fn compare_data(
    result: &ComparisonInput,
    golden: &ComparisonInput,
    args: &CompareArgs,
) -> Result<CompareResult, CliError> {
    let mut report = CompareResult {
        passed: true,
        ..Default::default()
    };
    for name in &result.excluded {
        report.sections.excluded_result.add(name);
    }
    for name in &golden.excluded {
        report.sections.excluded_golden.add(name);
    }
    // A single extracted table need not know its original container label.
    // Cross-format readers can also use different label vocabularies for a
    // lone result (e.g. the HDF5 group and RAW plot for a transient). A
    // section selected by index must still name the same analysis or step.
    if let ([(name, left)], [(reference, right)]) =
        (result.included.as_slice(), golden.included.as_slice())
    {
        let require_identity = args.section.is_some()
            || result.steps.is_some()
            || golden.steps.is_some()
            || detect_format(&args.result) == detect_format(&args.golden);
        if require_identity && !name.is_empty() && !reference.is_empty() && name != reference {
            let message =
                format!("result section '{name}' differs from golden section '{reference}'");
            if args.bless {
                return Err(CliError::VerificationFailed {
                    message: format!("cannot bless: {message}"),
                });
            }
            report.passed = false;
            report.problems.push(message);
            report.sections.missing.add(reference);
            report.sections.untested.add(name);
            return Ok(report);
        }
        let part = compare_section(left, right, args)?;
        report.append_section(name, reference, part, false);
        return Ok(report);
    }

    let mut by_name = HashMap::<&str, VecDeque<usize>>::new();
    for (index, (name, _)) in result.included.iter().enumerate() {
        by_name.entry(name).or_default().push_back(index);
    }
    let mut used = vec![false; result.included.len()];
    for (name, right) in &golden.included {
        let Some(index) = by_name.get_mut(name.as_str()).and_then(VecDeque::pop_front) else {
            let problem = format!(
                "missing result section '{name}'; use --section to compare one extracted result"
            );
            if args.bless {
                return Err(CliError::VerificationFailed {
                    message: format!("cannot bless: {problem}"),
                });
            }
            report.passed = false;
            report.sections.missing.add(name);
            if report.problems.len() < 100 {
                report.problems.push(problem);
            }
            continue;
        };
        used[index] = true;
        if !report.passed && args.fail_fast && !args.bless {
            report.sections.untested.add(name);
            continue;
        }
        let part = compare_section(&result.included[index].1, right, args)?;
        report.append_section(name, name, part, true);
    }
    for (used, (name, _)) in used.into_iter().zip(&result.included) {
        if !used {
            report.sections.excluded_result.add(name);
        }
    }
    Ok(report)
}
