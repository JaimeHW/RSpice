mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn timeout_interrupts_control_assignments_conditions_and_command_arguments() {
    let functions = work_functions();
    let dir = common::test_dir("control-expression-timeout");
    for (index, script) in [
        "let expensive=work(26)",
        "if work(26)\nend",
        "while work(26)\nend",
        "dowhile work(26)\nend",
        "repeat work(26)\nend",
        "alter R1 work(26)",
        "alter @V1[sin] [ 0 work(26) 1 ]",
        "set num_threads=work(26)",
        "option abstol=1n reltol={work(26)}",
        "pz in 0 out 0 vol pz\nsettype frequency pole(work(26))",
        "pz in 0 out 0 vol pz\nplot pole(1) xlimit 0 work(26)",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("control-{index}.cir"));
        std::fs::write(&deck, format!(
            "* control deadline\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n{functions}.control\n{script}\n.endc\n.end\n"
        )).unwrap();
        assert_times_out(&deck, script, true);
    }
}

#[test]
fn a_print_whose_user_functions_overflow_the_expansion_limit_is_refused_by_it() {
    // print evaluates whole vectors, so it expands each user function call in
    // place, as ngspice's define does, and refuses an expansion past its node
    // limit. work(26) would expand to 2^27 nodes, so the refusal comes after a
    // bounded amount of work, close to a 50 ms deadline in a release build.
    // It is checked here with no deadline. rspice-core's
    // control_expression_cancellation covers the deadline poll inside that
    // expansion with an exact abort count.
    let dir = common::test_dir("control-expansion-limit");
    let deck = dir.join("print.cir");
    std::fs::write(
        &deck,
        format!(
            "* control expansion limit\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1u\n{}.control\n\
             pz in 0 out 0 vol pz\nprint pole(work(26))\n.endc\n.end\n",
            work_functions()
        ),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "run"])
        .arg(&deck)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(65),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let message = error["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("user function expansion exceeds its size limit"),
        "{error}"
    );
}

#[test]
fn timeout_interrupts_parameter_evaluation_during_parsing() {
    let functions = work_functions();
    let dir = common::test_dir("parameter-expression-timeout");
    for (index, declaration) in [
        ".PARAM expensive={work(26)}",
        ".PARAM expensive='work(26)'",
        ".PARAM expensive=work(26)+1",
        ".GLOBAL_PARAM expensive={work(26)}",
        ".SUBCKT cell a\n.PARAM expensive={work(26)}\nR1 a 0 {expensive}\n.ENDS cell\nX1 out cell",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("parameter-{index}.cir"));
        std::fs::write(&deck, format!(
            "* parameter deadline\n{functions}{declaration}\nV1 out 0 1\nR1 out 0 1k\n.OP\n.END\n"
        )).unwrap();
        assert_times_out(&deck, declaration, false);
    }
}

#[test]
fn timeout_interrupts_loading_a_deck_with_one_long_card() {
    // Xyce's ISSUE_740 deck lists 100000 OUTPUTTIMEPOINTS on one line. The
    // deadline is polled between cards, and lexing that one card used to
    // take minutes, so `--timeout 5` stopped the run only after 116 s.
    let dir = common::test_dir("long-card-timeout");
    let deck = dir.join("time-list.cir");
    let points = (0..200_000)
        .map(|index| format!("{:.6e}", 1e-12 * f64::from(index)))
        .collect::<Vec<_>>()
        .join(",");
    std::fs::write(
        &deck,
        format!(
            "* long card deadline\nV1 1 0 1\nR1 1 0 1k\n.TRAN 0 2e-7\n\
             .OPTIONS OUTPUT OUTPUTTIMEPOINTS={points}\n.END\n"
        ),
    )
    .unwrap();
    assert_times_out(&deck, "OUTPUTTIMEPOINTS", false);
}

#[test]
fn timeout_interrupts_numeric_cards_and_forward_reference_retries() {
    let functions = work_functions();
    let dir = common::test_dir("numeric-card-expression-timeout");
    for (index, card) in [
        ".OPTIONS reltol={work(26)}\n.OP",
        ".TRAN {work(26)} 1",
        ".TRAN 1 {work(26)}",
        ".TRAN 1 100 {work(26)}",
        ".AC LIN {work(26)} 1 100",
        ".DC V1 0 {work(26)} 1",
        ".IC V(out)={work(26)}\n.OP",
        ".NODESET V(out)={work(26)}\n.OP",
        ".TRAN {later+work(26)} 1\n.PARAM later=1",
        ".IC V(out)={later+work(26)}\n.PARAM later=1\n.OP",
        ".OPTIONS TEMP={later+work(26)}\n.PARAM later=1\n.OP",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("numeric-{index}.cir"));
        std::fs::write(
            &deck,
            format!("* numeric card deadline\n{functions}V1 out 0 1\nR1 out 0 1k\n{card}\n.END\n"),
        )
        .unwrap();
        assert_times_out(&deck, card, false);
    }
}

#[test]
fn timeout_interrupts_conditionals_and_eager_element_expressions() {
    let functions = work_functions();
    let dir = common::test_dir("eager-element-expression-timeout");
    for (index, body) in [
        ".IF {work(26)}\nR2 out 0 1k\n.ENDIF",
        ".IF 0\n.ELSEIF {work(26)}\nR2 out 0 1k\n.ENDIF",
        ".SUBCKT cell a\n.IF {work(26)}\nR2 a 0 1k\n.ENDIF\n.ENDS\nX1 out cell",
        ".MODEL dd D(IS={work(26)})\nD1 out 0 dd",
        // A run reads only the model cards its deck names, so the instance
        // is what makes this card's expression part of the run.
        ".MODEL buffer d_buffer(rise_delay=work(26)+0)\nA2 out dout buffer",
        "R2 out 0 1k TEMP={work(26)}",
        "R2 out 0 1k TEMP=work(26)+0",
        "C1 out 0 {work(26)}",
        "C1 out 0 1u {work(26)}",
        "V2 a 0 SIN(0 1 1 {work(26)})\nR2 a 0 1k",
        "I2 out 0 PULSE(0 1 {work(26)})",
        ".SUBCKT cell a PARAMS: value={work(26)}\nR2 a 0 {value}\n.ENDS\nX1 out cell",
        ".SUBCKT cell a PARAMS: value={later+work(26)} later=1\nR2 a 0 {value}\n.ENDS\nX1 out cell",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("eager-{index}.cir"));
        std::fs::write(&deck, format!(
            "* eager expression deadline\n{functions}V1 out 0 1\nR1 out 0 1k\n{body}\n.OP\n.END\n"
        )).unwrap();
        assert_times_out(&deck, body, false);
    }
}

#[test]
fn timeout_interrupts_forward_and_scoped_expression_resolution() {
    let functions = work_functions();
    let dir = common::test_dir("deferred-element-expression-timeout");
    for (index, (body, execution_can_start)) in [
        (
            "V2 a 0 SIN(0 1 1 {later+work(26)})\nR2 a 0 1k\n.PARAM later=1",
            false,
        ),
        (
            ".MODEL dd D(IS={later+work(26)})\nD1 out 0 dd\n.PARAM later=1",
            false,
        ),
        (
            ".SUBCKT cell a\nV2 a 0 SIN(0 1 1 {work(26)})\n.ENDS\nX1 aux cell\nR2 aux 0 1k",
            true,
        ),
        (
            ".SUBCKT cell a\nR2 a 0 {work(26)}\n.ENDS\nX1 out cell",
            false,
        ),
        (
            ".SUBCKT cell a\nR2 a 0 1k TEMP={work(26)}\n.ENDS\nX1 out cell",
            true,
        ),
        (
            ".SUBCKT cell a\n.MODEL dd D(IS={work(26)})\nD1 a 0 dd\n.ENDS\nX1 out cell",
            true,
        ),
        (
            ".SUBCKT cell a PARAMS: value=1\nR2 a 0 {value}\n.ENDS\nX1 out cell value={work(26)}",
            false,
        ),
        (
            ".SUBCKT cell a\nR2 a 0 1k\n.ENDS\nX1 out cell M={work(26)}",
            true,
        ),
        (
            ".SUBCKT cell a\n.IC V(a)={work(26)}\nR2 a 0 1k\n.ENDS\nX1 out cell",
            false,
        ),
        (
            ".SUBCKT cell a\n.NODESET V(a)={work(26)}\nR2 a 0 1k\n.ENDS\nX1 out cell",
            false,
        ),
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("deferred-{index}.cir"));
        std::fs::write(&deck, format!("* deferred expression deadline\n{functions}V1 out 0 1\nR1 out 0 1k\n{body}\n.OP\n.END\n")).unwrap();
        assert_times_out(&deck, body, *execution_can_start);
    }
}

#[test]
fn timeout_interrupts_runtime_model_expressions_during_construction() {
    let functions = work_functions();
    let dir = common::test_dir("construction-model-expression-timeout");
    for (index, body) in [
        ".MODEL rm R(RSH={TEMP+work(26)})\nR2 out 0 rm L=1 W=1",
        ".FUNC thermal() {TEMP+work(26)}\n.MODEL rm R(RSH={thermal()})\nR2 out 0 rm L=1 W=1",
        ".MODEL rm R(RSH=100 TNOM={TEMP*0+work(26)})\nR2 out 0 rm L=1 W=1",
        ".MODEL rm R(LEVEL=2 RESISTIVITY=100 HEATCAPACITY={TEMP*0+work(26)})\nR2 out 0 rm L=1 A=1",
        ".MODEL cm C(CJ={TEMP+work(26)})\nC1 out 0 cm L=1 W=1",
        ".MODEL lm L(L={TEMP+work(26)})\nL1 aux 0 1m lm\nR2 out aux 1k",
        ".MODEL dd D(IS={TEMP*0+work(26)*1p})\nD1 out 0 dd",
        ".MODEL qm NPN(IS={TEMP*0+work(26)*1p})\nQ1 out out 0 qm",
        ".MODEL mm NMOS(LEVEL=1 KP={TEMP*0+work(26)*1p})\nM1 out out 0 0 mm L=1u W=1u",
        ".MODEL jm NJF(BETA={TEMP*0+work(26)*1p})\nJ1 out 0 0 jm",
        ".MODEL amp gain(GAIN={TEMP+work(26)})\nA1 out aux amp",
        ".MODEL lut pwl(X_ARRAY=[0 1] Y_ARRAY=[0 {TEMP+work(26)}])\nA1 out aux lut",
        ".MODEL zm NMF(BETA={TEMP*0+work(26)*1p})\nZ1 out 0 0 zm",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("model-{index}.cir"));
        std::fs::write(&deck, format!("* model construction deadline\n{functions}V1 out 0 .2\nR1 out 0 1k\n{body}\n.OP\n.END\n")).unwrap();
        assert_times_out(&deck, body, true);
    }
}

#[test]
fn timeout_interrupts_eager_xspice_instance_expressions() {
    let functions = work_functions();
    let dir = common::test_dir("xspice-instance-expression-timeout");
    for (index, body) in [
        "A1 out aux gain gain={work(26)}",
        "A1 out aux gain gain=work(26)+0",
        "A1 [out] print_param_types real_array=[0 {work(26)}]",
        "A1 [out] print_param_types real_array=\"[0 {work(26)}]\"",
        "A1 [out] print_param_types complex_array=\"[<1 work(26)>]\"",
        "A1 [out] print_param_types complex=<work(26) 1>",
        "A1 [out] print_param_types complex=<1 work(26)>",
        "A1 [out] print_param_types complex_array=[<1 work(26)>]",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("xspice-{index}.cir"));
        std::fs::write(
            &deck,
            format!(
                "* XSPICE parse deadline\n{functions}V1 out 0 1\nR1 out 0 1k\n{body}\n.OP\n.END\n"
            ),
        )
        .unwrap();
        assert_times_out(&deck, body, false);
    }
}

#[test]
fn timeout_interrupts_late_vector_alias_evaluation() {
    let functions = work_functions();
    let dir = common::test_dir("vector-alias-expression-timeout");
    for (field, payload) in [
        ("real_array", "[0 {work(26)}]"),
        ("complex_array", "[<1 work(26)>]"),
    ] {
        for scoped in [false, true] {
            let mut body = format!("A1 [in] print_param_types {field}={{payload}}");
            if scoped {
                body = format!(".SUBCKT cell in\n{body}\n.ENDS\nX1 in cell");
            }
            let deck = dir.join(format!("{field}-{scoped}.cir"));
            std::fs::write(&deck, format!("* alias deadline\n{functions}V1 in 0 1\n{body}\n.PARAM payload=\"{payload}\"\n.OP\n.END\n")).unwrap();
            assert_times_out(&deck, &body, !scoped);
        }
    }
}

#[test]
fn timeout_interrupts_forward_complex_instance_evaluation() {
    let functions = work_functions();
    let dir = common::test_dir("forward-complex-expression-timeout");
    for (index, field) in [
        "complex=<work(26) 1>",
        "complex=<1 work(26)>",
        "complex_array=[<1 work(26)>]",
    ]
    .iter()
    .enumerate()
    {
        let deck = dir.join(format!("complex-{index}.cir"));
        std::fs::write(&deck, format!(
            "* deferred complex deadline\nV1 in 0 1\nA1 [in] print_param_types {field}\n{functions}.OP\n.END\n"
        )).unwrap();
        assert_times_out(&deck, field, true);
    }
}

#[test]
fn timeout_interrupts_thermal_material_updates_after_heating() {
    let functions = work_functions();
    let dir = common::test_dir("thermal-update-expression-timeout");
    let deck = dir.join("thermal.cir");
    let body = ".MODEL rm R(LEVEL=2 RESISTIVITY=100 HEATCAPACITY={IF(TEMP>27,work(26),1u)})\nR1 out 0 rm L=1 A=1";
    std::fs::write(
        &deck,
        format!("* thermal update deadline\n{functions}V1 out 0 1\n{body}\n.TRAN 1m 3m\n.END\n"),
    )
    .unwrap();
    assert_times_out(&deck, body, true);
}

#[test]
fn timeout_interrupts_deferred_bare_vector_evaluation() {
    let functions = work_functions();
    let directory = common::test_dir("bare-vector-expression-timeout");
    for scoped in [false, true] {
        let mut body = "A1 [in] print_param_types real_array=[late {work(26)}]".to_owned();
        if scoped {
            body = format!(".SUBCKT cell in\n{body}\n.ENDS\nX1 in cell");
        }
        let deck = directory.join(format!("bare-{scoped}.cir"));
        std::fs::write(
            &deck,
            format!(
                "* bare vector deadline\n{functions}V1 in 0 1\n{body}\n.PARAM late=0\n.OP\n.END\n"
            ),
        )
        .unwrap();
        assert_times_out(&deck, &body, !scoped);
    }
}

fn assert_times_out(deck: &std::path::Path, source: &str, execution_can_start: bool) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rspice"))
        .args(["--quiet", "--error-format", "json", "run"])
        .arg(deck)
        .args(["--timeout", "0.05", "--summary", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() >= Duration::from_secs(10) {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "{source} ignored its 50 ms deadline: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(124),
        "{source}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A parser warning can precede the deadline even with --quiet. It
    // remains a separate JSON line with the same invocation identity.
    let error = common::error_after_warnings(&output, &[]);
    assert_eq!(error["error"]["category"], "timeout", "{source}: {error}");
    assert_eq!(error["error"]["code"], "timed_out");
    assert_eq!(error["error"]["exit_code"], 124);
    // An empty stdout means no run existed to summarize: the deadline came
    // during parsing, and the process-level JSON error is the
    // machine-readable contract for a preflight failure. Where execution can
    // start, a loaded runner can still reach 50 ms before it does, so the
    // test reads which phase the deadline landed in from the output rather
    // than predicting it.
    if !output.stdout.is_empty() {
        assert!(
            execution_can_start,
            "{source}: a deadline during parsing wrote a summary: {output:?}"
        );
        let summary: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(summary["status"], "timed_out", "{source}: {summary}");
        assert_eq!(summary["run_id"], error["run_id"]);
    }
}

fn work_functions() -> String {
    let mut source = String::from(".FUNC f0() {1}\n");
    for index in 1..=26 {
        source.push_str(&format!(
            ".FUNC f{index}() {{f{}()+f{}()}}\n",
            index - 1,
            index - 1
        ));
    }
    source.push_str(".FUNC work(x) {f26()}\n");
    source
}
