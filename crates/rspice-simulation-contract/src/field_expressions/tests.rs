use super::*;
use crate::analysis_kind::AnalysisKind;
use crate::plan_model::SimulationPlan;

fn transient(stop: &str, step: &str) -> AnalysisDraft {
    let AnalysisDraft::Transient(mut draft) = AnalysisDraft::for_kind(AnalysisKind::Transient)
    else {
        unreachable!("a transient's draft is a transient's")
    };
    draft.stop = stop.to_owned();
    draft.step = step.to_owned();
    AnalysisDraft::Transient(draft)
}

fn times_of(draft: &AnalysisDraft) -> (&str, &str) {
    let AnalysisDraft::Transient(draft) = draft else {
        unreachable!("a transient's draft is a transient's")
    };
    (&draft.stop, &draft.step)
}

/// `tstop` is 10 us and `n` three; every other expression gives no number.
fn value(expression: &str) -> Result<f64, String> {
    match expression {
        "tstop" => Ok(1e-5),
        "tstop/1000" => Ok(1e-8),
        "n" => Ok(3.000_000_000_000_000_4),
        "1/0" => Ok(f64::INFINITY),
        other => Err(format!("{other} is not defined in the active test.")),
    }
}

#[test]
fn an_expression_in_a_field_becomes_its_number_and_plain_text_stays() {
    let mut draft = transient("{tstop}", "{ tstop/1000 }");
    assert!(reads_expressions(&draft));
    assert_eq!(names_read_by(&draft), ["tstop"]);
    assert!(work_out(&mut draft, &mut value).is_empty());
    let (stop, step) = times_of(&draft);
    assert_eq!(stop.parse(), Ok(1e-5));
    assert_eq!(step.parse(), Ok(1e-8));
    assert!(!reads_expressions(&draft));

    let plain = transient("10u", "1n");
    let mut same = plain.clone();
    assert!(!reads_expressions(&plain));
    assert!(work_out(&mut same, &mut |_| unreachable!("nothing to work out")).is_empty());
    assert_eq!(times_of(&same), ("10u", "1n"));
}

/// A list keeps its plain entries, and a count loses the last digits an
/// expression leaves behind.
#[test]
fn a_list_keeps_its_other_entries_and_a_count_is_whole() {
    assert_eq!(
        worked_out_text("1u, {tstop} 20u", &mut value),
        Ok("1u, 0.00001 20u".to_owned())
    );
    assert_eq!(worked_out_text("{n}", &mut value), Ok("3".to_owned()));
}

#[test]
fn text_that_gives_no_number_says_why() {
    for (text, reason) in [
        ("{vdd}", "vdd is not defined in the active test."),
        ("{1/0}", "{1/0} does not give a number."),
        ("{tstop", "A brace in {tstop has no partner."),
        ("tstop}", "A brace in tstop} has no partner."),
        ("{n}k", "Write the whole value inside the braces of {n}."),
        ("-{n}", "Write the whole value inside the braces of {n}."),
        ("{n}{n}", "Write the whole value inside the braces of {n}."),
    ] {
        assert_eq!(
            worked_out_text(text, &mut value),
            Err(reason.to_owned()),
            "{text}"
        );
    }
}

/// The reason stands at the field the draft refuses, and a field the
/// analysis does not read is not refused for its expression.
#[test]
fn a_field_states_its_expressions_reason_where_it_is_refused() {
    let mut draft = transient("{missing}", "1n");
    let AnalysisDraft::Transient(tran) = &mut draft else {
        unreachable!("a transient's draft is a transient's")
    };
    // Its noise is off, so nothing reads this.
    tran.noise.fmax = "{also_missing}".to_owned();
    let unreadable = work_out(&mut draft, &mut value);
    assert_eq!(unreadable.len(), 2);
    let AnalysisDraft::Transient(tran) = &draft else {
        unreachable!("a transient's draft is a transient's")
    };
    assert_eq!(
        with_reasons(tran.time_refusals(), &unreadable),
        [FieldRefusal::at(
            "Stop time",
            "missing is not defined in the active test."
        )]
    );

    let AnalysisDraft::Fft(mut fft) = AnalysisDraft::for_kind(AnalysisKind::Fft) else {
        unreachable!("an FFT's draft is an FFT's")
    };
    fft.start = "{missing}".to_owned();
    let mut draft = AnalysisDraft::Fft(fft);
    let unreadable = work_out(&mut draft, &mut value);
    assert_eq!(
        with_reasons(draft.manifest_refusals(), &unreadable),
        [FieldRefusal::whole(
            "From: missing is not defined in the active test."
        )]
    );
}

/// Every kind's fields are reached: each number field a fresh draft fills
/// in can hold an expression instead.
#[test]
fn every_kind_of_analysis_reads_expressions() {
    for kind in AnalysisKind::ALL {
        let mut draft = AnalysisDraft::for_kind(kind);
        let mut fields = 0;
        number_fields(&mut draft, &mut |_, text| {
            fields += 1;
            "{tstop}".clone_into(text);
        });
        // A pole-zero analysis at the operating point has no number.
        assert_eq!(fields > 0, kind != AnalysisKind::PoleZero, "{kind:?}");
        assert!(work_out(&mut draft, &mut value).is_empty(), "{kind:?}");
        assert!(!reads_expressions(&draft), "{kind:?}");
    }
}

/// A name or an expression is stored in braces whether it was typed in them
/// or not; a number, with its scale or its unit, and the word that leaves a
/// field to the analysis are stored as they are.
#[test]
fn what_is_typed_without_braces_is_stored_in_them() {
    for (typed, stored) in [
        ("tstop", "{tstop}"),
        (" 2 * tstop ", "{2 * tstop}"),
        ("min(tstop, 10u)", "{min(tstop, 10u)}"),
        ("1u, tstop, {n}", "1u, {tstop}, {n}"),
        ("{tstop}", "{tstop}"),
        ("10u", "10u"),
        ("10Meg", "10Meg"),
        ("10 us", "10 us"),
        ("1 us, 20 us", "1 us, 20 us"),
        ("auto", "auto"),
        ("", ""),
    ] {
        let mut draft = transient(typed, "1n");
        brace_expressions(&mut draft);
        assert_eq!(times_of(&draft), (stored, "1n"), "{typed}");
    }
}

#[test]
fn a_typed_expression_is_told_from_a_number_and_from_what_does_not_read() {
    for text in ["tstop", "{tstop}", "2*n", "{2*n}"] {
        assert_eq!(is_typed_expression(text), Ok(true), "{text}");
    }
    for text in ["10u", "-5", "1.2.3", "10 kz", "auto"] {
        assert_eq!(is_typed_expression(text), Ok(false), "{text}");
    }
    assert_eq!(
        is_typed_expression("{tstop"),
        Err("A brace in {tstop has no partner.".to_owned())
    );
    let reason = is_typed_expression("{2*}").expect_err("half an expression");
    assert!(reason.starts_with("{2*} does not read: "), "{reason}");
}

/// An analysis that is added reads the one whose time a variable sets, and
/// no second one is made for it. A setting that is wrong as it stands still
/// refuses the pair.
#[test]
fn an_analysis_is_bound_to_one_that_reads_a_variable() {
    for (stop, analyses) in [("{tstop}", 2), ("soon", 3)] {
        let mut plan = SimulationPlan::new();
        let transient_id = plan.instances()[0].id();
        plan.edit(transient_id, |draft| *draft = transient(stop, "10n"))
            .expect("its settings");
        let fft = AnalysisDraft::for_kind(AnalysisKind::Fft);
        let (fft, _) = plan
            .insert_with_prerequisites(fft, 1)
            .expect("an FFT is added");
        assert_eq!(plan.instances().len(), analyses, "{stop}");
        let reads = plan.instance(fft).expect("the FFT").dependencies();
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].target() == transient_id, analyses == 2, "{stop}");
    }
}
