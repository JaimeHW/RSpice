//! Pair complete result containers by section identity and occurrence.
use super::*;
use rspice_core::execution::{AnalysisInstanceId, AnalysisKind};
use std::collections::{HashMap, VecDeque};

pub(super) struct ComparisonInput {
    included: Vec<(String, ComparisonData)>,
    excluded: Vec<String>,
    single_analysis: Option<AnalysisInstanceId>,
    pub(super) steps: Option<crate::commands::waveform_io::StepLog>,
}

impl ComparisonInput {
    pub(super) fn streamed(name: String, data: WaveformData) -> Self {
        Self {
            single_analysis: generated_analysis(&name),
            included: vec![(name, ComparisonData::Waveform(data))],
            excluded: Vec::new(),
            steps: None,
        }
    }

    pub(super) fn streamed_table(&mut self) -> &mut WaveformData {
        let ComparisonData::Waveform(data) = &mut self.included[0].1 else {
            unreachable!("streamed input is a single numeric table")
        };
        data
    }

    pub(super) fn events(document: rspice_core::io::VcdDocument) -> Self {
        Self {
            included: vec![(String::new(), ComparisonData::Events(Box::new(document)))],
            excluded: Vec::new(),
            single_analysis: None,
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

// Direct RAW writers use conventional plot names. A converted typed result
// spells out both its result kind and analysis ID, while HDF5 names a group
// after its ID or uses "table" and keeps the typed label in the title.
// Only translate exact producer spellings. A bare plot does not identify a
// second instance, and user labels and step assignments must stay distinct.
fn generated_analysis(name: &str) -> Option<AnalysisInstanceId> {
    use AnalysisKind::*;
    let kind = match name {
        "Operating Point" => Op,
        "DC transfer characteristic" => Dc,
        "AC Analysis" => Ac,
        "Transient Analysis" => Tran,
        "Noise Spectral Density Curves" => Noise,
        "S-Parameters" => Sp,
        "STB Loop Gain" => Stb,
        "PSTB Loop Gain" => Pstb,
        "Volterra Distortion Analysis" => Distortion,
        "Pole-Zero Analysis" => PoleZero,
        "Sensitivity Analysis" => Sensitivity,
        "Periodic Steady State" => Pss,
        "Periodic AC" => Pac,
        "Periodic Transfer Function" => Pxf,
        "Periodic Noise" => PNoise,
        "Harmonic Balance Waveform" => HarmonicBalance,
        _ => {
            let (result, id) = match name.split_once(" (") {
                Some((result, tail)) => (Some(result), tail.strip_suffix(')')?),
                None => (None, name),
            };
            let (family, ordinal) = id.rsplit_once('-')?;
            let kind = AnalysisKind::from_tag(family)?;
            if result.is_some() && result != Some(kind.result_kind()?.tag()) {
                return None;
            }
            let instance =
                AnalysisInstanceId::new(kind, ordinal.parse::<u32>().ok()?.checked_sub(1)?);
            return (instance.tag() == id).then_some(instance);
        }
    };
    Some(AnalysisInstanceId::new(kind, 0))
}

pub(super) fn comparison_data(
    path: &std::path::Path,
    sections: ImportedSections,
) -> Result<ComparisonInput, CliError> {
    let single_analysis = match sections.included.as_slice() {
        [(name, ImportedResult::Table(table))] if sections.steps.is_none() => {
            if name == "table" && detect_format(path) == InputFormat::Hdf5 {
                generated_analysis(&table.plot_name)
            } else {
                generated_analysis(name)
            }
        }
        _ => None,
    };
    let included = sections
        .included
        .into_iter()
        .map(|(name, data)| Ok((name, section_data(path, data)?)))
        .collect::<Result<_, CliError>>()?;
    Ok(ComparisonInput {
        included,
        excluded: sections.excluded,
        single_analysis,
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
    pub(super) fn extend_single(&mut self, coverage: &Coverage, points: usize, passed: bool) {
        if let Some(detail) = self.details.first_mut() {
            detail.num_points = points;
            detail.comparison_passed = passed;
            detail.coverage.clone_from(coverage);
        }
    }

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
        for mut check in part.checks {
            check.section = name.to_owned();
            check.section_index = self.sections.matched.count.max(1);
            self.checks.push(check);
        }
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
        let differs = match (result.single_analysis, golden.single_analysis) {
            (Some(left), Some(right)) => left != right,
            _ => require_identity && !name.is_empty() && !reference.is_empty() && name != reference,
        };
        if differs {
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
        let part = compare_section(
            left,
            right,
            args,
            if reference.is_empty() {
                name
            } else {
                reference
            },
        )?;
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
        let part = compare_section(&result.included[index].1, right, args, name)?;
        report.append_section(name, name, part, true);
    }
    for (used, (name, _)) in used.into_iter().zip(&result.included) {
        if !used {
            report.sections.excluded_result.add(name);
        }
    }
    Ok(report)
}
