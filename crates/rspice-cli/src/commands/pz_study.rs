//! Opt-in Verilog-A pole-zero studies, kept separate from exact result files.

use crate::cli::{CliError, Config, PzMethodArg, PzStudyArgs};
use rspice_core::analysis::pole_zero::{PzMethod, PzOperator, PzStudyResult};
use rspice_core::netlist::{AnalysisCommand, PoleZeroAnalysisType};
use serde_json::json;

pub fn execute(args: PzStudyArgs, config: &Config, quiet: bool) -> Result<(), CliError> {
    let invalid = |message: &str| CliError::InvalidArgument {
        message: message.to_owned(),
        suggestion: None,
    };
    let max_frequency_hz = args.max_hz;
    let method = match (args.method, args.max_operator_error) {
        (PzMethodArg::Sampled, None) => PzMethod::Sampled { max_frequency_hz },
        (PzMethodArg::DelayPade, Some(max_operator_error)) => PzMethod::DelayPade {
            max_frequency_hz,
            max_operator_error,
        },
        _ => {
            return Err(invalid(
                "--max-operator-error is required for delay-pade only",
            ));
        }
    };
    method
        .validate()
        .map_err(|error| invalid(&error.to_string()))?;

    let netlist = crate::commands::parse_netlist_input(&args.input, &args.netlist_options, config)?;
    crate::commands::emit_netlist_diagnostics(&netlist, quiet);
    let [card @ AnalysisCommand::PoleZero { analysis_type, .. }] = netlist.analyses.as_slice()
    else {
        return Err(invalid(
            "pz-study requires a deck with a single .pz analysis at the operating point",
        ));
    };
    if netlist.control_script.is_some() || !netlist.control_dispositions.is_empty() {
        return Err(invalid("pz-study does not execute .control scripts"));
    }

    let delivery = std::sync::Arc::new(crate::console::HdlOutput::default());
    let console = std::sync::Arc::new(crate::console::HdlConsole::new(delivery.clone(), true));
    let mut base = config.core_simulation_config();
    base.hdl.output = Some(console.clone());
    if !crate::commands::is_stdin(&args.input) {
        base.hdl.deck_directory = args.input.parent().map(std::path::Path::to_path_buf);
    }
    let overrides = rspice_core::SimulationConfigOverrides {
        spice_dialect: args
            .netlist_options
            .spice_dialect
            .map(crate::cli::SpiceDialectArg::simulation_dialect),
        ..Default::default()
    };
    let config = rspice_core::resolve_simulation_config(&base, Some(&netlist.options), &overrides);
    let engine = rspice_core::Engine::try_new_with_resolved_config(config)?
        .with_compiler_diagnostic_handler(move |diagnostic| {
            if !quiet {
                crate::observability::compiler_diagnostic(diagnostic);
            }
        });
    let study =
        engine.run_pz_study_with_abort(&netlist, card, method, &crate::abort::ProcessAbort)?;
    console.report_repeats();
    if console.failures() > 0 {
        return Err(CliError::VerificationFailed {
            message: format!(
                "the HDL design reported {} $error/$fatal message(s)",
                console.failures()
            ),
        });
    }
    delivery.check_delivery()?;
    let poles = !matches!(analysis_type, PoleZeroAnalysisType::ZerosOnly);
    let zeros = !matches!(analysis_type, PoleZeroAnalysisType::PolesOnly);
    report(&study, poles, zeros, args.json)
}

fn report(
    study: &PzStudyResult,
    poles: bool,
    zeros: bool,
    json_output: bool,
) -> Result<(), CliError> {
    let (method, domain, unit, max_hz, tolerance, note) = match study.method {
        PzMethod::Sampled { max_frequency_hz } => (
            "sampled",
            "z",
            "dimensionless",
            max_frequency_hz,
            None,
            "Single-rate sample targets below Nyquist. The model excludes intersample dynamics and spectral images.",
        ),
        PzMethod::DelayPade {
            max_frequency_hz,
            max_operator_error,
        } => (
            "delay-pade",
            "s",
            "rad/s",
            max_frequency_hz,
            Some(max_operator_error),
            "First-order Padé approximation. Each bound applies to the delay operator alone. Circuit gain and root errors are unbounded by this estimate.",
        ),
    };
    if json_output {
        let sites = study.sites.iter().map(|site| match site.operator {
            PzOperator::Sampled { filter, period_s, first_sample_s, transition_s } => json!({
                "instance":site.instance,"filter":filter,"period_s":period_s,"first_sample_s":first_sample_s,
                "transition_s":transition_s,"nyquist_hz":0.5/period_s
            }),
            PzOperator::DelayPade { buffer, delay_s, operator_error_bound } => json!({
                "instance":site.instance,"buffer":buffer,"delay_s":delay_s,"operator_error_bound":operator_error_bound
            }),
        }).collect::<Vec<_>>();
        let roots =
            |set: &[rspice_core::Complex64]| set.iter().map(|r| [r.re, r.im]).collect::<Vec<_>>();
        return crate::console::json(
            &json!({
                "schema":"rspice.pz-study.v1","method":method,"domain":domain,"root_unit":unit,
                "max_hz":max_hz,"max_operator_error":tolerance,"scope":note,"sites":sites,
                "input":study.input,"output":study.output,"gain_unit":study.gain_unit.symbol(),
                "dc_gain":study.dc_gain,"gain_at_infinity":study.leading_gain,
                "reference":study.reference.map(|r|json!({"frequency_hz":r.frequency_hz, "gain":[r.gain.re,r.gain.im]})),
                "poles":poles.then(||roots(&study.poles)),"zeros":zeros.then(||roots(&study.zeros)),
            }),
            true,
        );
    }
    crate::console::line(format_args!(
        "{method} study of {} to {} through {max_hz} Hz ({domain} domain, {unit})",
        study.input, study.output
    ))?;
    crate::console::line(format_args!("{note}"))?;
    for site in &study.sites {
        match site.operator {
            PzOperator::Sampled {
                filter,
                period_s,
                first_sample_s,
                transition_s,
            } => crate::console::line(format_args!(
                "{} filter {filter} samples every {period_s:e} s from {first_sample_s:e} s with a {transition_s:e} s output ramp (Nyquist {:e} Hz)",
                site.instance,
                0.5 / period_s
            ))?,
            PzOperator::DelayPade {
                buffer,
                delay_s,
                operator_error_bound,
            } => crate::console::line(format_args!(
                "{} buffer {buffer} delays by {delay_s:e} s with operator error at most {operator_error_bound:e}",
                site.instance
            ))?,
        }
    }
    for (name, requested, roots) in [
        ("poles", poles, &study.poles),
        ("zeros", zeros, &study.zeros),
    ] {
        if requested {
            crate::console::line(format_args!("{} finite {name}", roots.len()))?;
            for root in roots {
                crate::console::line(format_args!("  {:+.16e} {:+.16e}j", root.re, root.im))?;
            }
        }
    }
    if let Some(reference) = study.reference {
        crate::console::line(format_args!(
            "Gain at {:.16e} Hz {:+.16e} {:+.16e}j {}",
            reference.frequency_hz,
            reference.gain.re,
            reference.gain.im,
            study.gain_unit.symbol()
        ))?;
    }
    if let Some(dc) = study.dc_gain {
        crate::console::line(format_args!(
            "DC gain {dc:.16e} {}",
            study.gain_unit.symbol()
        ))?;
    }
    Ok(())
}
