//! Fixed-size unpacked array declarations (IEEE 1800-2017 7.4.2).

use rspice_veriloga::{
    CompilerOptions, VerilogACompiler,
    ast::SourceLanguage::{SystemVerilog, Verilog2005, VerilogAms},
    canonical_ir::CanonicalIrArtifact,
};

fn compiler() -> VerilogACompiler {
    VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    })
}

fn compile(source: &str) -> Result<CanonicalIrArtifact, rspice_veriloga::CompileError> {
    compiler()
        .prepare_testbench_roots(&[("m.sv".into(), source.into())], SystemVerilog, None)?
        .compile(Some("m"))
}

#[test]
fn unpacked_sizes_preserve_declared_order_and_packed_width() {
    let ir = compile(
        "module m #(parameter WIDTH=8, DEPTH=3) ();
        logic [WIDTH-1:0] memory[DEPTH], single[1];
        reg ordered[3:1][DEPTH+1][1];
        wire w[2];
        initial begin memory[2]=8'hA5; single[0]=memory[2]; ordered[3][2][0]=1; end
        endmodule",
    )
    .unwrap();
    let array = |name: &str| ir.digital.arrays.iter().find(|a| a.name == name).unwrap();
    let memory = array("memory");
    assert_eq!(memory.bounds, (0, 2));
    assert_eq!(memory.storage.len, 3);
    assert_eq!(memory.element_name(2).as_deref(), Some("memory[2]"));
    assert!(memory.storage.element(3).is_none());
    assert_eq!(
        ir.digital
            .signals
            .iter()
            .find(|s| s.name == "memory[0]")
            .unwrap()
            .width,
        8
    );
    assert_eq!(array("single").bounds, (0, 0));
    assert_eq!(array("w").bounds, (0, 1));
    assert_eq!(array("ordered").dimensions, [(3, 1), (0, 3), (0, 0)]);
    assert_eq!(array("ordered").storage.len, 12);
}

#[test]
fn array_typedefs_bind_sizes_in_the_declaring_package_and_keep_outer_axes_first() {
    let ir = compile(
        "package lane; parameter int N=3; typedef logic [4:0] entry[N]; endpackage
         package bank; parameter int N=2; typedef lane::entry table_t [N-1:0]; endpackage
         module m;
            parameter int N=7;
            typedef bank::table_t page_t [4:3];
            page_t pages[2];
            logic [$bits(page_t)-1:0] flat;
         endmodule",
    )
    .unwrap();
    let a = ir
        .digital
        .arrays
        .iter()
        .find(|a| a.name == "pages")
        .unwrap();
    assert_eq!(a.dimensions, [(0, 1), (4, 3), (1, 0), (0, 2)]);
    assert_eq!(a.storage.len, 24);
    assert_eq!(
        ir.digital
            .signals
            .iter()
            .find(|s| s.name == "flat")
            .unwrap()
            .width,
        60
    );
}

#[test]
fn unpacked_type_arguments_keep_size_and_direction_in_the_specialization_key() {
    let ir = compile(
        "module leaf #(type T=bit, type U=T)(); U data; endmodule
         module m;
            typedef bit [3:0] forward_t[2];
            typedef bit [3:0] reverse_t[1:0];
            leaf #(forward_t) a();
            leaf #(reverse_t) b();
         endmodule",
    )
    .unwrap();
    let array = |name: &str| ir.digital.arrays.iter().find(|a| a.name == name).unwrap();
    assert_eq!(array("a.data").bounds, (0, 1));
    assert_eq!(array("b.data").bounds, (1, 0));
}

#[test]
fn invalid_typedefs_and_uses_do_not_silently_reduce_to_one_element() {
    for (src, expected) in [
        ("module m; typedef bit a[0]; endmodule", "positive integer"),
        (
            "package p; typedef bit a[-1]; endpackage module m;endmodule",
            "positive integer",
        ),
        (
            "module m; int n; typedef bit a[n]; endmodule",
            "constant integer",
        ),
        (
            "module m; typedef bit a[999999:0][999999:0]; endmodule",
            "array element limit",
        ),
        (
            "module m; typedef bit a[2]; typedef struct packed {a x;} t; endmodule",
            "flat element",
        ),
        (
            "module m; typedef bit a[2]; initial $display(a'(3)); endmodule",
            "Casts to unpacked array types",
        ),
        (
            "module m; typedef bit a[2]; nettype a bus; endmodule",
            "array nettype",
        ),
    ] {
        let e = compile(src).unwrap_err().to_string();
        assert!(e.contains(expected), "{src}: {e}");
    }
}

#[test]
fn each_instance_resolves_its_own_unpacked_size() {
    let ir = compile(
        "module leaf #(parameter DEPTH=4, localparam LAST=DEPTH-1) ();
        logic [7:0] mem[DEPTH];
        initial mem[LAST]=1;
        endmodule
        module m; leaf #(.DEPTH(2)) small_mem(); leaf #(.DEPTH(5)) large_mem(); endmodule",
    )
    .unwrap();
    let mut bounds: Vec<_> = ir.digital.arrays.iter().map(|a| a.bounds).collect();
    bounds.sort_unstable();
    assert_eq!(bounds, [(0, 1), (0, 4)]);
    for count in ["0", "-3", "64'd1099511627776"] {
        let src = format!(
            "module leaf #(parameter N=4) (); logic bufmem[N]; endmodule
            module m; leaf #(.N({count})) bad(); endmodule"
        );
        let message = compile(&src).expect_err(&src).to_string();
        assert!(message.contains("bufmem"), "{count}: {message}");
    }
}

#[test]
fn a_generate_index_sizes_each_array_after_substitution() {
    let ir = compile(
        "module m; genvar i;
        generate for (i=1; i<4; i=i+1) begin : g
          logic row[i];
        end endgenerate endmodule",
    )
    .unwrap();
    for i in 1..4 {
        let row = ir
            .digital
            .arrays
            .iter()
            .find(|a| a.name == format!("g[{i}].row"))
            .unwrap();
        assert_eq!(row.bounds, (0, i - 1));
    }
}

#[test]
fn sizes_are_positive_integral_constants_checked_before_allocation() {
    for count in [
        "0",
        "-1",
        "3.0",
        "2.5",
        "2'b1x",
        "2'bz1",
        "n",
        "1/0",
        "128'h10000000000000001",
        "64'h8000000000000000",
        "64'hffffffffffffffff",
        "64'd1099511627776",
        "65536][65536",
    ] {
        let source = format!("module m; integer n; logic bad[{count}]; endmodule");
        let message = compile(&source).expect_err(&source).to_string();
        assert!(
            message.contains("positive integral constant") || message.contains("entries"),
            "{count}: {message}"
        );
    }
    // In an explicit range zero is an index. A descending range stays valid.
    assert_eq!(
        compile("module m; reg a[0:-1]; endmodule")
            .unwrap()
            .digital
            .arrays[0]
            .bounds,
        (0, -1)
    );
}

#[test]
fn named_block_and_integer_arrays_use_the_same_size_checks() {
    let ir = compile(
        "module m; integer values[3]; initial begin : run
            logic localmem[2]; localmem[1]=1; values[2]=localmem[1]; end endmodule",
    )
    .unwrap();
    assert!(
        ir.digital
            .arrays
            .iter()
            .any(|a| a.name == "values" && a.bounds == (0, 2))
    );
    assert!(
        ir.digital
            .arrays
            .iter()
            .any(|a| a.name.ends_with("localmem") && a.bounds == (0, 1))
    );
    for declaration in [
        "integer values[0];",
        "integer values[4.0];",
        "initial begin : run reg localmem[-1]; end",
        "initial begin : run reg localmem[3.0]; end",
    ] {
        let source = format!("module m; {declaration} endmodule");
        assert!(compile(&source).is_err(), "{declaration}");
    }
}

#[test]
fn shorthand_does_not_change_packed_ranges_or_other_language_modes() {
    let compiler = compiler();
    let source = "module m; reg a[3]; endmodule";
    for (name, language) in [("m.v", Verilog2005), ("m.vams", VerilogAms)] {
        let unit = compiler
            .prepare_testbench_roots(&[(name.into(), source.into())], language, None)
            .unwrap();
        let message = unit.compile(Some("m")).unwrap_err().to_string();
        assert!(message.contains(':'), "{name}: {message}");
    }
    for source in [
        "module m; reg [3] a; endmodule",
        "module m; logic a[]; endmodule",
        "module m; logic a[2+:2]; endmodule",
        "`begin_keywords \"1364-2005\"\nmodule m; reg a[3]; endmodule\n`end_keywords",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
}

#[test]
fn foreach_rejects_extra_dimensions_name_conflicts_and_writes_to_indices() {
    for statement in [
        "foreach (a[i,j,k]) n++;",
        "foreach (a[i,,]) n++;",
        "foreach (a[i,i]) n++;",
        "foreach (a[a,j]) n++;",
        "foreach (a[i,j]) ++i;",
        "foreach (a[i]) n=i++;",
        "foreach (a[i]) n=--i;",
        "foreach (a[i,j]) j+=3;",
        "foreach (a[i,j]) j[0]=1;",
        "foreach (a[i]) i<=1;",
        "foreach (a[,j]) set_it(j);",
        "foreach (a[i]) n=f(i);",
        "foreach (narrow[i]) n++;",
    ] {
        let source = format!(
            "module m; logic a[2][3], narrow; int n;
             task automatic set_it(output int x); x=1; endtask
             function automatic int f(inout int x); x++; return x; endfunction
             initial {statement} endmodule"
        );
        let error = compile(&source)
            .err()
            .unwrap_or_else(|| panic!("accepted {statement}"));
        assert!(
            error.to_string().to_ascii_lowercase().contains("foreach"),
            "{statement}: {error}"
        );
    }
}

#[test]
fn read_only_numeric_indices_and_real_constants_need_no_analog_participant() {
    for (name, mode) in [("index.v", Verilog2005), ("index.sv", SystemVerilog)] {
        for process in [
            "",
            "initial #1 $display(\"%h\", result);",
            "always @* copy = i;",
        ] {
            let source = format!(
                "module m; reg [2:0] words[1:0]; integer i = 1, copy;
                 real bias=2.5;
                 wire [2:0] result = words[i] + $rtoi(bias);
                 {process} endmodule"
            );
            let plan = compiler()
                .prepare_testbench_roots(&[(name.into(), source)], mode, None)
                .and_then(|unit| unit.compile(Some("m")))
                .unwrap()
                .digital;
            assert!(plan.analog_probes.is_empty(), "{name}: {process}");
            for variable in ["i", "bias"] {
                assert!(
                    plan.signals.iter().any(|s| s.name == variable),
                    "{variable}"
                );
            }
        }
    }
}

#[test]
fn continuous_copy_subscribes_only_to_the_corresponding_word() {
    let ir = compile(
        "module m;
         logic [7:0] src [1:0][-2:1];
         wire [7:0] dst [0:1][9:6] = src;
         endmodule",
    )
    .unwrap();
    let plan = &ir.digital;
    assert_eq!(plan.drivers.len(), 8);
    let mut pairs = std::collections::BTreeMap::new();
    for driver in &plan.drivers {
        let process = &plan.processes[usize::from(driver.process)];
        let terms = &process.static_sensitivity.as_ref().unwrap().terms;
        assert_eq!(terms.len(), 1);
        let src = &plan.signals[usize::from(terms[0].signal)].name;
        let dst = &plan.signals[usize::from(driver.target.signal)].name;
        pairs.insert(dst.as_str(), src.as_str());
    }
    for row in 0..2 {
        for col in 0..4 {
            let dst = format!("dst[{row}][{}]", 9 - col);
            assert_eq!(
                pairs[dst.as_str()],
                format!("src[{}][{}]", 1 - row, col - 2)
            );
        }
    }
}

#[test]
fn array_copies_preserve_enum_identity_through_aliases_in_both_directions() {
    let source = |body: &str| {
        format!(
            "module m;
         typedef enum integer {{OFF,ON}} flag_t;
         typedef flag_t alias_t;
         typedef enum integer {{COLD,WARM}} state_t;
         {body}
         endmodule"
        )
    };
    for body in [
        "flag_t src[2]; wire integer dst[2]; assign dst=src;",
        "alias_t src[2]; integer dst[2]; initial dst=src;",
        "integer src[2]; alias_t dst[2]; assign dst=src;",
        "alias_t src[2]; state_t dst[2]; initial dst=src;",
        "alias_t src[2][2]; integer dst[2][2]; assign dst=src;",
        "integer dst[2], other[2]; alias_t src[2]; bit use_src; assign dst=use_src ? src : other;",
        "if (1) begin : g alias_t src[2]; wire integer dst[2]; assign dst=src; end",
        "alias_t dst[2]; initial dst='{ON,3};",
        "alias_t dst[2]; initial dst='{2{1}};",
        "alias_t dst[2][2]; initial dst='{'{ON,OFF},'{ON,COLD}};",
    ] {
        let error = compile(&source(body))
            .err()
            .unwrap_or_else(|| panic!("accepted {body}"));
        let reason = if body.contains("'{") {
            "same enum type"
        } else {
            "equivalent enum element types"
        };
        assert!(error.to_string().contains(reason), "{body}: {error}");
    }
    for body in [
        "integer src[2]; wire integer dst[2]; assign dst=src;",
        "alias_t src[2]; flag_t dst[1:0]; assign dst=src;",
        "flag_t src[2]; alias_t dst[1:0]; initial dst=src;",
        "alias_t dst[2]; initial dst='{ON,OFF};",
        "alias_t dst[2]; initial dst='{2{ON}};",
        "alias_t dst[2][2]; initial dst='{'{ON,OFF},'{OFF,ON}};",
        "alias_t src[2]; integer dst[2]; initial begin dst[0]=src[0]; dst[1]=src[1]; end",
        "if (1) begin : g alias_t src[2]; flag_t dst[2]; assign dst=src; end",
    ] {
        compile(&source(body)).unwrap_or_else(|err| panic!("{body}: {err}"));
    }
}

#[test]
fn continuous_array_drivers_check_shape_element_type_and_each_variable_writer() {
    for (body, message) in [
        ("wire a[2][3], b[3][2]; assign a=b;", "equal extents"),
        (
            "wire a[2], b[2], c[3]; assign a=1 ? b : c;",
            "equal extents",
        ),
        (
            "wire [1:0] a[2]; wire [2:0] b[2]; assign a=b;",
            "equivalent source",
        ),
        (
            "wire a[2]; wire signed b[2]; assign a=b;",
            "equivalent source",
        ),
        ("logic a[2]; bit b[2]; assign a=b;", "equivalent two-state"),
        ("wire a[2]; assign a='{1};", "requires 2 elements"),
        ("integer a[2]; assign a=10;", "requires an array literal"),
        (
            "integer a[2]; assign a[1]=2; initial a[1]=3;",
            "conflicting writers of `a[1]`",
        ),
        ("integer a=1; assign a=2;", "conflicting writers of `a`"),
        (
            "logic a[2], b[2]; assign a=b; initial a[0]=1;",
            "conflicting writers of `a[0]`",
        ),
        (
            "logic a[2], b[2]; assign a=b; assign a[1]=0;",
            "conflicting writers of `a[1]`",
        ),
        (
            "wire a[2], b[2]; assign #2 a=b;",
            "individual element drivers",
        ),
    ] {
        let error = compile(&format!("module m; {body} endmodule"))
            .err()
            .unwrap_or_else(|| panic!("accepted {body}"))
            .to_string();
        assert!(error.contains(message), "{body}: {error}");
    }
    for language in [Verilog2005, VerilogAms] {
        for source in [
            "module m; wire a[0:1], b[0:1]; assign a=b; endmodule",
            "module m; integer a; assign a=2; endmodule",
        ] {
            let compiler = compiler();
            let unit = compiler
                .prepare_testbench_roots(&[("m.v".into(), source.into())], language, None)
                .unwrap();
            assert!(unit.compile(Some("m")).is_err());
        }
    }
}

#[test]
fn continuous_reads_watch_only_the_selected_memory_words_and_live_indices() {
    let plan = compile(
        "module m;
         logic [7:0] a[-4:3], b[1:2][7:5];
         logic [2:0] idx;
         wire [7:0] single=a[-2], folded=a[1+1], repeated=a[-1]^a[1]^a[-1];
         wire [7:0] row=b[2][idx] | b[2][6];
         wire [7:0] dynamic_word = a[idx];
         wire [7:0] shape=$bits(b[1][idx]);
         endmodule",
    )
    .unwrap()
    .digital;
    let dependencies = |name: &str| {
        let driver = plan
            .drivers
            .iter()
            .find(|driver| plan.signals[usize::from(driver.target.signal)].name == name)
            .unwrap();
        let process = &plan.processes[usize::from(driver.process)];
        let mut names: Vec<_> = process
            .static_sensitivity
            .iter()
            .flat_map(|event| &event.terms)
            .map(|term| plan.signals[usize::from(term.signal)].name.as_str())
            .collect();
        names.sort_unstable();
        names
    };
    assert_eq!(dependencies("single"), ["a[-2]"]);
    assert_eq!(dependencies("folded"), ["a[2]"]);
    assert_eq!(dependencies("repeated"), ["a[-1]", "a[1]"]);
    assert_eq!(
        dependencies("row"),
        ["b[2][5]", "b[2][6]", "b[2][7]", "idx"]
    );
    assert_eq!(dependencies("dynamic_word").len(), 9);
    assert!(dependencies("shape").is_empty());
}

#[test]
fn conditional_array_driver_watches_the_predicate_and_both_sources() {
    let ir = compile(
        "module m;
        logic pick;
        logic [3:0] a[2:1], b[2];
        wire [3:0] out[0:1];
        assign out=pick ? a : b;
    endmodule",
    )
    .unwrap();
    let plan = &ir.digital;
    assert_eq!(plan.drivers.len(), 2);
    assert_eq!(plan.processes.len(), 1);
    let mut names: Vec<_> = plan.processes[0]
        .static_sensitivity
        .as_ref()
        .unwrap()
        .terms
        .iter()
        .map(|t| plan.signals[usize::from(t.signal)].name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["a[1]", "a[2]", "b[0]", "b[1]", "pick"]);
}

#[test]
fn parameter_arrays_refuse_bad_shapes_subscripts_and_scalar_overrides() {
    for statement in [
        "localparam logic [3:0] P[2][2]='{1,2};",
        "localparam logic [3:0] P[0]='{default:2};",
        "localparam logic [3:0] P[2]='{default:2}; initial P[0]=0;",
        "localparam logic [3:0] P[2]='{1,2}; initial value=P;",
        "localparam int P[2][2]='{default:0}; initial value=$size(P[unknown]);",
        "leaf #(.P(8'h12)) u();",
        "leaf #(.P('{1,2,3})) u();",
        "leaf u(); defparam u.P=8'h12;",
    ] {
        let source = format!(
            "module leaf #(parameter logic[3:0] P[2]='{{default:0}})();endmodule
            module m;logic [7:0] value;{statement} endmodule"
        );
        assert!(compile(&source).is_err(), "{statement}");
    }
}

#[test]
fn equal_total_bits_do_not_make_parameter_arrays_assignment_compatible() {
    for statement in [
        "localparam logic [7:0] R[1]=P;",
        "localparam logic [3:0] R[1][2]=P;",
        "localparam logic [7:0] R=P;",
        "scalar #(.T(P)) u();",
        "logic [7:0] a[1]=P;",
        "logic [3:0] a[3]=1 ? '{default:1} : P;",
        "logic signed [3:0] a[2]=1 ? '{1,2} : P;",
        "initial begin static bit [3:0] a[2]=0 ? P : '{1,2}; end",
        "initial begin const static logic [7:0] P=0; const static logic [3:0] a[2]=P; end",
        "logic [3:0] a[1][2];initial a=P;",
        "logic signed [3:0] a[2];initial a=P;",
        "bit [3:0] a[2];initial a=P;",
        "logic [3:0] a[2];initial begin logic [7:0] P;P=3; a=P;end",
        "logic [3:0] a[2];initial begin logic [7:0] a; a=P;end",
        "leaf #(.T(P),.W(8)) u();",
        "localparam bit [3:0] R[2]='{1,2};leaf #(.T(R)) u();",
        "localparam logic signed [3:0] R[2]='{1,2};leaf #(.T(R)) u();",
    ] {
        let source=format!("module leaf #(parameter int W=4,parameter logic [W-1:0] T[2]='{{default:0}})();endmodule
            module scalar #(parameter logic [7:0] T=0)();endmodule
            module m;localparam logic [3:0] P[2]='{{1,2}};{statement} endmodule");
        assert!(compile(&source).is_err(), "{statement}");
    }
}

#[test]
fn a_parameter_array_source_adds_no_continuous_driver_sensitivity() {
    let ir = compile(
        "module m;
        localparam logic [3:0] P[2]='{3,4};
        logic pick;
        logic [3:0] other[2];
        wire [3:0] data[1:0];
        assign data=pick ? P : other;
        endmodule",
    )
    .unwrap();
    let plan = &ir.digital;
    assert_eq!(plan.drivers.len(), 2);
    assert_eq!(plan.processes.len(), 1);
    let mut names: Vec<_> = plan.processes[0]
        .static_sensitivity
        .as_ref()
        .unwrap()
        .terms
        .iter()
        .map(|t| plan.signals[usize::from(t.signal)].name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["other[0]", "other[1]", "pick"]);

    let ir = compile(
        "module m;
        localparam logic [3:0] P[2]='{3,4};
        wire [3:0] data[1:0];
        assign data=P;
        endmodule",
    )
    .unwrap();
    assert_eq!(ir.digital.drivers.len(), 2);
    assert_eq!(ir.digital.processes.len(), 1);
    assert!(ir.digital.processes[0].static_sensitivity.is_none());
}

#[test]
fn numeric_arrays_use_the_same_digital_initializers_with_and_without_a_process() {
    use rspice_veriloga::canonical_ir::{
        digital::DigitalInitialValue, digital_value::FourStateValue,
    };
    for process in ["", "logic seen; initial seen=volts[2] > volts[1];"] {
        let ir = compile(&format!(
            "module m;
            real volts[2:1] = 1'bx ? '{{2.5,3.4}} : '{{2.5,3.2}};
            integer offsets[2]='{{2,-3}};
            {process}
            endmodule"
        ))
        .unwrap();
        assert!(ir.digital.analog_probes.is_empty());
        let initial = |name: &str| {
            ir.digital
                .signals
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .initial_value
                .as_ref()
                .unwrap()
        };
        assert_eq!(
            initial("offsets[1]"),
            &DigitalInitialValue::FourState(FourStateValue::from_integer(32, -3))
        );
        assert_eq!(initial("volts[2]"), &DigitalInitialValue::Real(2.5));
        assert_eq!(initial("volts[1]"), &DigitalInitialValue::Real(0.0));
    }
}
