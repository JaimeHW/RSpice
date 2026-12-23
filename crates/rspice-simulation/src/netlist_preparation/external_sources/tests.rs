//! Existing preparation checks over sealed runtimes and executable source.

use super::*;
use crate::netlist_preparation::validated_executable_hierarchy;

/// The checks a deck meets before it is dispatched, by a run that keeps no
/// data file and no table.
fn reject_deferred_external_sources(netlist: &str) -> Result<(), PreparationError> {
    reject_deferred_external_sources_with_project_runtimes(
        netlist,
        &Default::default(),
        &Default::default(),
        rspice_core::ResourceLimits::default(),
    )?;
    validated_executable_hierarchy(netlist)?;
    crate::data_files::PreparedDataFiles::default().cover(
        netlist,
        rspice_core::ResourceLimits::default(),
        &rspice_core::NoAbort,
    )
}

#[test]
fn every_runtime_external_input_category_fails_closed() {
    let cases = [
        ".include model.lib",
        ".lib model.lib TT",
        ".spef_include parasitics.spef",
        ".VERILOGA compact_model.va",
        ".VA compact_model.va",
        ".ahdl_include compact_model.va",
        ".hdl compact_model.va",
        ".verilog compact_model.va",
        ".vams compact_model.va",
        ".load prior.raw",
        "Vstim in 0 PWL FILE \"wave.csv\"",
        ".measure tran fit ERROR V(out) FILE reference.prn DEPVARCOL 2",
    ];

    for line in cases {
        let Err(error) = reject_deferred_external_sources(&format!("deck\n{line}\n.end\n")) else {
            panic!("unsealed runtime input must be rejected: {line}");
        };
        assert_eq!(error.stage(), PreparationStage::SourceChecks, "{line}");
        assert!(error.message().contains("not kept with the run"), "{line}");
    }
}

/// A line the parser skips opens nothing: every runtime input in a false
/// `.if` branch or in a later branch of a chain an earlier one took passes,
/// and the same line in the branch taken is still refused.
#[test]
fn a_runtime_input_on_a_line_the_parser_skips_passes() {
    for line in [
        ".hdl compact_model.va",
        ".VERILOGA \"compact_model.va\" amp",
        "Vstim in 0 PWL FILE \"wave.csv\"",
    ] {
        for skipped in [
            format!("deck\n.param mode=0\n.if (mode == 1)\n{line}\n.endif\nR1 a 0 1k\n.end\n"),
            format!("deck\n.if 1\nR1 a 0 1k\n.elseif 1\n{line}\n.else\n{line}\n.endif\n.end\n"),
        ] {
            reject_deferred_external_sources(&skipped)
                .unwrap_or_else(|error| panic!("a skipped line was refused: {skipped}: {error}"));
        }
        let taken = format!("deck\n.if 0\nR1 a 0 1k\n.else\n{line}\n.endif\n.end\n");
        let error = reject_deferred_external_sources(&taken)
            .err()
            .unwrap_or_else(|| panic!("a line in the branch taken is read: {taken}"));
        assert!(
            error.message().contains("not kept with the run"),
            "{taken}: {error}"
        );
    }
}

/// The lines the parser skips are found under the limits the run executes
/// under: a deck those limits read has its false branch skipped, and a deck
/// they refuse has every line checked, whatever the shipped limits read.
#[test]
fn the_lines_the_parser_skips_are_read_under_the_runs_limits() {
    let deck =
        "deck\n.param mode=0\n.if (mode == 1)\n.hdl compact_model.va\n.endif\nR1 a 0 1k\n.end\n";
    let lines = deck.lines().count();
    let check = |max_netlist_lines| {
        reject_deferred_external_sources_with_project_runtimes(
            deck,
            &Default::default(),
            &Default::default(),
            rspice_core::ResourceLimits::default().with(|limits| {
                limits.max_netlist_lines = max_netlist_lines;
            }),
        )
    };
    check(lines).unwrap_or_else(|error| panic!("the run reads this deck: {error}"));
    let error =
        check(lines - 1).expect_err("a deck the run's limits refuse has no line the parser skips");
    assert!(error.message().contains("not kept with the run"), "{error}");
}

#[test]
fn project_veriloga_path_is_exact_while_spice_identifiers_ignore_case() {
    let source_key = "__rspice_project__/project/digest/Model.va";
    assert!(project_veriloga_directive_matches_exact_identity(
        ".VERILOGA \"__rspice_project__/project/digest/Model.va\" OWNED",
        source_key,
        "owned",
    ));
    assert!(!project_veriloga_directive_matches_exact_identity(
        ".VERILOGA \"__rspice_project__/project/digest/model.va\" OWNED",
        source_key,
        "owned",
    ));
}

#[test]
fn continuation_folding_cannot_hide_external_dependencies() {
    for source in [
        "deck\nBlookup out 0 V=table\n+ (\"C:/curves/transfer.tbl\")\n.end\n",
        "deck\nVstim in 0 PWL(\n+ FILE = \"C:/stimulus/wave.csv\"\n+ )\n.end\n",
        "deck\n.measure tran fit ERROR V(out)\n* comment between continued records\n+ FILE reference.prn DEPVARCOL 2\n.end\n",
    ] {
        let error = reject_deferred_external_sources(source)
            .expect_err("continued external dependency must fail closed");
        assert_eq!(error.stage(), PreparationStage::SourceChecks, "{source}");
        assert!(
            error.message().contains("not kept with the run"),
            "{source}: {error}"
        );
    }
}

#[test]
fn benign_continuations_remain_accepted() {
    for source in [
        "deck\nBinline out 0 V=table(\n+ V(in), 0, 0, 1, 1)\n.end\n",
        "deck\n.model diode D(\n+ IS=1e-12\n+ N=1.1)\n.end\n",
    ] {
        reject_deferred_external_sources(source)
            .unwrap_or_else(|error| panic!("benign continuation was rejected: {source}: {error}"));
    }
}

#[test]
fn every_behavioral_file_lookup_alias_fails_closed() {
    let functions = [
        "table",
        "tablefile",
        "fasttable",
        "fasttablefile",
        "cubic",
        "cubicfile",
        "akima",
        "akimafile",
        "spline",
        "splinefile",
        "wodicka",
        "wodickafile",
        "bli",
        "blifile",
        "barycentric",
        "barycentricfile",
    ];

    for function in functions {
        let line = format!("Blookup out 0 V={function}(\"curve.dat\")");
        assert_eq!(
            deferred_external_source_reason(&line),
            Some("file-backed behavioral lookup"),
            "{function}"
        );
    }
}

#[test]
fn external_input_audit_ignores_comments_and_inline_data() {
    for line in [
        "* .include ignored.lib",
        "// .VERILOGA ignored.va",
        "R1 out 0 1k $ file=ignored.tbl",
        "R2 out 0 2k ; file=ignored.tbl",
        "R3 out 0 3k // file=ignored.tbl",
        ".data sweep_values",
        "+ 0 1 2 3",
        ".enddata",
        "Binline out 0 V=table(V(in), 0, 0, 1, 1)",
        ".param profile=1",
    ] {
        assert_eq!(deferred_external_source_reason(line), None, "{line}");
    }

    for line in [
        "Asrc $G_DPWR [d] source input_file=stimulus.txt",
        ".model source d_source (input_file='stimulus;production.txt')",
        ".model source d_source (input_file=\"C:\\stimuli\\a;b.txt\")",
    ] {
        assert!(
            deferred_external_source_reason(line).is_some(),
            "executable dependency must survive comment scanning: {line}"
        );
    }
}

/// A data file a code model reads is named for what it is, and a run's own
/// deck passes: its preparation seals the file through the engine's own
/// parameter resolution, defaults included.
#[test]
fn code_model_data_files_are_left_to_preparation_to_seal() {
    for line in [
        ".model touchstone xfer (file = \"network.s2p\")",
        ".model source d_source (input_file = \"stimulus.txt\")",
        ".model state d_state (state_file = \"state.tbl\")",
        ".model dump d_vcd (file=\"ports.vcd\" signals=\"tb.clk\")",
        "Asrc [d] source input_file=\"other.txt\"",
    ] {
        assert_eq!(
            deferred_external_source_reason(line),
            Some(CODE_MODEL_DATA_FILE),
            "{line}"
        );
        reject_deferred_external_sources_with_project_runtimes(
            &format!("deck\n{line}\n.end\n"),
            &Default::default(),
            &Default::default(),
            rspice_core::ResourceLimits::default(),
        )
        .unwrap_or_else(|error| panic!("{line}: {error}"));
    }
}

/// A deck that places a model that runs an outside program is refused where
/// its hierarchy is read, by the engine's words, on every host: the refusal
/// keeps the capability it names and the A-card's line.
#[test]
fn a_model_that_runs_an_outside_program_is_refused_as_a_missing_capability() {
    for card in [
        ".model m d_process (process_file = \"worker\")\nAone [clk] clk null [q] m",
        ".model m d_cosim (simulation = \"payload.dll\")\nAone [clk] [q] null m",
    ] {
        let error = reject_deferred_external_sources(&format!("deck\n{card}\n.end\n"))
            .expect_err("no host runs an outside program");
        let refusal = error.refusal().expect("a refusal");
        assert_eq!(refusal.capability, "netlist.code_model.outside_program");
        assert_eq!(refusal.instance.as_deref(), Some("AONE"), "{error}");
        assert_eq!(error.line(), Some(3), "{error}");
        assert!(
            error.message().contains("RSpice runs no outside program"),
            "{error}"
        );
        // What a caller that names the line puts after it.
        assert!(
            error.finding().starts_with("in ngspice, the code model"),
            "{}",
            error.finding()
        );
    }
}
