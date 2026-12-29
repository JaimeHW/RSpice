use super::*;
use crate::analysis_type::AnalysisType;
use crate::provenance::{
    AnalysisResultStepCoordinate, AnalysisResultSweptAxis, AnalysisResultTrial,
};
use crate::run::ExecutionTarget;
use crate::run_facts::RunFacts;
use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, DerivedAnalysisIdentity, ObjectRevision,
};

fn run(number: u64) -> SimulationRun {
    SimulationRun::new(number, 0.0, ExecutionTarget::LocalDesktop)
}

fn point(celsius: f64) -> AnalysisResultPvtPoint {
    AnalysisResultPvtPoint::new("", None, celsius, None, celsius == 27.0).unwrap()
}

/// The solve of `authored` a run named `role` made at `point`.
fn solve(
    authored: AnalysisInstanceId,
    role: &str,
    label: &str,
    point: AnalysisResultPvtPoint,
) -> AnalysisResult {
    let execution = if role.is_empty() {
        authored
    } else {
        DerivedAnalysisIdentity::new(authored, role)
            .unwrap()
            .instance_id()
    };
    AnalysisResult::new(0, AnalysisType::Transient, label, 0.0).with_provenance(
        AnalysisResultProvenance::new_with_authored_source_domain(
            AnalysisResultSourceDomain::SimulationPlan,
            execution,
            authored,
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([1; 32]),
            Vec::new(),
        )
        .unwrap()
        .with_pvt_point(Some(point)),
    )
}

/// A run of `authored` at each temperature, its solves named by `roles`.
fn temperatures(
    number: u64,
    authored: AnalysisInstanceId,
    tag: &str,
    celsius: &[f64],
) -> SimulationRun {
    let mut run = run(number);
    for (index, celsius) in celsius.iter().enumerate() {
        run.add_analysis(solve(
            authored,
            &format!("{tag}/{index}/{celsius}"),
            &format!("Transient at {celsius}"),
            point(*celsius),
        ));
    }
    run
}

/// The label of what answers in `other` to the analysis at `index` of `run`,
/// which is one answer whether it is asked for alone or with all the others.
fn found<'a>(
    run: &SimulationRun,
    index: usize,
    other: &'a SimulationRun,
) -> Result<&'a str, NoCounterpart> {
    let answer = counterpart(run, &run.analyses[index], other);
    let with_the_others = counterparts(run, other)[index];
    let with_the_others = with_the_others.map(|at| std::ptr::from_ref(&other.analyses[at]));
    assert_eq!(with_the_others, answer.map(std::ptr::from_ref));
    answer.map(|analysis| analysis.label.as_str())
}

#[test]
fn a_corner_answers_to_the_same_corner_and_never_to_the_last() {
    let authored = AnalysisInstanceId::new();
    let first = temperatures(1, authored, "a", &[-40.0, 27.0, 125.0]);
    let again = temperatures(2, authored, "a", &[-40.0, 27.0, 125.0]);
    assert_eq!(found(&again, 0, &first), Ok("Transient at -40"));
    assert_eq!(found(&again, 2, &first), Ok("Transient at 125"));

    // A value added in front, or an edited model, gives every point another
    // identity; its conditions still say which it is.
    let moved = temperatures(3, authored, "b", &[-55.0, -40.0, 27.0, 125.0]);
    assert_eq!(found(&moved, 1, &first), Ok("Transient at -40"));
    assert_eq!(found(&first, 1, &moved), Ok("Transient at 27"));

    // A point the other run never solved has no answer there, and says so.
    let absent = found(&moved, 0, &first).unwrap_err();
    assert_eq!(absent, NoCounterpart::Point);
    assert_eq!(
        absent.sentence(&moved.analyses[0], "Run 1"),
        "Run 1 has no result of this analysis at -55 °C."
    );
}

#[test]
fn a_run_at_one_point_answers_to_the_nominal_corner() {
    let authored = AnalysisInstanceId::new();
    let mut one = run(1);
    one.add_analysis(solve(authored, "", "Transient", point(27.0)));
    let corners = temperatures(2, authored, "a", &[-40.0, 27.0, 125.0]);
    assert_eq!(found(&one, 0, &corners), Ok("Transient at 27"));
    assert_eq!(found(&corners, 1, &one), Ok("Transient"));
    assert_eq!(found(&corners, 2, &one), Err(NoCounterpart::Point));

    // A run with no points of its own ran at the test's own temperature. The
    // nominal point answers to it only where the run set lists that one.
    let mut plain = run(4);
    let solved = solve(authored, "", "Transient", point(27.0));
    let nowhere = solved.provenance.clone().unwrap().with_pvt_point(None);
    plain.add_analysis(solved.with_provenance(nowhere));
    let set = |number: u64, stands_in: bool| {
        let mut set = run(number);
        let nominal = AnalysisResultPvtPoint::new("", None, -40.0, None, true)
            .unwrap()
            .standing_in(stands_in);
        set.add_analysis(solve(authored, "a", "Nominal", nominal));
        set.add_analysis(solve(authored, "b", "Hot", point(125.0)));
        set
    };
    let (own, first_listed) = (set(5, false), set(6, true));
    assert_eq!(found(&plain, 0, &own), Ok("Nominal"));
    assert_eq!(found(&own, 0, &plain), Ok("Transient"));
    let absent = Err(NoCounterpart::Point);
    assert_eq!(found(&plain, 0, &first_listed), absent);
    assert_eq!(found(&first_listed, 0, &plain), absent);

    // Two runs of one point each compare whatever their conditions are.
    let mut hot = run(3);
    hot.add_analysis(solve(authored, "", "Transient", point(85.0)));
    assert_eq!(found(&hot, 0, &one), Ok("Transient"));
}

#[test]
fn a_condition_is_one_number_however_a_run_came_to_it() {
    let authored = AnalysisInstanceId::new();
    let at = |number: u64, supply: Option<f64>, celsius: f64, nominal: bool| {
        let point = AnalysisResultPvtPoint::new("", supply, celsius, None, nominal).unwrap();
        let mut run = run(number);
        run.add_analysis(solve(authored, &format!("run {number}"), "One", point));
        run
    };
    let same = |one: &SimulationRun, other: &SimulationRun, expected: bool| {
        let expected = expected.then_some("One").ok_or(NoCounterpart::Point);
        assert_eq!(found(one, 0, other), expected);
        assert_eq!(found(other, 0, one), expected);
    };
    let sum = at(1, Some(0.1 + 0.2), 85.0, false);
    same(&sum, &at(2, Some(0.3), 85.0, false), true);
    same(&sum, &at(3, Some(0.300_001), 85.0, false), false);
    // Halfway between two numbers of single precision, and either side.
    let halfway = 1.0 + f64::from(f32::EPSILON) / 2.0;
    let (below, above) = (halfway * (1.0 - 4e-13), halfway * (1.0 + 4e-13));
    assert_ne!(below as f32, above as f32);
    same(
        &at(4, Some(below), 85.0, false),
        &at(5, Some(above), 85.0, false),
        true,
    );
    // A supply left alone is the design's own, which the nominal point is at.
    let own = at(6, None, 85.0, false);
    same(&own, &at(7, Some(1.8), 85.0, true), true);
    same(&own, &at(8, Some(1.8), 85.0, false), false);
}

#[test]
fn an_analysis_the_other_run_did_not_run_has_no_answer() {
    let mut one = run(1);
    one.add_analysis(solve(
        AnalysisInstanceId::new(),
        "",
        "Transient",
        point(27.0),
    ));
    let mut two = run(2);
    two.add_analysis(solve(
        AnalysisInstanceId::new(),
        "",
        "Start-up",
        point(27.0),
    ));
    let absent = found(&two, 0, &one).unwrap_err();
    assert_eq!(absent, NoCounterpart::Analysis);
    assert_eq!(
        absent.sentence(&two.analyses[0], "Run 1"),
        "Run 1 has no result of Start-up."
    );
}

#[test]
fn a_trial_answers_to_the_same_draw_alone() {
    let authored = AnalysisInstanceId::new();
    let trials = |number: u64, seed: u64, trials: &[u64]| {
        let mut run = run(number);
        for (index, trial) in trials.iter().enumerate() {
            run.add_analysis(solve(
                authored,
                &format!("trial/{index}"),
                &format!("Trial {trial}"),
                point(27.0)
                    .with_corner(Some(format!("Trial {trial}")))
                    .unwrap()
                    .with_trial(Some(AnalysisResultTrial {
                        number: *trial,
                        seed,
                    })),
            ));
        }
        run
    };
    let first = trials(1, 3, &[1, 2, 3]);
    // The identity of a solve does not hold its trial: the place of trial 3
    // here is trial 1's there.
    let later = trials(2, 3, &[3, 4]);
    assert_eq!(found(&later, 0, &first), Ok("Trial 3"));
    assert_eq!(found(&later, 1, &first), Err(NoCounterpart::Point));
    let other_seed = trials(3, 4, &[1, 2, 3]);
    let absent = found(&other_seed, 0, &first).unwrap_err();
    assert_eq!(
        absent.sentence(&other_seed.analyses[0], "Run 1"),
        "Run 1 has no result of this analysis at Trial 1 (27 °C) drawn with seed 4."
    );
}

#[test]
fn a_swept_part_is_found_by_its_value() {
    let authored = AnalysisInstanceId::new();
    let sweep = |number: u64, tag: &str, values: &[&str]| {
        let mut run = run(number);
        for (index, value) in values.iter().enumerate() {
            run.add_analysis(solve(
                authored,
                &format!("{tag}/{index}"),
                &format!("R1 = {value}"),
                point(27.0)
                    .with_swept_values(vec![AnalysisResultSweptValue {
                        axis: AnalysisResultSweptAxis::Parameter,
                        name: "R1".into(),
                        value: (*value).into(),
                    }])
                    .unwrap(),
            ));
        }
        run
    };
    let first = sweep(1, "a", &["1k", "2k"]);
    let second = sweep(2, "b", &["2k", "3k"]);
    assert_eq!(found(&second, 0, &first), Ok("R1 = 2k"));
    assert_eq!(found(&second, 1, &first), Err(NoCounterpart::Point));
}

/// A run of the deck `file`: an operating point, then two transients at each
/// value of the resistor it steps. Every analysis of an edited deck has a new
/// identity.
fn deck(number: u64, file: &str, ohms: &[f64]) -> SimulationRun {
    let mut run = run(number);
    run.facts = Some(RunFacts {
        deck: file.into(),
        ..RunFacts::default()
    });
    let mut add = |kind: AnalysisType, label: &str, member: Option<AnalysisResultFamilyMember>| {
        run.add_analysis(
            AnalysisResult::new(0, kind, label, 0.0).with_provenance(
                AnalysisResultProvenance::new_with_source_domain(
                    AnalysisResultSourceDomain::ManualDeck,
                    AnalysisInstanceId::new(),
                    ObjectRevision::INITIAL,
                    ContentDigest::from_bytes([2; 32]),
                    Vec::new(),
                )
                .unwrap()
                .with_family_member(member)
                .unwrap(),
            ),
        );
    };
    add(AnalysisType::DcOp, "OP", None);
    for (index, value) in ohms.iter().enumerate() {
        for transient in ["first", "second"] {
            add(
                AnalysisType::Transient,
                &format!("{transient} at {value}"),
                Some(AnalysisResultFamilyMember::StepPoint {
                    index,
                    coordinate: vec![AnalysisResultStepCoordinate {
                        name: "r".into(),
                        value: *value,
                        unit: String::new(),
                    }],
                }),
            );
        }
    }
    run
}

#[test]
fn an_edited_deck_answers_to_its_earlier_run_by_kind_place_and_step() {
    let before = deck(1, "C:/decks/rc.cir", &[1e3, 2e3]);
    let after = deck(2, "C:/decks/rc.cir", &[2e3, 3e3]);
    assert_eq!(found(&after, 0, &before), Ok("OP"));
    assert_eq!(found(&after, 1, &before), Ok("first at 2000"));
    assert_eq!(found(&after, 2, &before), Ok("second at 2000"));
    let absent = found(&after, 3, &before).unwrap_err();
    assert_eq!(
        absent.sentence(&after.analyses[3], "Run 1"),
        "Run 1 has no result of this analysis at r=3k."
    );

    let another = deck(3, "C:/decks/amp.cir", &[1e3, 2e3]);
    assert_eq!(found(&another, 0, &before), Err(NoCounterpart::Analysis));
}

#[test]
fn imported_results_answer_to_each_other_by_kind_and_name() {
    let imported = |number: u64, labels: &[&str]| {
        let mut run = run(number);
        for label in labels {
            run.add_analysis(AnalysisResult::new(0, AnalysisType::Ac, *label, 0.0));
        }
        run
    };
    let pair = imported(1, &["low band", "high band"]);
    assert_eq!(
        found(&imported(2, &["high band"]), 0, &pair),
        Ok("high band")
    );
    assert_eq!(
        found(&imported(3, &["AC"]), 0, &pair),
        Err(NoCounterpart::Analysis),
        "either would be a guess"
    );
    assert_eq!(
        found(&imported(4, &["AC"]), 0, &imported(5, &["bode"])),
        Ok("bode")
    );
}

/// `V(out)@"Run 1"` reads the same corner of Run 1, and where Run 1 has no
/// such corner the expression says that, not that there is no such run.
#[test]
fn an_expression_reads_the_same_corner_of_the_run_it_names() {
    use crate::calculator::datasets::RunDatasets;
    use crate::calculator::retained::DatasetSource;
    use crate::waveform::RetainedWaveform;

    let authored = AnalysisInstanceId::new();
    let run = |number: u64, tag: &str, celsius: &[f64]| {
        let mut run = temperatures(number, authored, tag, celsius);
        for (analysis, celsius) in run.analyses.iter_mut().zip(celsius) {
            analysis.waveforms = vec![RetainedWaveform::new(
                "V(out)",
                vec![0.0, 1.0],
                vec![*celsius, *celsius],
            )];
        }
        run
    };
    let retained = [
        run(1, "a", &[-40.0, 27.0, 125.0]),
        run(2, "b", &[-55.0, -40.0, 125.0]),
    ];
    let own = &retained[1];
    let read = |analysis: usize| {
        RunDatasets::of(own, &own.analyses[analysis], &retained, None).waveform_on(
            "V(out)",
            "Run 1",
            &[0.0, 1.0],
        )
    };
    let cold = read(1).unwrap();
    assert_eq!(cold.y.in_memory().unwrap(), &[-40.0, -40.0][..]);
    assert_eq!(
        read(0).unwrap_err().to_string(),
        "Identifier not found: V(out)@Run 1: Run 1 has no result of this analysis at -55 °C."
    );
}

/// The counterparts of a whole run are those of its analyses one by one,
/// where a corner was put in before the others, where the trials were drawn
/// from another seed and where a deck was edited.
#[test]
fn the_counterparts_of_a_run_are_those_of_its_analyses() {
    let authored = AnalysisInstanceId::new();
    let before = temperatures(1, authored, "point", &[-40.0, 27.0, 125.0]);
    let after = temperatures(2, authored, "point", &[-40.0, 0.0, 27.0, 125.0]);
    assert_eq!(
        counterparts(&after, &before),
        [Ok(0), Err(NoCounterpart::Point), Ok(1), Ok(2)]
    );
    assert_eq!(counterparts(&before, &after), [Ok(0), Ok(2), Ok(3)]);

    let trials = |number: u64, seed: u64| {
        let mut run = run(number);
        for trial in 1..=3 {
            run.add_analysis(solve(
                authored,
                &format!("trial/{trial}"),
                "Transient",
                point(27.0).with_trial(Some(AnalysisResultTrial {
                    number: trial,
                    seed,
                })),
            ));
        }
        run
    };
    assert_eq!(
        counterparts(&trials(1, 7), &trials(2, 7)),
        [Ok(0), Ok(1), Ok(2)]
    );
    assert_eq!(
        counterparts(&trials(1, 7), &trials(2, 8)),
        [Err(NoCounterpart::Point); 3]
    );

    // The deck steps from another value on, so its first point is the
    // earlier run's second, and one of its transients is new there.
    let before = deck(1, "C:/decks/rc.cir", &[1e3, 2e3]);
    let after = deck(2, "C:/decks/rc.cir", &[2e3, 3e3]);
    assert_eq!(
        counterparts(&after, &before),
        [
            Ok(0),
            Ok(3),
            Ok(4),
            Err(NoCounterpart::Point),
            Err(NoCounterpart::Point)
        ]
    );
    let mut longer = deck(3, "C:/decks/rc.cir", &[2e3]);
    longer.add_analysis(longer.analyses[2].clone());
    assert_eq!(
        counterparts(&longer, &before),
        [Ok(0), Ok(3), Ok(4), Err(NoCounterpart::Point)]
    );
    let another = deck(4, "C:/decks/amp.cir", &[1e3, 2e3]);
    assert_eq!(
        counterparts(&another, &before),
        [Err(NoCounterpart::Analysis); 5]
    );
}
