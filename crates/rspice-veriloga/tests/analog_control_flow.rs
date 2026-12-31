use rspice_veriloga::device::VerilogADevice;

mod support;

use support::DeviceFixture;

fn check(device: &mut VerilogADevice, input: f64, value: f64, gain: f64) {
    device.update_voltages(&[input, 0.0]);
    let [output] = *device.try_evaluate().unwrap().as_slice() else {
        panic!("expected one current contribution");
    };
    let mut slope = 0.0;
    device
        .try_stamp(
            &[input, 0.0],
            |row, column, g| {
                if (row, column) == (1, 0) {
                    slope += g;
                }
            },
            |_, _| {},
        )
        .unwrap();
    for (actual, expected) in [(output, value), (slope, gain)] {
        assert!(
            actual.is_finite() && (actual - expected).abs() <= expected.abs() * 1e-12,
            "at {input}, expected {expected}, got {actual}"
        );
    }
}

fn model(declarations: &str, body: &str) -> DeviceFixture {
    DeviceFixture::compile_per_statement(&format!(
        "module dut(u,p); inout u,p; electrical u,p;
         {declarations}
         analog begin {body} end endmodule"
    ))
}

#[test]
fn runtime_repeat_counts_each_entry_and_stamps_the_accumulated_gain() {
    for (body, factor) in [
        ("repeat(N) i=i+1;", 1),
        ("j=N; repeat(j) begin i=i+1; j=0; end", 1),
        ("repeat(N) repeat(M) i=i+1;", 2),
        ("for(j=0;j<M;j=j+1) repeat(N) i=i+1;", 2),
        ("repeat(N) x=x+1.0; i=x;", 1),
        ("for(j=0;j<N;j=j+1) i=i+1;", 1),
    ] {
        let f = model(
            "parameter integer N=3,M=2; integer i,j; real x;",
            &format!("i=0; x=0; {body} I(p)<+i*V(u);"),
        );
        let mut device = f.device("X", &[1, 2]);
        check(&mut device, 1.0, 3.0 * factor as f64, 3.0 * factor as f64);
        for n in [0, 1, 4, 0, 3] {
            device.try_set_parameter("N", n as f64).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            let gain = (n * factor) as f64;
            check(&mut device, -2.0, -2.0 * gain, gain);
        }
    }
}

#[test]
fn a_diode_function_retains_its_zero_bias_current_regardless_of_name() {
    for name in ["bounded_exp", "lexp"] {
        let f = model(
            &format!(
                "analog function real {name};
             input v; real v;
             begin
                if (v>80.0) {name}=5.540622384e34*(1.0+v-80.0)-1.0;
                else if (v< -80.0) {name}=1.804851387e-35-1.0;
                else {name}=exp(v)-1.0;
             end
             endfunction"
            ),
            &format!("I(p)<+{name}(V(u));"),
        );
        check(&mut f.device("X", &[1, 2]), 0.0, 0.0, 1.0);
    }
}

#[test]
fn repeat_snapshot_requires_its_enclosing_guard_and_follows_bias() {
    let f = model(
        "integer i; parameter integer N=2;",
        "i=0; if(N>0) repeat(6/N) i=i+1; I(p)<+i*V(u);",
    );
    let mut device = f.device("X", &[1, 2]);
    for n in [2, 0, 1, 3, 0] {
        device.try_set_parameter("N", n as f64).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        let gain = if n == 0 { 0.0 } else { 6.0 / n as f64 };
        check(&mut device, 1.0, gain, gain);
    }
    let f = model(
        "integer i,j;",
        "i=0; j=V(u); repeat(j) i=i+1; I(p)<+i*V(u);",
    );
    let mut device = f.device("X", &[1, 2]);
    for n in [3.0, 0.0, 1.0, 4.0] {
        check(&mut device, n, n * n, n);
    }
}

#[test]
fn runtime_repeat_accumulates_fixed_branch_contributions_as_an_extension() {
    let f = model("parameter integer N=3;", "repeat(N) I(p)<+V(u);");
    check(&mut f.device("X", &[1, 2]), 1.0, 3.0, 3.0);
}

#[test]
fn user_functions_keep_their_cutoffs_coefficients_and_derivatives() {
    for name in ["lexp", "bounded_exp"] {
        for floor in [0.0, 1.804851387e-35] {
            let f = model(
                &format!(
                    "analog function real {name};
                input v; real v;
                begin
                    if (v>1.0) {name}=5.540622384e34*v;
                    else if (v< -1.0) {name}={floor:e};
                    else {name}=exp(0.5*v);
                end
                endfunction
                analog function real wrapper;
                input t; real t;
                wrapper={name}(t);
                endfunction"
                ),
                "I(p)<+wrapper(V(u));",
            );
            let mut device = f.device("X", &[1, 2]);
            for v in [-2.0_f64, -1.0, -0.9, 0.0, 0.9, 1.0, 2.0] {
                let (value, gain) = if v > 1.0 {
                    (5.540622384e34 * v, 5.540622384e34)
                } else if v < -1.0 {
                    (floor, 0.0)
                } else {
                    ((0.5 * v).exp(), 0.5 * (0.5 * v).exp())
                };
                check(&mut device, v, value, gain);
            }
        }
    }
}

const BUMP: &str = "integer i,j,k;
    analog function integer bump;
        inout v; integer v;
        begin v=v+1; bump=v; end
    endfunction";

#[test]
fn logical_operators_guard_the_operand_and_its_effects() {
    for (operator, skipped) in [("i!=0 &&", 0.), ("i==0 ||", 1.), ("i==0 ? 1 :", 1.)] {
        for operand in ["bump(j)", "(j==0 && bump(j))", "(!j && (i==0 || bump(j)))"] {
            let f = model(
                BUMP,
                &format!("i=V(u); j=0; k={operator} {operand}; I(p)<+10*j+k;"),
            );
            let mut device = f.device("X", &[1, 2]);
            check(&mut device, 0., skipped, 0.);
            check(&mut device, 1., 11., 0.);
            check(&mut device, 0., skipped, 0.);
        }
        for operand in ["(7/i>1)", "(a[2+i]>1)"] {
            let f = model(
                "real a[0:1]; integer i,k;",
                &format!("i=V(u); a[0]=1; a[1]=2; k={operator} {operand}; I(p)<+k;"),
            );
            check(&mut f.device("X", &[1, 2]), 0., skipped, 0.);
        }
    }
}

#[test]
fn logical_operators_report_faults_on_the_taken_path() {
    for expression in [
        "i==0 && 7/i",
        "i!=0 || 7/i",
        "i==0 && a[2+i]",
        "i!=0 || a[2+i]",
    ] {
        let f = model(
            "integer i; real a[0:1];",
            &format!("i=V(u); I(p)<+({expression});"),
        );
        let mut device = f.device("X", &[1, 2]);
        device.update_voltages(&[0., 0.]);
        assert!(device.try_evaluate().is_err(), "{expression}");
    }
}

#[test]
fn logical_operators_with_analog_operators_keep_both_operands_live() {
    let f = model(
        BUMP,
        "i=V(u); j=0; k=i && (ddx(V(u),V(u))+bump(j)); I(p)<+10*j+k;",
    );
    let mut device = f.device("X", &[1, 2]);
    check(&mut device, 0., 10., 0.);
    check(&mut device, 1., 11., 0.);
}

#[test]
fn logical_operands_keep_transition_and_sampled_histories_live() {
    for filter in ["transition(V(u),0,1)", "zi_nd(V(u),'{1},'{1},1,0.25,0)"] {
        for (guard, first) in [("i &&", 0.), ("!i ||", 1.)] {
            let fixture = model(
                "integer i;",
                &format!("i=V(u); I(p)<+({guard} ({filter}>0.5));"),
            );
            let mut device = fixture.device("X", &[1, 2]);
            device.set_analysis_type(2);
            // At t=0 the left operand decides the result. Both filters
            // must nevertheless start at zero before the input changes.
            for (t, input, expected) in [(0., 0., first), (1., 1., 0.), (2., 1., 1.)] {
                device.set_time(t);
                device.set_timestep(1.);
                check(&mut device, input, expected, 0.);
                device.try_advance_state().unwrap();
            }
        }
    }
}

#[test]
fn long_logical_chains_skip_the_last_failing_operand() {
    for (operator, condition, expected) in [(" && ", "1", 0.), (" || ", "0", 1.)] {
        let chain = format!(
            "{}{}{}7/i",
            (condition.to_owned() + operator).repeat(512),
            if expected == 0. { "0" } else { "1" },
            operator
        );
        let f = model("integer i;", &format!("i=0; I(p)<+({chain});"));
        check(&mut f.device("X", &[1, 2]), 0., expected, 0.);
    }
}

#[test]
fn case_search_stops_at_the_first_matching_label() {
    for (selection, want) in [
        ("case(1) 1:j=2; bump(i):j=3; endcase", 2.),
        ("case(1) bump(i):j=3; 1:j=2; endcase", 13.),
        ("case(1) default:j=7; 1,bump(i):j=2; endcase", 2.),
        (
            "case(2) bump(i),bump(i),bump(i):j=2; default:j=7; endcase",
            22.,
        ),
        (
            "case(3) bump(i):j=2; default:j=7; bump(i):j=5; endcase",
            27.,
        ),
        ("case(3) bump(i):j=2; bump(i):j=5; endcase", 20.),
        ("case(bump(i)) 0:j=2; 1:j=3; 1:j=5; endcase", 13.),
        ("case(i) bump(i):j=3; 0:j=2; endcase", 12.),
        ("case(1) 1:j=2; 7/i:j=3; endcase", 2.),
        ("case(1) 1,7/i:j=2; default:j=5; endcase", 2.),
    ] {
        let f = model(BUMP, &format!("i=0; j=0; {selection} I(p)<+10*i+j;"));
        check(&mut f.device("X", &[1, 2]), 0., want, 0.);
    }
}

#[test]
fn while_recomputes_calls_and_conversion_operands_at_each_test() {
    let countto = "integer i,j;
        analog function integer countto;
            input v; integer v,t;
            begin t=0; while(t<v) t=t+1; countto=t; end
        endfunction";
    for condition in [
        "$rtoi(i*1.1)",
        "$clog2(i+2)",
        "countto(i)",
        "$rtoi(1.1*countto(i))",
    ] {
        let f = model(
            countto,
            &format!("i=0; while({condition}<3 && i<5) i=i+1; I(p)<+i;"),
        );
        check(&mut f.device("X", &[1, 2]), 0., 3., 0.);
    }
    for condition in ["$rtoi(i*1.1)", "$clog2(i+2)"] {
        let f = model(
            countto,
            &format!("for(i=0;{condition}<3 && i<5;i=i+1) j=i; I(p)<+i;"),
        );
        check(&mut f.device("X", &[1, 2]), 0., 3., 0.);
    }
}

#[test]
fn while_tests_have_exactly_one_final_false_evaluation_per_entry() {
    let f = model(
        BUMP,
        "i=0; j=0; while(bump(i)<V(u) && j<5) j=j+1; I(p)<+10*i+j;",
    );
    let mut device = f.device("X", &[1, 2]);
    for (input, expected) in [(0., 10.), (3., 32.), (2., 21.), (1., 10.)] {
        check(&mut device, input, expected, 0.);
    }
}

#[test]
fn packed_arithmetic_is_sized_before_conversion_to_real() {
    let declarations = "real x,y; integer i;
        analog function real f; input v; real v; f=2.5+v; endfunction";
    for (expression, expected) in [
        ("8'd255+8'd2", 1.0),
        ("-(8'sh80)", -128.0),
        ("8'shff+8'd2", 1.0),
        ("8'd255+9'd2", 257.0),
        ("(8'd255+8'd2)+9'd0", 257.0),
        ("(8'd255+8'd2)/8'd2", 0.0),
    ] {
        for (body, offset, slope) in [
            (format!("y=x+({expression});"), 2.5, 1.0),
            (format!("y={expression};"), 0., 0.),
            (format!("y=f({expression});"), 2.5, 0.),
            (format!("y=$itor({expression});"), 0., 0.),
            (format!("y=({expression})+V(u);"), 2.5, 1.0),
        ] {
            let f = model(declarations, &format!("x=V(u); {body} I(p)<+y;"));
            let mut device = f.device("X", &[1, 2]);
            check(&mut device, 2.5, expected + offset, slope);
            check(&mut device, 1.5, expected + offset - slope, slope);
        }
    }
    for (expr, expected) in [("8'd255+8'd2", 257.), ("-(8'sh80)", 128.)] {
        let f = model(declarations, &format!("i={expr}; I(p)<+i;"));
        check(&mut f.device("X", &[1, 2]), 0., expected, 0.);
    }
}

#[test]
fn packed_guards_counts_and_math_arguments_use_their_own_width() {
    for (body, expected) in [
        ("if (s) y=9; else y=1;", 1.0),
        ("y=0; repeat(s) y=y+1;", 0.0),
        ("y=0; for(i=0;(s)&&i<2;i=i+1) y=y+1;", 0.0),
        ("y=0; while((s)&&y<2) y=y+1;", 0.0),
        ("y=(s) ? 3:4;", 4.0),
        ("y=(s) || 0;", 0.0),
        ("y=!(s);", 1.0),
        ("y=1 << (s);", 1.0),
        ("y=sqrt(s);", 0.0),
        ("y=$sqrt(s);", 0.0),
        ("y=abs(s);", 0.0),
        ("y=wide(s);", 256.0),
    ] {
        for sum in ["8'd255+8'd1", "(V(u)>0?8'd255:8'd1)+8'd1"] {
            let body = body.replace("(s)", &format!("({sum})"));
            let f = model(
                "real y; integer i; analog function real wide; input v; integer v; wide=v; endfunction",
                &format!("{body} I(p)<+y;"),
            );
            check(&mut f.device("X", &[1, 2]), 1.0, expected, 0.0);
        }
    }
}

#[test]
fn packed_operands_in_defaults_use_the_inferred_parameter_type() {
    for (literal, first, second) in [("3.5", 1.75, 2.5), ("3", 1.0, 2.0)] {
        let f = model(
            &format!("parameter c={literal}; parameter real gain=c/2'd2;"),
            "I(p)<+gain*V(u);",
        );
        let mut device = f.device("X", &[1, 2]);
        check(&mut device, 2.0, 2.0 * first, first);
        device.try_set_parameter("c", 5.0).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        check(&mut device, 2.0, 2.0 * second, second);
    }
}

#[test]
fn exact_packed_parameters_reach_scalar_and_conditional_analog_operands() {
    for (sign, expected) in [("", 3.0), ("signed", -1.0)] {
        let declaration = format!("parameter {sign} [1:0] gain=4'd7;");
        let scalar = model(&declaration, "I(p)<+gain;");
        check(&mut scalar.device("X", &[1, 2]), 1.0, expected, 0.0);
        let conditional = model(&declaration, "I(p)<+(V(u)>0 ? gain : 0.0)*V(u);");
        let mut device = conditional.device("Y", &[1, 2]);
        check(&mut device, 2.0, 2.0 * expected, expected);
        check(&mut device, -1.0, 0.0, 0.0);
    }
}

#[test]
fn packed_values_survive_runtime_parameter_changes_and_dynamic_selection() {
    let f = model(
        "parameter real offset=2.5; real x;",
        "x=offset+(V(u)>0 ? 8'd255+8'd2 : 8'd255+8'd3); I(p)<+x;",
    );
    let mut device = f.device("X", &[1, 2]);
    for offset in [2.5, 0.5, 10.] {
        device.try_set_parameter("offset", offset).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        check(&mut device, 1., offset + 1., 0.);
        check(&mut device, -1., offset + 2., 0.);
    }
}

#[test]
fn continuous_arithmetic_uses_the_projected_signal_type() {
    // VAMS 2.4 Table 7-1 zero-extends a bit grouping into an integer
    // before continuous arithmetic, regardless of digital signedness.
    for (declaration, operand, inputs, expected) in [
        ("[7:0]", "data+8'd2", [255., 128.], [257., 130.]),
        ("[7:0]", "(data+8'd2)/8'd2", [255., 128.], [128., 65.]),
        ("signed [7:0]", "-data", [255., 128.], [-255., -128.]),
        ("signed [7:0]", "data+8'sd2", [255., 128.], [257., 130.]),
        ("signed [7:0]", "data-0.0", [255., 128.], [255., 128.]),
        ("signed [7:0]", "$itor(data)", [255., 128.], [-1., -128.]),
        // The documented RSpice extension reads wider groupings as real.
        ("[31:0]", "data+32'd2", [4294967295., 0.], [4294967297., 2.]),
        (
            "[32:0]",
            "data/32'd2",
            [8589934591., 1.],
            [4294967295.5, 0.5],
        ),
    ] {
        let f = DeviceFixture::compile_with(
            &format!(
                "module dut(u,p); inout u,p; electrical u,p;
                reg {declaration} data;
                analog I(p)<+V(u)+({operand}); endmodule"
            ),
            rspice_veriloga::CompilerOptions {
                enable_ams: true,
                ..Default::default()
            },
        );
        let mut device = f.device("X", &[1, 2]);
        let [[numeric, valid]] = *f.canonical_ir.hir.discrete_inputs.as_slice() else {
            panic!("expected one sampled value")
        };
        for (input, result) in inputs.into_iter().zip(expected) {
            device
                .sample_discrete_state(usize::from(numeric), input)
                .unwrap();
            device
                .sample_discrete_state(usize::from(valid), 1.)
                .unwrap();
            check(&mut device, 2.5, 2.5 + result, 1.);
        }
    }
}

#[test]
fn live_comparisons_size_their_arms_before_comparing() {
    // The comparison returns a bit but both operands inherit their common
    // width and sign, including through a runtime selection.
    for (operation, selected, other) in [
        ("==16'd255", 1., 0.),
        ("<16'd255", 0., 1.),
        ("==16'shffff", 1., 0.),
        (">=32'd255", 1., 0.),
        ("+32'd255", 510., 256.),
        ("-32'd255", 0., 4_294_967_042.),
        ("*32'd255", 65_025., 255.),
        (">>1", 127., 0.),
        (">>16", 0., 0.),
    ] {
        let f = model(
            "real x;",
            &format!("x=V(u); I(p)<+x+((x>0.0?8'shff:8'sh01){operation});"),
        );
        let mut device = f.device("X", &[1, 2]);
        check(&mut device, 2.5, 2.5 + selected, 1.);
        check(&mut device, -2.5, -2.5 + other, 1.);
    }
}

#[test]
fn live_unsigned_words_wrap_before_conversion_and_compare_by_magnitude() {
    for (operation, selected, other) in [
        ("", 4_294_967_295., 1.),
        ("+32'd1", 0., 2.),
        ("-32'd1", 4_294_967_294., 0.),
        ("*32'hffffffff", 1., 4_294_967_295.),
        ("==32'hffffffff", 1., 0.),
        ("<32'd2", 0., 1.),
        (">32'h80000000", 1., 0.),
        ("<<2", 4_294_967_292., 4.),
        (">>2", 1_073_741_823., 0.),
        ("&32'd3", 3., 1.),
        ("/32'd2", 2_147_483_647., 0.),
        ("/32'd1", 4_294_967_295., 1.),
        ("%32'h80000001", 2_147_483_646., 1.),
        ("%32'd2", 1., 1.),
        ("/32'd2+32'h80000001", 0., 2_147_483_649.),
    ] {
        let f = model(
            "real x;",
            &format!("x=V(u); I(p)<+x+((x>0.0?32'hffffffff:8'sh01){operation});"),
        );
        let mut device = f.device("X", &[1, 2]);
        check(&mut device, 2.5, 2.5 + selected, 1.);
        check(&mut device, -2.5, -2.5 + other, 1.);
    }
}

#[test]
fn procedural_integer_storage_keeps_signed_words_after_operand_sizing() {
    for (rhs, expected) in [
        ("8'hff", 255.),
        ("8'shff", -1.),
        ("32'hffffffff", -1.),
        ("32'shffffffff", -1.),
        ("33'h1ffffffff", -1.),
        ("33'sh100000002", 2.),
        ("33'h100000000 + 33'h2", 2.),
        ("32'h80000000", -2147483648.),
        ("~4'hf", -16.),
        ("4'h1 - 4'hf", -14.),
        ("(4'h1 - 4'hf) / 4'h2", 2147483641.),
        ("1.5", 2.),
        ("-1.5", -2.),
    ] {
        let f = model("integer h;", &format!("h={rhs}; I(p)<+(h+1)*V(u);"));
        check(
            &mut f.device("X", &[1, 2]),
            1.,
            expected + 1.,
            expected + 1.,
        );
    }
    let selected = model(
        "integer h;",
        "h=V(u)>0 ? 33'h1ffffffff : 33'h100000002; I(p)<+h;",
    );
    let mut device = selected.device("X", &[1, 2]);
    check(&mut device, 1., -1., 0.);
    check(&mut device, -1., 2., 0.);
    let real = model("real h;", "h=32'hffffffff; I(p)<+h;");
    check(&mut real.device("X", &[1, 2]), 1., 4294967295., 0.);
    let checked = model("integer h;", "h=V(u); I(p)<+h;");
    let mut device = checked.device("X", &[1, 2]);
    for value in [2147483647.5, -2147483648.5] {
        device.update_voltages(&[value, 0.]);
        assert!(device.try_evaluate().is_err());
    }
}

#[test]
fn mixed_signs_recover_unsigned_32_bit_results_at_real_conversion() {
    let f = model("integer i; real y;", "i=V(u); y=i+8'd1; I(p)<+y;");
    let mut device = f.device("X", &[1, 2]);
    for (input, expected) in [(-2., 4_294_967_295.), (-1., 0.), (256., 257.)] {
        check(&mut device, input, expected, 0.);
    }
}

fn mixed_case(
    declarations: &str,
    body: &str,
    mut source_bit: impl FnMut(&str, i64) -> char,
) -> f64 {
    use rspice_veriloga_runtime::array_index::PACKED_CHUNK_BITS;
    let f = DeviceFixture::compile_with(
        &format!(
            "module dut(p); inout p; electrical p;
            {declarations}
            analog begin {body} end endmodule"
        ),
        rspice_veriloga::CompilerOptions {
            enable_ams: true,
            ..Default::default()
        },
    );
    let mut device = f.device("X", &[1]);
    let hir = &f.canonical_ir.hir;
    for selection in &hir.discrete_selections {
        assert!(
            selection.encoded,
            "case operands must retain all four bit states"
        );
        let mut encoded = 0_u32;
        for pos in 0..selection.width {
            let bit = source_bit(&selection.signal, selection.lsb + i64::from(pos));
            if matches!(bit, '1' | 'x') {
                encoded |= 1 << pos;
            }
            if matches!(bit, '0' | '1') {
                encoded |= 1 << (pos + PACKED_CHUNK_BITS);
            }
        }
        let [number, valid] = *hir
            .discrete_inputs
            .iter()
            .find(|pair| pair[0] == selection.value)
            .unwrap();
        device
            .sample_discrete_state(usize::from(number), encoded.into())
            .unwrap();
        device
            .sample_discrete_state(usize::from(valid), 1.)
            .unwrap();
    }
    device.update_voltages(&[0.]);
    device.try_evaluate().unwrap()[0]
}

#[test]
fn case_comparisons_extend_unbased_fills_without_changing_sized_literals() {
    for width in [1, 4, 37] {
        for bit in ['0', '1', 'x', 'z'] {
            let body = format!(
                "case (data) '{bit}: a=1; default: a=0; endcase
                 case ('{bit}) data: b=1; default: b=0; endcase
                 I(p)<+a+b+(data==='{bit})+('{bit}===data)+(data!=='{bit})*10+('{bit}!==data)*10+
                    (data===1'b{bit})*100+(data==={width}'b{full})*1000+
                    ('{bit}==={width}'b{full})*10000;",
                full = bit.to_string().repeat(width)
            );
            let declarations = format!("reg [{}:0] data; integer a,b;", width - 1);
            let one_bit = width == 1 || bit == '0';
            assert_eq!(
                mixed_case(&declarations, &body, |_, _| bit),
                11004. + if one_bit { 100. } else { 0. },
                "{width} bits of {bit}"
            );
            let mismatch = if bit == '0' { '1' } else { '0' };
            assert_eq!(
                mixed_case(&declarations, &body, |_, _| mismatch),
                10020.,
                "{width} bits of {mismatch}"
            );
        }
    }
}

#[test]
fn packed_memory_case_reads_keep_selected_unknown_bits() {
    let value = mixed_case(
        "reg [3:0] data[0:1]; integer a;",
        "case (data[1][1:0]) 'z: a=1; default: a=0; endcase
         I(p)<+(data[0][0]===1'bx)+10*(data[1][0]===1'bz)+100*(data[0][0]!==data[1][0])+1000*a;",
        |name, pos| match (name, pos) {
            ("data[0]", 0) => 'x',
            ("data[1]", 0 | 1) => 'z',
            _ => '0',
        },
    );
    assert_eq!(value, 1111.);
}

#[test]
fn unbased_case_operands_use_the_widest_label() {
    let value = mixed_case(
        "reg [3:0] word; integer a,b;",
        "case (word) '1: a=1; 8'hff: a=2; default: a=3; endcase
         case ('1) 4'hf: b=1; 8'hff: b=2; default: b=3; endcase
         I(p)<+a*10+b;",
        |_, _| '1',
    );
    assert_eq!(value, 32.);
}

#[test]
fn logical_operators_honor_shadowing_and_bound_alternating_chains() {
    let f = model(
        &BUMP.replace("bump", "limexp"),
        "i=V(u); j=0; k=i && limexp(j); I(p)<+10*j+k;",
    );
    let mut device = f.device("X", &[1, 2]);
    check(&mut device, 0., 0., 0.);
    check(&mut device, 1., 11., 0.);

    let alternating = "0 && 1 || ".repeat(256);
    let f = model(
        "integer i;",
        &format!("i=0; I(p)<+({alternating}1 || (7/i));"),
    );
    check(&mut f.device("X", &[1, 2]), 0., 1., 0.);
    let f = model(
        BUMP,
        &format!("j=0; k=ddx(V(u),V(u)) || {alternating}bump(j); I(p)<+10*j+k;"),
    );
    check(&mut f.device("X", &[1, 2]), 0., 11., 0.);
}

#[test]
fn analog_case_uses_global_signedness_and_extends_both_bit_planes() {
    let code = "reg signed [3:0] a; reg signed [7:0] b; reg [7:0] u; integer hit,q;";
    let result = mixed_case(
        code,
        "
        case(a) b:hit=1; 8'sd15:hit=2; u:hit=3; default:hit=0; endcase
        case(a) b:q=1; 8'sd15:q=2; default:q=0; endcase
        I(p)<+hit*10+q;",
        |name, bit| if name != "u" || bit == 7 { '1' } else { '0' },
    );
    assert_eq!(result, 21.);

    for sign in ['0', '1', 'x', 'z'] {
        for mismatch in [false, true] {
            let result = mixed_case(
                "reg signed [16:0] a; reg signed [34:0] b;",
                "I(p)<+(a===b);",
                |name, bit| {
                    if bit < 16 {
                        '1'
                    } else if mismatch && name == "b" && bit == 33 {
                        if sign == '1' { '0' } else { '1' }
                    } else {
                        sign
                    }
                },
            );
            assert_eq!(result, if mismatch { 0. } else { 1. }, "sign={sign}");
        }
    }
}

#[test]
fn analog_case_sizes_expressions_before_the_ordered_search() {
    for (selector, labels, expected) in [
        ("4'shf", "8'shff: hit=1; 8'sh0f: hit=2; 8'h80: hit=3;", 2.),
        ("2'b11 + 2'b01", "2'd0: hit=1; 8'd4: hit=2;", 2.),
        ("2'b11 + 2'b01", "2'd0: hit=1;", 1.),
        ("2'd0", "2'b11 + 2'b01: hit=1;", 1.),
        ("2'd0", "2'b11 + 2'b01: hit=1; 8'd0: hit=2;", 2.),
        ("2'b11 + 2'b01", "0.0: hit=1; 4.0: hit=2;", 1.),
    ] {
        let f = model(
            "integer hit;",
            &format!("case ({selector}) {labels} default: hit=0; endcase I(p)<+hit;"),
        );
        check(&mut f.device("X", &[1, 2]), 0., expected, 0.);
    }
}

#[test]
fn executed_checks_in_functions_survive_symbolic_substitution() {
    for (body, argument) in [
        ("integer k; begin k=1/z; k=2; f=k*a; end", "V(u)"),
        ("real k; begin k=1%z; k=2; f=k*a; end", "V(u)"),
        ("integer k; begin k=1e30*a; f=2*a; end", "V(u)"),
        ("begin f=1/z; f=2*a; end", "V(u)"),
        ("begin f=2; end", "1/z"),
    ] {
        let f = model(
            &format!(
                "parameter integer z=0; real result;
                analog function real f; input a; real a; {body} endfunction
                analog function real g; input b; real b; begin g=f(b); end endfunction"
            ),
            &format!("if (V(u)>0) result=g({argument}); else result=2*V(u); I(p)<+result;"),
        );
        let mut device = f.device("X", &[1, 2]);
        check(&mut device, -1., -2., 2.);
        device.update_voltages(&[1., 0.]);
        assert!(device.try_evaluate().is_err(), "{body} {argument}");
        let mut device = f.device("X", &[1, 2]);
        assert!(
            device
                .try_stamp(&[1., 0.], |_, _, _| {}, |_, _| {})
                .is_err(),
            "{body} {argument}"
        );
        check(&mut device, -1., -2., 2.);
    }
}

#[test]
fn an_executed_integer_fault_survives_an_overwrite() {
    for statement in ["k=1/z;", "k=1%z;", "k=1e30*V(u);", "k=1/z; k=1%z;"] {
        for guard in ["", "if (V(u)>0.0)"] {
            let f = model(
                "parameter integer z=0; integer k;",
                &format!("{guard} begin {statement} end k=2; I(p)<+k*V(u);"),
            );
            let mut device = f.device("X", &[1, 2]);
            if !guard.is_empty() {
                check(&mut device, -1., -2., 2.);
            }
            device.update_voltages(&[1., 0.]);
            assert!(device.try_evaluate().is_err(), "{guard} {statement}");
            let mut device = f.device("X", &[1, 2]);
            assert!(
                device
                    .try_stamp(&[1., 0.], |_, _, _| {}, |_, _| {})
                    .is_err(),
                "{guard} {statement}"
            );
            if !guard.is_empty() {
                check(&mut device, -1., -2., 2.);
            }
        }
    }
}
