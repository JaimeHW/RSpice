use super::*;

fn parsed(deck: &str) -> Netlist {
    Netlist::parse(deck).expect("deck parses")
}

#[test]
fn trials_are_the_cards_own_numbers_varied_as_the_deck_states() {
    let deck =
        "mc\n.param r={agauss(1k,100,1)}\nV1 a 0 1\nR1 a 0 {r}\n.mc 3 seed 9\n.tran 1n 10n\n.end\n";
    let members = monte_carlo_members(&parsed(deck)).unwrap();
    let indices: Vec<_> = members
        .iter()
        .map(|member| match member.member {
            FamilyMember::MonteCarloTrial {
                index,
                redraws_functions: true,
                varies_parameters: false,
            } => index,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(indices, [0, 1, 2]);
    assert!(members.iter().all(|member| member.coordinate.is_empty()));

    let draws =
        member_parameters(&Engine::new(Default::default()), &parsed(deck), &members).unwrap();
    assert_eq!(draws.len(), 3);
    assert_ne!(draws[0]["r"], draws[1]["r"], "each trial draws its own r");
}

#[test]
fn a_deck_with_no_statistics_and_no_named_parameter_is_refused() {
    let deck = "mc\n.param r=1k vcc=5\nV1 a 0 {vcc}\nR1 a 0 {r}\n.mc 3\n.tran 1n 10n\n.end\n";
    // Nor is a statistic in a comment, or one no device reads, its variation.
    let unread = deck.replace(
        ".mc 3",
        "* r={agauss(1k,100,1)}\n.param spare={agauss(1,0.1,1)}\n.model dx d(is={agauss(1f,1a,1)})\n.mc 3",
    );
    for deck in [deck, &unread] {
        let refusal = monte_carlo_members(&parsed(deck)).unwrap_err();
        assert!(
            refusal.contains("the .mc card has nothing to vary"),
            "{refusal}"
        );
    }
}

/// Every statistical function the engine draws from is the deck's own
/// variation, `mc()` and one with a space before its bracket among them,
/// beside a parameter the card names too.
#[test]
fn every_statistical_function_the_engine_knows_is_a_decks_variation() {
    for spread in [
        "mc(1k,0.05)",
        "gauss (1k,0.05,1)",
        "agauss(1k,50,1)",
        "unif(1k,0.05)",
        "aunif(1k,50)",
        "limit(1k,50)",
    ] {
        for (card, varies) in [(".mc 3 seed 9", false), (".mc 3 seed 9 params vcc", true)] {
            let deck = format!(
                "mc\n.param r={{{spread}}} vcc=5\nV1 a 0 {{vcc}}\nR1 a 0 {{r}}\n{card}\n.tran 1n 10n\n.end\n"
            );
            let members = monte_carlo_members(&parsed(&deck))
                .unwrap_or_else(|refusal| panic!("{spread} with {card}: {refusal}"));
            assert_eq!(members.len(), 3, "{spread} with {card}");
            assert!(
                members.iter().all(|member| matches!(
                    member.member,
                    FamilyMember::MonteCarloTrial {
                        redraws_functions: true,
                        varies_parameters,
                        ..
                    } if varies_parameters == varies
                )),
                "{spread} with {card}: {members:?}"
            );
        }
    }
}

/// The spread a model card states is the deck's own variation, and a member
/// solved alone draws what it draws in the study.
#[test]
fn a_deck_whose_model_states_a_tolerance_varies_by_it() {
    let deck = "mc\n.param vcc=5\n.model rm r(r=1 dev=5%)\nV1 a 0 {vcc}\nR1 a 0 rm 1k\n.mc 3 seed 9\n.tran 1n 10n\n.end\n";
    let members = monte_carlo_members(&parsed(deck)).unwrap();
    assert!(members.iter().all(|member| matches!(
        member.member,
        FamilyMember::MonteCarloTrial {
            redraws_functions: false,
            varies_parameters: false,
            ..
        }
    )));
}

#[test]
fn points_carry_the_value_each_swept_axis_takes() {
    let deck = "step\n.param r=1k\nV1 a 0 1\nR1 a 0 {r}\n.step param r list 1k 2k 3k\n.tran 1n 10n\n.end\n";
    let netlist = parsed(deck);
    let members = step_members(&netlist, &ResourceLimits::default()).unwrap();
    assert_eq!(members.len(), 3);
    for (index, (member, value)) in members.iter().zip([1e3, 2e3, 3e3]).enumerate() {
        assert_eq!(member.member, FamilyMember::StepPoint { index });
        assert_eq!(member.coordinate, [("r".to_owned(), value, "")]);
    }
    let resolved = member_parameters(&Engine::new(Default::default()), &netlist, &members).unwrap();
    assert_eq!(resolved[2]["r"], 3e3);
}

/// A swept device's value and the temperature carry the unit the swept thing
/// names, so a legend reads `r1=2kΩ` and `temp=125°C`; a parameter's unit is
/// never stated, so it carries none.
#[test]
fn a_swept_device_or_temperature_carries_its_unit() {
    let coordinates = |deck: &str| {
        step_members(&parsed(deck), &ResourceLimits::default())
            .unwrap()
            .into_iter()
            .map(|member| member.coordinate)
            .collect::<Vec<_>>()
    };
    let base = "units\n.param r=1k\nV1 a 0 1\nR1 a 0 {r}\nC1 a 0 1p\n.tran 1n 10n\n";
    assert_eq!(
        coordinates(&format!("{base}.step R1 list 1k 2k\n.end\n")),
        [
            vec![("r1".to_owned(), 1e3, "Ω")],
            vec![("r1".to_owned(), 2e3, "Ω")]
        ]
    );
    assert_eq!(
        coordinates(&format!("{base}.step V1 list 1 2\n.end\n"))[1],
        [("v1".to_owned(), 2.0, "V")]
    );
    assert_eq!(
        coordinates(&format!("{base}.step temp list 27 125\n.end\n"))[1],
        [("temp".to_owned(), 125.0, "°C")]
    );
    assert_eq!(
        coordinates(&format!("{base}.step param r list 1k 2k\n.end\n"))[1],
        [("r".to_owned(), 2e3, "")]
    );
}

/// Only a point whose one swept axis is the temperature names a PVT point. A
/// temperature crossed with a parameter, by a nested `.STEP` or by a `.TEMP`
/// list beside a `.STEP PARAM`, is a condition no PVT point can name.
#[test]
fn only_a_point_that_varies_only_the_temperature_names_a_pvt_temperature() {
    let temperatures = |deck: &str| {
        step_members(&parsed(deck), &ResourceLimits::default())
            .unwrap()
            .into_iter()
            .map(|member| member.pvt_temperature_celsius)
            .collect::<Vec<_>>()
    };
    let base = "pvt\n.param r=1k\nV1 a 0 1\nR1 a 0 {r}\n.tran 1n 10n\n";
    assert_eq!(
        temperatures(&format!("{base}.step temp list 27 125\n.end\n")),
        [Some(27.0), Some(125.0)]
    );
    assert_eq!(
        temperatures(&format!(
            "{base}.step temp list 27 125\n.step param r list 1k 2k\n.end\n"
        )),
        [None; 4]
    );
    assert_eq!(
        temperatures(&format!(
            "{base}.temp 27 125\n.step param r list 1k 2k\n.end\n"
        )),
        [None; 4]
    );
    assert_eq!(
        temperatures(&format!("{base}.temp 50\n.step param r list 1k 2k\n.end\n")),
        [None; 2],
        "one stated temperature sweeps nothing, and the points vary r"
    );
}
