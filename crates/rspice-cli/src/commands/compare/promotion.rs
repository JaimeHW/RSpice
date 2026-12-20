//! Validate the complete proposed reference at its destination filename.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug, serde::Serialize)]
pub(super) struct Approval {
    verified: bool,
    projection: &'static str,
    old_sha256: Option<String>,
    new_sha256: String,
    source_coverage: Coverage,
    sections: sections::SectionReport,
    timeline: Option<events::Timeline>,
    num_signals: usize,
    num_points: usize,
}

pub(super) fn digest(file: &ResultSnapshot) -> String {
    format!("{:x}", Sha256::digest(file.bytes()))
}

pub(super) fn approve(
    snapshot: &ResultSnapshot,
    candidate: &ComparisonInput,
    args: &CompareArgs,
    limits: rspice_core::ResourceLimits,
    old_sha256: Option<String>,
    quiet: bool,
) -> Result<Approval, CliError> {
    validate_destination(snapshot, candidate, &args.golden)?;
    let converted = detect_format(&args.result) == InputFormat::Rsr;
    let proposed = if converted {
        // Store conversion has already staged and reopened this file.
        snapshot_data(&args.golden, snapshot, limits)?
    } else {
        let staging = store_bless::Staging::create()?;
        let path = staging.path(&args.golden);
        write_snapshot(snapshot, candidate, &path)?;
        let reopened = ResultSnapshot::read(&path, limits)?;
        if snapshot.bytes() != reopened.bytes() {
            return Err(CliError::VerificationFailed {
                message: "staged golden differs from the captured source".into(),
            });
        }
        snapshot_data(&args.golden, &reopened, limits)?
    };
    // Test the same request an immediate recheck will issue. Also require
    // every source channel to survive, even outside a selected subset. Do
    // not let tolerances, interpolation or waivers hide a lossy encoding.
    // The reverse check alone cannot detect a projection that added probes
    // or sections. Only a byte-identical single file with the same decoding
    // can reuse that verdict for a full, unfiltered comparison.
    if converted || candidate.steps.is_some() || !args.variables.is_empty() || args.interpolate {
        verify(candidate, &proposed, args)?;
    }
    let all = CompareArgs {
        abstol: 0.0,
        reltol: 0.0,
        variables: Vec::new(),
        interpolate: false,
        ..args.clone()
    };
    let evidence = verify(&proposed, candidate, &all)?;
    drop(proposed);
    let approval = Approval {
        verified: true,
        projection: if evidence.timeline.is_some() {
            "native_events"
        } else {
            "numeric"
        },
        old_sha256,
        new_sha256: digest(snapshot),
        source_coverage: evidence.coverage,
        sections: evidence.sections,
        timeline: evidence.timeline,
        num_signals: evidence.num_signals,
        num_points: evidence.num_points,
    };
    write_snapshot(snapshot, candidate, &args.golden)?;
    if !quiet {
        let why = if approval.old_sha256.is_some() {
            "differences accepted"
        } else {
            "no golden file yet"
        };
        crate::console::line(format_args!(
            "✓ Golden updated ({}): {} (verified {}, {} signals, SHA-256 {})",
            why,
            args.golden.display(),
            approval.projection,
            approval.num_signals,
            approval.new_sha256,
        ))?;
    }
    Ok(approval)
}

fn verify(
    actual: &ComparisonInput,
    reference: &ComparisonInput,
    args: &CompareArgs,
) -> Result<CompareResult, CliError> {
    let strict = CompareArgs {
        ignore_missing: false,
        allow_truncated: false,
        fail_fast: false,
        ..args.clone()
    };
    let report = compare_data(actual, reference, &strict)?;
    if !report.passed {
        return Err(CliError::VerificationFailed {
            message: format!(
                "cannot bless: staged golden verification failed ({} differences): {}",
                report.num_differences,
                report.problems.join("; ")
            ),
        });
    }
    Ok(report)
}
