//! The authored `.ACMATCH` card.
//!
//! The sweep comes first and reads as `.AC`'s does; every field after it is
//! `.DCMATCH`'s, read by the same keyword grammar, so the two mismatch
//! analyses name their output, scopes and report limits one way.

use super::dcmatch_card::parse_mismatch_report;
use super::*;

const CARD: AnalysisCard = AnalysisCard::AcMatch;

/// Parse `.ACMATCH DEC|OCT|LIN <points> <fstart> <fstop>
/// OUT=V(node[,ref])|I(element) [<.DCMATCH keyword>=<value> ...]`.
pub(super) fn parse_acmatch_command(
    stream: &mut TokenStream,
    line_num: usize,
    params: &ParamContext,
) -> Result<AnalysisCommand, ParseError> {
    let variation = match &stream.peek().kind {
        TokenKind::Ident(word) => match word.to_ascii_uppercase().as_str() {
            "DEC" => Some(FreqVariation::Dec),
            "OCT" => Some(FreqVariation::Oct),
            "LIN" => Some(FreqVariation::Lin),
            _ => None,
        },
        _ => None,
    };
    let Some(variation) = variation else {
        return Err(ParseError::Syntax {
            line: line_num,
            message: format!(
                "{CARD} starts with its sweep: DEC, OCT or LIN, then the point count and the \
                 start and stop frequencies, as .AC writes them"
            ),
        });
    };
    stream.advance();
    let points = expect_positive_usize_value(stream, line_num, params, ".ACMATCH point count")?;
    let start_freq = expect_value(stream, line_num, params)?;
    let stop_freq = expect_value(stream, line_num, params)?;
    let report = parse_mismatch_report(stream, line_num, params, CARD)?;
    Ok(AnalysisCommand::AcMatch(Box::new(AcMatchCard {
        variation,
        points,
        start_freq,
        stop_freq,
        report,
    })))
}

#[cfg(test)]
mod tests {
    use crate::netlist::{AcMatchCard, AnalysisCommand, DcMatchCard, FreqVariation, Netlist};

    const CIRCUIT: &str = "V1 in 0 1 AC 1\nR1 in out 1k\nC1 out 0 1n\n";

    fn card(source: &str) -> AcMatchCard {
        let netlist = Netlist::parse(&format!("acmatch card\n{CIRCUIT}{source}\n.end\n"))
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        match netlist.analyses.as_slice() {
            [AnalysisCommand::AcMatch(card)] => (**card).clone(),
            other => panic!("expected one .ACMATCH, got {other:?}"),
        }
    }

    fn refusal(source: &str) -> String {
        Netlist::parse(&format!("acmatch card\n{CIRCUIT}{source}\n.end\n"))
            .expect_err("card is refused")
            .to_string()
    }

    #[test]
    fn an_acmatch_card_reads_the_ac_sweep_and_the_dcmatch_fields() {
        let bound = card(
            ".ACMATCH DEC 10 1 1MEG OUT=V(out,in) MISMATCH=no PROCESS=yes CONTRIBUTORS=3 \
             THRESHOLD=0.25 SIGMA=6",
        );
        assert_eq!(bound.variation, FreqVariation::Dec);
        assert_eq!(bound.points, 10);
        assert_eq!(bound.start_freq, 1.0);
        assert_eq!(bound.stop_freq, 1.0e6);
        assert_eq!(bound.report.output_node, "OUT");
        assert_eq!(bound.report.reference_node.as_deref(), Some("IN"));
        assert!(!bound.report.mismatch);
        assert!(bound.report.process);
        assert_eq!(bound.report.contributor_limit, 3);
        assert_eq!(bound.report.threshold, 0.25);
        assert_eq!(bound.report.sigma_multiplier, 6.0);
    }

    #[test]
    fn an_acmatch_card_defaults_its_report_as_dcmatch_does() {
        let bound = card(".acmatch lin 5 0 1k out=v(out)");
        assert_eq!(bound.variation, FreqVariation::Lin);
        assert_eq!(bound.report, DcMatchCard::voltage_probe("OUT"));
        let current = card(".ACMATCH OCT 4 1k 8k OUT=I(V1)");
        assert!(current.report.output_is_current);
        assert_eq!(current.report.output_node, "V1");
    }

    #[test]
    fn an_acmatch_card_reads_back_what_it_writes() {
        for source in [
            ".ACMATCH DEC 10 1 1MEG OUT=V(out,in) MISMATCH=no PROCESS=yes CONTRIBUTORS=3 \
             THRESHOLD=0.25 SIGMA=6 MOMENT_RELTOL=1e-4 MOMENT_MAX_POINTS=4096",
            ".ACMATCH LIN 7 0 12.5k OUT=I(V1)",
            ".ACMATCH OCT 3 0.1 1.6 OUT=V(out)",
        ] {
            let parsed = card(source);
            let written = parsed.directive();
            assert_eq!(card(&written), parsed, "{source} was written as {written}");
        }
    }

    #[test]
    fn an_acmatch_card_without_a_sweep_or_an_output_is_refused() {
        let no_sweep = refusal(".ACMATCH OUT=V(out)");
        assert!(
            no_sweep.contains(".ACMATCH starts with its sweep"),
            "{no_sweep}"
        );
        let no_output = refusal(".ACMATCH DEC 10 1 1k");
        assert!(
            no_output.contains("missing required field OUT"),
            "{no_output}"
        );
        let zero_points = refusal(".ACMATCH DEC 0 1 1k OUT=V(out)");
        assert!(zero_points.contains("point count"), "{zero_points}");
        let unknown = refusal(".ACMATCH DEC 10 1 1k OUT=V(out) NSIGMA=3");
        assert!(unknown.contains("unknown keyword 'NSIGMA'"), "{unknown}");
    }
}
