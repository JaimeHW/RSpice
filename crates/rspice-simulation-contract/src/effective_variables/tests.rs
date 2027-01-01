use super::*;
use crate::design_variable::DesignVariableRange;
use crate::design_variable_quantity::DesignVariableQuantity;
use crate::design_variable_resolution::Unresolved;

fn variable(name: &str, expression: &str) -> DesignVariable {
    DesignVariable::new(
        name,
        expression,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable")
}

fn close(actual: Result<f64, Unresolved>, expected: f64) -> bool {
    actual.is_ok_and(|actual| (actual - expected).abs() <= expected.abs() * 1e-12)
}

fn value(variables: &EffectiveDesignVariables, name: &str) -> Result<f64, Unresolved> {
    let (index, _) = variables.named(name).expect("the test reads the variable");
    variables
        .resolve()
        .value(index)
        .cloned()
        .expect("every variable is resolved")
}

/// A test reads every shared variable it does not set; where it sets one
/// itself, its own value is the one it reads, and the shared one is gone.
#[test]
fn a_test_reads_the_shared_variables_and_its_own_value_wins() {
    let shared = [variable("VDD", "1.8"), variable("W", "4u")];
    let own = [variable("w", "6u"), variable("L", "180n")];
    let variables = EffectiveDesignVariables::of(&shared, &own);

    let listed = variables
        .iter()
        .map(|variable| (variable.name.as_str(), variable.expression.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(listed, [("VDD", "1.8"), ("w", "6u"), ("L", "180n")]);
    assert_eq!(
        (0..3)
            .map(|index| variables.scope(index).unwrap())
            .collect::<Vec<_>>(),
        [
            VariableScope::Shared,
            VariableScope::Overriding,
            VariableScope::Own
        ]
    );
    assert!(close(value(&variables, "W"), 6e-6));
    assert!(close(value(&variables, "VDD"), 1.8));
}

/// A test's variable may use a shared one, and a shared one another shared
/// one; a shared variable a test sets itself is read at the test's value by
/// the shared variables that use it.
#[test]
fn a_shared_variable_may_be_used_and_may_use_another_shared_one() {
    let shared = [variable("W1", "4u"), variable("W2", "2*W1")];
    let alone = EffectiveDesignVariables::of(&shared, &[variable("W3", "W2+W1")]);
    assert!(close(value(&alone, "W2"), 8e-6));
    assert!(close(value(&alone, "W3"), 12e-6));

    let overriding = EffectiveDesignVariables::of(&shared, &[variable("W1", "1u")]);
    assert!(close(value(&overriding, "W2"), 2e-6));
    assert_eq!(overriding.reach(), None);
}

/// A shared variable that uses a variable only the test sets has no value,
/// and says what to change; so does one whose bound does, and the whole
/// lists' refusal names the test.
#[test]
fn a_shared_variable_cannot_use_one_only_a_test_sets() {
    let shared = [variable("W", "2*L")];
    let own = [variable("L", "180n")];
    let variables = EffectiveDesignVariables::of(&shared, &own);
    assert_eq!(
        value(&variables, "W"),
        Err(Unresolved::Reason(
            "uses L, which only this test sets: share L too".to_owned()
        ))
    );
    assert_eq!(
        variables.reach(),
        Some(SharedReach {
            shared: "W".to_owned(),
            uses: "L".to_owned(),
        })
    );
    assert_eq!(
        shared_list_refusal(&shared, [("ota_dc", &[][..]), ("ota_tran", &own[..])]),
        Some(
            "The shared variable W uses L, which only the test ota_tran sets: share L too."
                .to_owned()
        )
    );

    let mut bounded = variable("W", "1u");
    bounded.allowed_range = Some(DesignVariableRange {
        minimum: "0".to_owned(),
        maximum: "Wmax".to_owned(),
    });
    let reach = EffectiveDesignVariables::of(&[bounded], &[variable("Wmax", "10u")]).reach();
    assert_eq!(reach.map(|reach| reach.uses), Some("Wmax".to_owned()));
}

/// A test variable that uses a shared one which uses it back is a loop
/// through the shared list: the shared one is refused for using the test's.
#[test]
fn a_loop_through_the_shared_list_is_refused() {
    let shared = [variable("Ws", "W2/2")];
    let own = [variable("W2", "2*Ws")];
    let variables = EffectiveDesignVariables::of(&shared, &own);
    assert_eq!(
        value(&variables, "Ws"),
        Err(Unresolved::Reason(
            "uses W2, which only this test sets: share W2 too".to_owned()
        ))
    );
    assert!(value(&variables, "W2").is_err());
    assert!(variables.reach().is_some());
}

/// A point of a run gives a variable its number in place of the variable's
/// own expression and outside its bounds, and what uses it follows.
#[test]
fn a_points_value_stands_in_place_of_the_variables_own() {
    let mut stop = variable("tstop", "10u");
    stop.allowed_range = Some(DesignVariableRange {
        minimum: "1u".to_owned(),
        maximum: "20u".to_owned(),
    });
    let own = [stop, variable("tstep", "tstop/1000"), variable("w", "4u")];
    let variables = EffectiveDesignVariables::of(&[], &own).with_values(&[("TSTOP".into(), 1e-4)]);
    assert!(close(value(&variables, "tstop"), 1e-4));
    assert!(close(value(&variables, "tstep"), 1e-7));
    assert!(close(value(&variables, "w"), 4e-6));
}

#[test]
fn what_a_name_is_worked_out_from_is_reached_from_it() {
    let own = [
        variable("tstep", "tstop/n"),
        variable("tstop", "10*period"),
        variable("period", "1u"),
        variable("w", "4u"),
    ];
    let variables = EffectiveDesignVariables::of(&[], &own);
    let mut reached = variables.reached_from(&["tstep".to_owned(), "temp".to_owned()]);
    reached.sort_unstable();
    assert_eq!(reached, ["N", "PERIOD", "TEMP", "TSTEP", "TSTOP"]);
}
