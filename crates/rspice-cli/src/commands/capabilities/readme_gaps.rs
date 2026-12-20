//! The CLI README lists what `rspice capabilities` reports this CLI does not offer, written
//! from the same declarations the command prints: each analysis the CLI does not execute in
//! full, the study files, and the workflow gaps. The test fails when the README's copy
//! differs. The command tables in both manuals come from Clap.
//! `RSPICE_WRITE_SUPPORT_TABLE=1` regenerates both tables and the gaps.

use super::{
    AnalysisKind, CAMPAIGN, COMPARE_POLICY, FFT_SUBSET, HDL_RUN, MC_BATCH, NETLIST, PZ_STUDY,
    SAVED_RESULTS, WORKFLOW_GAPS, execution_support, study_support,
};

const README: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/README.md");
const BEGIN: &str = "<!-- capability gaps: written from `rspice capabilities` by \
                     crates/rspice-cli/src/commands/capabilities/readme_gaps.rs -->";
const END: &str = "<!-- end of capability gaps -->";
const COMMANDS_BEGIN: &str = "<!-- CLI commands from Clap -->";
const COMMANDS_END: &str = "<!-- end CLI commands -->";

#[test]
fn documented_configuration_matches_shipped_defaults() {
    let readme = std::fs::read_to_string(README)
        .unwrap()
        .replace("\r\n", "\n");
    let section = readme.split_once("## Configuration file\n").unwrap().1;
    let sample = section
        .split_once("```toml\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let config: crate::cli::Config = toml::from_str(sample).unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap(),
        serde_json::to_value(crate::cli::Config::default()).unwrap(),
    );
}

fn command_table(prefix: &str) -> String {
    use clap::CommandFactory;
    let cli = crate::cli::Cli::command();
    let mut table = String::from("\n\n| Command | Purpose |\n| :--- | :--- |\n");
    for command in cli.get_subcommands().filter(|c| !c.is_hide_set()) {
        let name = command.get_name();
        let about = command
            .get_about()
            .expect("every public command needs a description");
        table.push_str(&format!("| `{prefix}{name}` | {about} |\n"));
    }
    table.push('\n');
    table
}

/// One bullet per gap: the analyses that share an execution status and reason, then the study
/// files and each workflow gap.
fn gaps() -> String {
    let mut analyses: Vec<(&str, &str, Vec<String>)> = Vec::new();
    for kind in AnalysisKind::ALL {
        let support = execution_support(kind);
        let Some(reason) = support.reason else {
            continue;
        };
        let name = format!("`{}`", kind.tag());
        match analyses
            .iter_mut()
            .find(|(status, known, _)| *status == support.status && *known == reason)
        {
            Some((_, _, names)) => names.push(name),
            None => analyses.push((support.status, reason, vec![name])),
        }
    }
    let mut lines = analyses
        .into_iter()
        .map(|(status, reason, names)| format!("- {} ({status}): {reason}", names.join(", ")))
        .collect::<Vec<_>>();
    lines.push(format!("- `study_files` (partial): {}", study_support()));
    lines.push(format!("- `pz-study` (partial): {PZ_STUDY}"));
    lines.push(format!("- `hdl run` (partial): {HDL_RUN}"));
    lines.push(format!("- `netlist` (partial): {NETLIST}"));
    lines.push(format!("- `compare --policy` (partial): {COMPARE_POLICY}"));
    lines.push(format!("- `persistent_campaigns` (partial): {CAMPAIGN}"));
    lines.push(format!(
        "- `monte_carlo_continuation` (partial): {MC_BATCH}"
    ));
    lines.push(format!(
        "- `saved_result_processing` (partial): {SAVED_RESULTS}"
    ));
    lines.push(format!(
        "- `partial_spectrum_conversion` (partial): {FFT_SUBSET}"
    ));
    lines.extend(
        WORKFLOW_GAPS
            .iter()
            .map(|(id, reason)| format!("- `{id}` (unsupported): {reason}")),
    );
    lines.join("\n")
}

#[test]
fn the_readme_lists_what_the_capabilities_command_says_the_cli_does_not_offer() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md");
    for (path, prefix) in [(README, ""), (root, "rspice ")] {
        let mut readme = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let write = std::env::var_os("RSPICE_WRITE_SUPPORT_TABLE").is_some();
        let mut update = |start: &str, finish: &str, expected: String| {
            let begin = readme.find(start).expect("missing table start") + start.len();
            let end = begin + readme[begin..].find(finish).expect("missing table end");
            if write {
                readme.replace_range(begin..end, &expected);
            } else {
                assert_eq!(
                    readme[begin..end],
                    expected,
                    "refresh {path} with RSPICE_WRITE_SUPPORT_TABLE=1"
                );
            }
        };
        update(COMMANDS_BEGIN, COMMANDS_END, command_table(prefix));
        if path == README {
            update(BEGIN, END, format!("\n\n{}\n\n", gaps()));
        }
        if write {
            std::fs::write(path, readme).expect("manual is writable");
        }
    }
}
