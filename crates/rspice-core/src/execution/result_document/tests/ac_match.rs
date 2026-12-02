use super::*;
use serde_json::{Value, json};

#[test]
fn an_ac_mismatch_document_reads_back_what_it_writes() {
    let document = document_for(AnalysisResultKind::AcMatch);
    let text = serde_json::to_string(&document).unwrap();
    let decoded = AnalysisResultDocument::from_json(&text).expect("the document reads back");
    assert_eq!(decoded, document);

    let raw: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(raw["payload"]["family"], "acmatch");
    assert_eq!(raw["axes"][0]["kind"], "frequency");
    // Where the response is zero, magnitude and phase are missing samples,
    // never a placeholder number.
    assert_eq!(raw["signals"][2]["values"]["samples"][1], Value::Null);
    assert_eq!(raw["signals"][3]["values"]["samples"][1], Value::Null);
    let contribution = &raw["payload"]["contributors"][0]["contributions"][0];
    assert_eq!(contribution["real"], json!(3.0e-3));
    assert_eq!(contribution["imaginary"], json!(4.0e-3));
}

#[test]
fn ac_mismatch_reports_reject_contradictory_quantities_at_decode() {
    let original: Value = serde_json::to_value(document_for(AnalysisResultKind::AcMatch)).unwrap();
    for case in [
        "zero-multiplier",
        "missing-deviation",
        "negative-spread",
        "negative-parameter-sigma",
        "duplicate",
        "rank",
        "short",
        "contribution",
        "share",
        "axis",
    ] {
        let mut raw = original.clone();
        match case {
            "zero-multiplier" => raw["payload"]["sigmaMultiplier"] = json!(0.0),
            "missing-deviation" => raw["signals"][1]["values"]["samples"][0] = Value::Null,
            "negative-spread" => raw["signals"][2]["values"]["samples"][0] = json!(-3.0e-3),
            "negative-parameter-sigma" => {
                raw["payload"]["contributors"][0]["sigmaParameter"] = json!(-5.0e-3)
            }
            "duplicate" => raw["payload"]["contributors"][1]["instance"] = json!("m1"),
            "rank" => {
                let contributors = raw["payload"]["contributors"].as_array_mut().unwrap();
                contributors.swap(0, 1);
            }
            "short" => {
                raw["payload"]["contributors"][1]["shares"]
                    .as_array_mut()
                    .unwrap()
                    .pop();
            }
            "contribution" => {
                raw["payload"]["contributors"][0]["contributions"][0]["real"] = json!(6.0e-3)
            }
            "share" => {
                raw["payload"]["contributors"][0]["shares"][1] = json!(0.75);
                raw["payload"]["contributors"][1]["shares"][1] = json!(0.75);
            }
            "axis" => raw["axes"][0]["kind"] = json!("time"),
            _ => panic!("case"),
        }
        assert!(
            AnalysisResultDocument::from_json(&raw.to_string()).is_err(),
            "{case}"
        );
    }
}

#[test]
fn a_trimmed_or_correlated_list_is_not_held_to_the_whole_spread() {
    // A list the card trimmed, or one whose variables were drawn together,
    // does not sum to the deviation on its own, and is not refused for it.
    for trim in [true, false] {
        let mut result = ac_match_result();
        if trim {
            result.contributors.truncate(1);
        } else {
            result.applied_correlations_mismatch = 1;
            result.contributors[0].shares = vec![1.25, 0.75];
        }
        AnalysisResultDocument::from_ac_match(instance(AnalysisKind::AcMatch), &result)
            .unwrap()
            .build()
            .unwrap_or_else(|error| panic!("trim {trim}: {error}"));
    }
}
