//! The SystemVerilog front end: the keyword set a file's name or
//! `` `begin_keywords `` selects (IEEE 1800-2017 section 22.14), packages and
//! imports (clause 26), and user-defined nettypes (section 6.6.7).

use rspice_veriloga::ast::SourceLanguage::{SystemVerilog, Verilog2005};
use rspice_veriloga::canonical_ir::digital::DigitalRealResolution;
use rspice_veriloga::{
    CompilerOptions, NoPipelineControl, PreparedRuntimeSource, ProviderCompileError,
    SourceCompileDiagnostic, SourceProviderLimits, VerilogACompiler,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn sv_end_labels_match_modules_and_named_generate_and_procedural_blocks() {
    let files = Sources::new();
    files.write(
        "labels.sv",
        r#"
        module child; endmodule : child
        module m;
          if (1) begin : outer
            if (1) begin : inner
              child c();
              initial begin : startup
                fork : report $display("done"); join : report
              end : startup
            end : inner
          end : outer
        endmodule : m
    "#,
    );
    files.compiles(&["labels.sv"], "m");
    for (body, name) in [
        ("endmodule : M", "module `m`"),
        (
            "if(0) begin : one end : other endmodule",
            "generate block `one`",
        ),
        ("initial begin : one end : other endmodule", "block `one`"),
        ("initial fork : one join : other endmodule", "fork `one`"),
        ("initial begin end : other endmodule", "no matching block"),
    ] {
        files.write("bad.sv", &format!("module m;\n{body}\n"));
        let error = files.refusal(&["bad.sv"], "m");
        assert_eq!(error.line, Some(2), "{error:?}");
        assert!(
            error.message.contains("end label") && error.message.contains(name),
            "{error:?}"
        );
    }
    files.write("plain.v", "module m; endmodule : m");
    assert_eq!(files.refusal(&["plain.v"], "m").line, Some(1));
}

#[test]
fn sv_subroutine_closing_labels_refer_to_the_declared_routine() {
    let files = Sources::new();
    for (item, closing) in [
        ("task automatic run; begin end endtask", "run"),
        ("function automatic int f(); return 1; endfunction", "f"),
    ] {
        files.write(
            "good.sv",
            &format!("module m;\n{item} : {closing}\nendmodule : m"),
        );
        files.compiles(&["good.sv"], "m");
        files.write(
            "bad.sv",
            &format!("module m;\n{item} : wrong\nendmodule : m"),
        );
        let error = files.refusal(&["bad.sv"], "m");
        assert_eq!(error.line, Some(2), "{error:?}");
        assert!(
            error.message.contains("wrong") && error.message.contains(closing),
            "{error:?}"
        );
    }
}

#[test]
fn sv_primitive_and_package_labels_match_at_unit_scope() {
    let files = Sources::new();
    for (item, name) in [
        (
            "primitive buffer1(y,a); output y; input a; table 0 : 0; 1 : 1; endtable endprimitive",
            "buffer1",
        ),
        ("package p; parameter N=3; endpackage", "p"),
    ] {
        files.write("good.sv", &format!("{item} : {name}\nmodule m; endmodule"));
        files.compiles(&["good.sv"], "m");
        files.write("bad.sv", &format!("{item} : wrong\nmodule m; endmodule"));
        let error = files.refusal(&["bad.sv"], "m");
        assert_eq!(error.line, Some(1), "{error:?}");
        assert!(
            error.message.contains("wrong") && error.message.contains(name),
            "{error:?}"
        );
    }
}

#[test]
fn elaboration_tasks_follow_only_the_selected_instances_and_report_the_macro_site() {
    let files = Sources::new();
    files.write(
        "guard.svh",
        r#"`define CHECK(W) $error("bad depth %0d in %m",W)
module leaf #(parameter int DEPTH=0);
  if (DEPTH <= 0) begin : bad
    `CHECK(DEPTH);
  end
endmodule : leaf
"#,
    );
    let make = |depth| {
        format!(
            r#"`include "guard.svh"
module m;
  leaf #(.DEPTH(2)) ok();
  leaf #(.DEPTH({depth})) dut();
  if(0) begin : unused $fatal(1, "inactive", bad_name); end
  initial $display("done");
endmodule : m"#
        )
    };
    files.write("root.sv", &make(3));
    files.compiles(&["root.sv"], "m");
    files.write("root.sv", &make(0));
    let err = files.refusal(&["root.sv"], "m");
    assert_eq!((file_of(&err), err.line), ("guard.svh", Some(4)), "{err:?}");
    assert_eq!(err.code, "VA-SEM-ELABORATION-ERROR");
    assert!(err.message.contains("bad depth 0 in m.dut.bad"), "{err:?}");
}

#[test]
fn elaboration_tasks_reject_nonconstant_values_without_running_side_effects() {
    let files = Sources::new();
    for (item, detail) in [
        ("int data; $warning(\"%d\",data);", "constant"),
        ("int data; $info(data++);", "constant"),
        ("$info($time);", "constant"),
        ("$info($random);", "constant"),
        (
            "int data; function int change(); data++; return 1; endfunction $info(change());",
            "constant",
        ),
        ("$fatal(7,\"bad\");", "finish number"),
        ("$display(\"invalid item\");", "module item"),
        ("$finish;", "module item"),
    ] {
        files.write("bad.sv", &format!("module m;\n{item}\nendmodule"));
        let err = files.refusal(&["bad.sv"], "m");
        assert_eq!(err.line, Some(2), "{item}: {err:?}");
        assert!(err.message.contains(detail), "{item}: {err:?}");
    }
    files.write("plain.v", "module m; $info(\"SV only\"); endmodule");
    assert_eq!(files.refusal(&["plain.v"], "m").line, Some(1));
}

#[test]
fn property_grouping_preserves_expression_precedence_and_rejects_invalid_actions() {
    let files = Sources::new();
    let module = |body: &str| format!("module m; logic c,a,b,d;\n{body}\nendmodule");
    files.write(
        "good.sv",
        &module(
            r#"
      x: assert property (@(posedge c) ((a) && b) |-> d);
      chain: assert property (@(posedge c) (a |-> b |=> d));
      y: assert property (@(posedge c) (((a) && b) |=> ##[1:2] (d)));
      z: assert property (@(posedge c) disable iff ((a || b) !== '0) (((d |-> b))))
          else begin $error("at %m: %s %0d","d",4); end
    "#,
        ),
    );
    files.compiles(&["good.sv"], "m");
    for body in [
        "assert property (@(posedge c) (a |-> b);",
        "assert property (@(posedge c) (a |-> b) && d);",
        "assert property (@(posedge c) (a |=> b |=> d));",
        "assert property (@(posedge c) disable iff ($past(a)) d);",
        "assert property (@(posedge c) d) else begin $error(); a=1; end",
        "assert property (@(posedge c) d) else begin $error(\"%d\",a++); end",
    ] {
        files.write("bad.sv", &module(body));
        assert_eq!(files.refusal(&["bad.sv"], "m").line, Some(2), "{body}");
    }
}

#[test]
fn malformed_nested_string_formats_fail_at_the_call() {
    let files = Sources::new();
    for argument in ["$sformatf()", "$sformatf(42)", "$sformatf(fmt,1)"] {
        files.write(
            "bad.sv",
            &format!("module m; integer fmt;\ninitial $display(\"%s\", {argument}); endmodule"),
        );
        let d = files.refusal(&["bad.sv"], "m");
        assert_eq!(d.line, Some(2), "{d:?}");
        assert!(d.message.contains("literal format string"), "{d:?}");
    }
}

#[test]
fn selected_guard_precedes_the_oversize_width_that_it_diagnoses() {
    let files = Sources::new();
    let leaf = r#"module count #(parameter int unsigned N=8)(input logic [N-1:0] data);
      if (N==0) begin : bad $error("invalid %0d at %m", N); end
    endmodule"#;
    files.write("count.sv", leaf);
    files.write(
        "wrapper.sv",
        "module wrapper; count #(.N(0)) u(); endmodule",
    );
    let diagnostics = files.refusals_with(&compiler(), &["count.sv", "wrapper.sv"], "wrapper");
    assert_eq!(
        diagnostics[0].code, "VA-SEM-ELABORATION-ERROR",
        "{diagnostics:?}"
    );
    assert!(
        diagnostics[0]
            .message
            .contains("invalid 0 at wrapper.u.bad"),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("4294967296 bits"))
    );
    files.write("standalone.sv", &leaf.replace("N=8", "N=0"));
    let err = files.refusal(&["standalone.sv"], "count");
    assert_eq!(err.code, "VA-SEM-ELABORATION-ERROR", "{err:?}");
    assert!(err.message.contains("invalid 0 at count.bad"), "{err:?}");
    files.write("safe.sv", "module wrapper; count #(.N(4)) u(); endmodule");
    files.compiles(&["count.sv", "safe.sv"], "wrapper");
}

#[test]
fn active_elaboration_fatal_cannot_turn_into_a_time_zero_process() {
    let files = Sources::new();
    files.write(
        "fatal.sv",
        r#"module m;
      function automatic int count(input int n); return 2*n; endfunction
      for(genvar i=0;i<2;i++) begin : lane
        if(i==1) begin : check_width
          $fatal(1,"lane %m requires %0d bits",count(i));
        end
      end
      initial $display("too late");
    endmodule"#,
    );
    let err = files.refusal(&["fatal.sv"], "m");
    assert_eq!(err.code, "VA-SEM-ELABORATION-FATAL", "{err:?}");
    assert_eq!(err.line, Some(5), "{err:?}");
    assert!(
        err.message
            .contains("lane m.lane[1].check_width requires 2 bits"),
        "{err:?}"
    );
}

#[test]
fn dynamic_storage_and_interface_features_get_specific_refusals() {
    let files = Sources::new();
    for dimension in ["[]", "[$]", "[$:8]"] {
        files.write(
            "storage.sv",
            &format!("module m; logic a{dimension}; endmodule"),
        );
        let error = files.refusal(&["storage.sv"], "m");
        assert_eq!(error.code, "VA-PARSE-SV-UNSUPPORTED");
        assert!(error.message.contains("dynamic arrays and queues"));
    }
    files.write(
        "links.sv",
        "interface c; clocking cb; endclocking endinterface module m; endmodule",
    );
    let missing_event = files.refusal(&["links.sv"], "m");
    assert_eq!(missing_event.code, "VA-PARSE-EXPECTED");
    assert!(missing_event.message.contains("'@'"), "{missing_event:?}");
    let interface = "interface c; logic clk, data;
        clocking cb @(posedge clk); input data; endclocking endinterface";
    files.write(
        "clock.sv",
        &format!("{interface} module m; c link(); endmodule"),
    );
    files.compiles(&["clock.sv"], "m");
    files.write(
        "virtual.sv",
        &format!("{interface} module m; virtual interface c link; endmodule"),
    );
    let error = files.refusal(&["virtual.sv"], "m");
    assert_eq!(error.code, "VA-PARSE-SV-OUTSIDE-SUBSET", "{error:?}");
    assert!(error.message.contains("virtual"), "{error:?}");
}

#[test]
fn typed_parameter_specializations_rebuild_widths_values_and_plan_identity() {
    use rspice_veriloga::{ScalarParameterValue, canonical_ir::digital::DigitalInitialValue};
    let files = Sources::new();
    files.write(
        "typed.sv",
        "module typed #(parameter int unsigned WIDTH=4, parameter bit [WIDTH-1:0] CODE='1,
                        localparam int AW=$clog2(WIDTH)) (output logic [WIDTH-1:0] q);
           logic [WIDTH-1:0] saved=CODE;
           logic [31:0] address_bits=AW;
           always_comb q=saved;
         endmodule",
    );
    let compiler = compiler();
    let unit = files.unit_with(&compiler, &["typed.sv"]).unwrap();
    let base = unit.compile_runtime(Some("typed")).unwrap();
    let specialize = |width, code| {
        let overrides = [
            ("WIDTH", ScalarParameterValue::Integer(width)),
            ("CODE", ScalarParameterValue::Integer(code)),
        ];
        let report = compiler
            .specialize_mixed_runtime_typed(&base.canonical_ir, &overrides, &NoPipelineControl)
            .unwrap();
        let plan = &report.canonical_ir.digital;
        let read = |name| {
            let entry = plan.signals.iter().find(|s| s.name == name).unwrap();
            let Some(DigitalInitialValue::FourState(bits)) = &entry.initial_value else {
                panic!("missing initializer {name}");
            };
            (bits.width(), bits.to_u64().unwrap())
        };
        assert_eq!(
            read("saved"),
            (width as u32, code as u64 & ((1 << width) - 1))
        );
        assert_eq!(
            read("address_bits"),
            (32, u64::from((width as u64).ilog2()))
        );
        plan.content_identity
    };
    let narrow = specialize(4, 0x123);
    assert_ne!(narrow, specialize(8, 0x123));
    assert_ne!(narrow, specialize(4, 0x101));
    assert_eq!(narrow, specialize(4, 0x123));
}

#[test]
fn line_locations_survive_artifact_replay_but_editor_spans_stay_physical() {
    let files = Sources::new();
    let compiler = compiler();
    let mut first = None;
    for number in [40, 70, 40] {
        files.write(
            "flip.sv",
            &format!(
                r#"`line {number} "generated/flip.sv" 1
module flip #(parameter DELAY=1) (output logic q=0);
    always #DELAY q=~q;
    initial $warning("mapped");
endmodule
"#
            ),
        );
        let unit = files.unit_with(&compiler, &["flip.sv"]).unwrap();
        let cold = unit.compile_runtime(Some("flip")).unwrap();
        let replay = compiler
            .prepare_artifact_runtime_source(&cold.canonical_ir, &NoPipelineControl)
            .unwrap()
            .compile_runtime(None)
            .unwrap();
        let identity = cold.canonical_ir.runtime_source_identity();
        let original = *first.get_or_insert(identity);
        assert_eq!(identity == original, number == 40);
        assert_eq!(identity, replay.canonical_ir.runtime_source_identity());
        for report in [&cold, &replay] {
            let plan = &report.canonical_ir.digital;
            for (slot, expected) in [
                (&plan.signals[0].origin, number),
                (&plan.processes[0].origin, number + 1),
                (&plan.system_calls[0].origin, number + 2),
            ] {
                let site = slot.as_ref().unwrap();
                assert_eq!(site.file, "generated/flip.sv");
                assert_eq!(site.line, expected);
            }
        }
    }
    let source = "`line 70 \"generated/flip.sv\" 1\nmodule flip;\ninitial #;\nendmodule";
    let real = files.write("flip.sv", source);
    let error = files.refusal(&["flip.sv"], "flip");
    assert_eq!(error.line, Some(3), "{error:?}");
    assert_eq!(
        PathBuf::from(error.path.unwrap()).canonicalize().unwrap(),
        real.canonicalize().unwrap()
    );
}

#[test]
fn loaded_testbench_roots_keep_order_locations_and_keyword_boundaries() {
    let compiler = compiler();
    let roots = [
        (
            "defs.SV".into(),
            "`define FACTOR 1.5\npackage p; localparam real K = `FACTOR; endpackage".into(),
        ),
        (
            "classic.v".into(),
            "module classic; reg logic; initial logic=0; endmodule".into(),
        ),
        (
            "top.sv".into(),
            "`timescale 1ns/1ps\nmodule top; import p::*;\n initial $display(K); endmodule".into(),
        ),
    ];
    let unit = compiler
        .prepare_testbench_roots(&roots, Verilog2005, None)
        .unwrap();
    let (declared, _) = unit.declared_modules().unwrap();
    assert_eq!(declared, ["classic", "top"]);
    unit.compile(Some("top")).unwrap();
    unit.compile(Some("classic")).unwrap();
    for (needle, file, line) in [("package p", 0, 2), ("reg logic", 1, 1), ("$display", 2, 3)] {
        assert_eq!(
            unit.origin(unit.source().find(needle).unwrap()),
            Some((roots[file].0.as_path(), line))
        );
    }
    // Reusing the same compiler with a different root mode must not reuse
    // the earlier package interpretation or leak macros between units.
    let mut renamed = roots.clone();
    renamed[0].0 = "defs.v".into();
    assert!(
        compiler
            .prepare_testbench_roots(&renamed, Verilog2005, None)
            .unwrap()
            .compile(Some("top"))
            .is_err()
    );
    let explicit = [renamed[0].clone(), renamed[2].clone()];
    compiler
        .prepare_testbench_roots(&explicit, SystemVerilog, None)
        .unwrap()
        .compile(Some("top"))
        .unwrap();
    let again = compiler
        .prepare_testbench_roots(&roots, Verilog2005, None)
        .unwrap();
    assert_eq!(unit.source(), again.source());
}

#[test]
fn repeated_testbench_roots_expand_in_place_and_reject_conflicting_text() {
    let compiler = compiler();
    let flags = (
        PathBuf::from("flags.sv"),
        String::from("`ifdef SEEN\n`define TWICE 1\n`else\n`define SEEN\n`endif"),
    );
    let mut roots = [
        flags.clone(),
        flags,
        (
            "top.sv".into(),
            "module top; initial $display(`TWICE); endmodule".into(),
        ),
    ];
    let unit = compiler
        .prepare_testbench_roots(&roots, Verilog2005, None)
        .unwrap();
    assert!(unit.source().contains("$display(1)"));
    roots[1].1.clear();
    assert!(
        matches!(compiler.prepare_testbench_roots(&roots, Verilog2005, None), Err(rspice_veriloga::CompileError::Preprocess(e)) if e.message.contains("Conflicting contents"))
    );
}

/// A directory of source files, removed afterwards.
struct Sources(PathBuf);

impl Sources {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rspice-sv-grammar-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, source: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, source).unwrap();
        path
    }

    /// The files, already written, prepared as one compilation unit.
    fn unit(&self, names: &[&str]) -> Result<PreparedRuntimeSource, ProviderCompileError> {
        self.unit_with(&compiler(), names)
    }

    fn unit_with(
        &self,
        compiler: &VerilogACompiler,
        names: &[&str],
    ) -> Result<PreparedRuntimeSource, ProviderCompileError> {
        let paths: Vec<PathBuf> = names.iter().map(|name| self.0.join(name)).collect();
        let paths: Vec<&std::path::Path> = paths.iter().map(PathBuf::as_path).collect();
        compiler.prepare_unit_runtime_source_with_diagnostics(
            &paths,
            SourceProviderLimits::UNBOUNDED,
            &NoPipelineControl,
        )
    }

    /// The first error diagnostic of preparing `names` and compiling `top`.
    fn refusal(&self, names: &[&str], top: &str) -> SourceCompileDiagnostic {
        self.refusals_with(&compiler(), names, top)
            .into_iter()
            .next()
            .expect("an error diagnostic")
    }

    /// Every error diagnostic of preparing `names` with `compiler` and
    /// compiling `top`.
    fn refusals_with(
        &self,
        compiler: &VerilogACompiler,
        names: &[&str],
        top: &str,
    ) -> Vec<SourceCompileDiagnostic> {
        let diagnostics = match self.unit_with(compiler, names) {
            Err(ProviderCompileError::Compile { diagnostics, .. }) => diagnostics,
            Err(ProviderCompileError::Source(error)) => panic!("preprocessing failed: {error}"),
            Ok(prepared) => match prepared.compile_runtime(Some(top)) {
                Ok(_) => panic!("{top} compiled"),
                Err(error) => prepared.diagnostics_for_error(&error),
            },
        };
        diagnostics
            .into_iter()
            .filter(|diagnostic| {
                diagnostic.severity == rspice_veriloga::CompileDiagnosticSeverity::Error
            })
            .collect()
    }

    /// The preprocessor's refusal of `names`.
    fn preprocessor_refusal(&self, names: &[&str]) -> rspice_veriloga::PreprocessorError {
        match self.unit(names) {
            Err(ProviderCompileError::Source(error)) => error,
            Err(error) => panic!("not a preprocessor refusal: {error}"),
            Ok(_) => panic!("prepared"),
        }
    }

    /// `top`, compiled from `names` as one unit.
    fn compiles(&self, names: &[&str], top: &str) {
        self.compiles_with(&compiler(), names, top);
    }

    fn compiles_with(&self, compiler: &VerilogACompiler, names: &[&str], top: &str) {
        let prepared = self
            .unit_with(compiler, names)
            .unwrap_or_else(|error| panic!("{error}"));
        if let Err(error) = prepared.compile_runtime(Some(top)) {
            panic!("{error}: {:?}", prepared.diagnostics_for_error(&error));
        }
    }
}

impl Drop for Sources {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compiler() -> VerilogACompiler {
    VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    })
}

fn file_of(diagnostic: &SourceCompileDiagnostic) -> &str {
    diagnostic
        .path
        .as_deref()
        .and_then(|path| path.rsplit(['/', '\\']).next())
        .unwrap_or_default()
}

/// The words of Verilog-AMS are names in SystemVerilog, so an `analog` block
/// in a `.sv` file is refused as what it is, on the line it is written on.
#[test]
fn analog_content_in_a_systemverilog_file_is_refused_by_name() {
    let files = Sources::new();
    files.write(
        "m.sv",
        "// header\nmodule m;\n  analog begin\n  end\nendmodule\n",
    );
    let refusal = files.refusal(&["m.sv"], "m");
    assert_eq!(refusal.code, "VA-SV-ANALOG", "{refusal:?}");
    assert!(
        refusal.message.contains("module `m`") && refusal.message.contains(".vams"),
        "{}",
        refusal.message
    );
    assert_eq!(
        (file_of(&refusal), refusal.line, refusal.column),
        ("m.sv", Some(3), Some(3))
    );

    // The wrapper that selects the set sits on the file's first line, which
    // keeps both its line and its columns.
    files.write("one.sv", "module one; analog begin end endmodule\n");
    let refusal = files.refusal(&["one.sv"], "one");
    assert_eq!(refusal.code, "VA-SV-ANALOG");
    assert_eq!(
        (file_of(&refusal), refusal.line, refusal.column),
        ("one.sv", Some(1), Some(13))
    );
}

/// `` `begin_keywords "1800-2017" `` selects SystemVerilog in a file of any
/// name, and `` `end_keywords `` returns to Verilog-AMS for what follows.
#[test]
fn begin_keywords_selects_systemverilog_in_a_verilog_file() {
    let files = Sources::new();
    files.write(
        "m.v",
        "`begin_keywords \"1800-2017\"\nmodule sv_side;\n  analog begin end\nendmodule\n\
         `end_keywords\n",
    );
    let refusal = files.refusal(&["m.v"], "sv_side");
    assert_eq!(refusal.code, "VA-SV-ANALOG");
    assert_eq!((file_of(&refusal), refusal.line), ("m.v", Some(3)));

    files.write(
        "both.vams",
        "`include \"disciplines.vams\"\n`begin_keywords \"1800-2017\"\nmodule sv_side;\n\
         endmodule\n`end_keywords\nmodule ams(p);\n  inout p;\n  electrical p;\n  analog \
         V(p) <+ 0.0;\nendmodule\n",
    );
    files.compiles(&["both.vams"], "ams");
}

/// The set a file selects, or its directives leave, ends with the file: an
/// unbalanced `` `begin_keywords `` in one file of a unit does not leave the
/// next file in SystemVerilog.
#[test]
fn an_unclosed_keyword_region_ends_with_its_file() {
    let files = Sources::new();
    files.write(
        "open.v",
        "`begin_keywords \"1800-2017\"\nmodule open_sv;\nendmodule\n",
    );
    files.write(
        "ams.vams",
        "`include \"disciplines.vams\"\nmodule ams(p);\n  inout p;\n  electrical p;\n  analog \
         V(p) <+ 0.0;\nendmodule\n",
    );
    files.compiles(&["open.v", "ams.vams"], "ams");
    files.write("first.sv", "module first;\nendmodule\n");
    files.compiles(&["first.sv", "ams.vams"], "ams");
}

/// IEEE 1800-2017 section 22.14: the keyword set changes only between design
/// elements. A SystemVerilog file included inside a Verilog-AMS module is
/// refused, naming the file; the same file included between modules, or
/// inside a SystemVerilog module, changes nothing it may not.
#[test]
fn a_systemverilog_include_inside_a_verilog_ams_module_is_refused_naming_it() {
    let files = Sources::new();
    files.write("decls.svh", "  real r;\n");
    files.write(
        "top.vams",
        "module top;\n`include \"decls.svh\"\nendmodule\n",
    );
    let refusal = files.refusal(&["top.vams"], "top");
    assert_eq!(
        refusal.code, "VA-LEX-KEYWORDS-INSIDE-ELEMENT",
        "{refusal:?}"
    );
    assert!(
        refusal.message.contains("decls.svh") && refusal.message.contains("module `top`"),
        "{}",
        refusal.message
    );

    files.write(
        "sv_top.sv",
        "module sv_top;\n`include \"decls.svh\"\nendmodule\n",
    );
    files.compiles(&["sv_top.sv"], "sv_top");

    files.write(
        "inside.v",
        "module inside;\n`begin_keywords \"1800-2017\"\n`end_keywords\nendmodule\n",
    );
    let refusal = files.refusal(&["inside.v"], "inside");
    assert_eq!(refusal.code, "VA-LEX-KEYWORDS-INSIDE-ELEMENT");
    assert_eq!((file_of(&refusal), refusal.line), ("inside.v", Some(2)));
}

/// The keyword directives are read, not ignored: a version this compiler
/// does not carry, a specifier no standard defines and an `` `end_keywords ``
/// with nothing to close are refused, and the 1364 ones warn no more.
#[test]
fn keyword_directives_are_checked_and_no_longer_warn() {
    let files = Sources::new();
    files.write(
        "v2012.v",
        "`begin_keywords \"1800-2012\"\nmodule m;\nendmodule\n",
    );
    let error = files.preprocessor_refusal(&["v2012.v"]);
    assert!(error.message.contains("1800-2012"), "{}", error.message);
    assert_eq!(error.line, 1);
    files.write(
        "unknown.v",
        "`begin_keywords \"1364-2008\"\nmodule m;\nendmodule\n",
    );
    assert!(
        files
            .preprocessor_refusal(&["unknown.v"])
            .message
            .contains("names no keyword set")
    );
    files.write("stray.v", "module m;\nendmodule\n`end_keywords\n");
    assert_eq!(files.preprocessor_refusal(&["stray.v"]).line, 3);

    files.write(
        "classic.v",
        "`begin_keywords \"1364-2005\"\nmodule classic;\n  reg r;\n  initial r = 1'b0;\n\
         endmodule\n`end_keywords\n",
    );
    let prepared = files.unit(&["classic.v"]).unwrap();
    let warned: Vec<_> = prepared
        .diagnostics()
        .iter()
        .filter(|diagnostic| diagnostic.code == "VA-PARSE-IGNORED-DIRECTIVE")
        .collect();
    assert!(warned.is_empty(), "{warned:?}");
    prepared.compile_runtime(Some("classic")).unwrap();
}

/// The discipline header is Verilog-AMS, so a SystemVerilog file that
/// includes it is told so instead of misparsing it.
#[test]
fn the_discipline_header_is_refused_in_systemverilog_text() {
    let files = Sources::new();
    files.write(
        "m.sv",
        "`include \"disciplines.vams\"\nmodule m;\nendmodule\n",
    );
    let error = files.preprocessor_refusal(&["m.sv"]);
    assert!(
        error.message.contains("disciplines.vams") && error.message.contains(".vams"),
        "{}",
        error.message
    );
    assert_eq!(error.line, 1);
}

/// `` `begin_keywords "1800-2017" `` in a `.v` file makes `package`, `import`
/// and `nettype` the keywords they are; without it they are names, and a
/// package is no declaration at all.
#[test]
fn begin_keywords_in_a_verilog_file_makes_package_parse() {
    let files = Sources::new();
    let body = "package p;\n  nettype real rnet;\n  localparam real K = 1.5;\nendpackage\nmodule m;\n  \
                import p::*;\n  rnet n;\n  assign n = K;\nendmodule\n";
    files.write(
        "selected.v",
        &format!("`begin_keywords \"1800-2017\"\n{body}`end_keywords\n"),
    );
    files.compiles(&["selected.v"], "m");
    files.write("plain.v", body);
    let refusal = files.refusal(&["plain.v"], "m");
    assert_eq!((file_of(&refusal), refusal.line), ("plain.v", Some(1)));
}

/// Nettype nets and ports, ANSI and not (IEEE 1800-2017 sections 6.6.7 and
/// 23.2.2), through a package, a scoped name and an alias.
#[test]
fn nettype_nets_and_ports_compile() {
    let files = Sources::new();
    files.write("pk.sv", "package pk;\n  nettype real rnet;\nendpackage\n");
    files.write(
        "ansi.sv",
        "module ansi import pk::*; (input rnet x, output pk::rnet y);\n  assign y = 2.0 * x;\n\
         endmodule\n",
    );
    files.compiles(&["pk.sv", "ansi.sv"], "ansi");
    files.write(
        "plain.sv",
        "module plain(x, y);\n  import pk::*;\n  nettype rnet alias_net;\n  input rnet x;\n  \
         output alias_net y;\n  assign y = x;\nendmodule\n",
    );
    files.compiles(&["plain.sv", "pk.sv"], "plain");
}

#[test]
fn integral_nettypes_accept_packed_ranges_atoms_and_named_data() {
    let files = Sources::new();
    files.write(
        "types.sv",
        "package p;
           localparam W=5;
           typedef bit [W-1:0] bits_t;
           nettype bits_t vec;
           nettype logic signed [W-1:0] signed_vec;
         endpackage
         module m(input p::vec d, output p::signed_vec q);
           nettype int unsigned word;
           nettype p::signed_vec copy_t;
           word a;
           copy_t b;
           assign a=d;
           assign b=a;
           assign q=b;
         endmodule\n",
    );
    files.compiles(&["types.sv"], "m");
}

#[test]
fn fixed_unpacked_records_allow_real_and_integral_members() {
    let files = Sources::new();
    files.write(
        "record.sv",
        "module m;
       typedef struct {real voltage, resistance; bit active; logic [3:0] tag;} source_t;
       nettype source_t link_t;
       nettype struct {real voltage; bit active;} probe_t;
       link_t n;
       probe_t p;
     endmodule\n",
    );
    files.compiles(&["record.sv"], "m");
    for (decl, expected) in [
        ("typedef struct packed {real v;} bad;", "unpacked struct"),
        (
            "typedef struct {real v; bit v;} bad;",
            "duplicate record member",
        ),
        (
            "nettype struct {real v[1:0];} bad;",
            "unpacked arrays inside records",
        ),
    ] {
        files.write("bad.sv", &format!("module m; {decl} endmodule\n"));
        let refusal = files.refusal(&["bad.sv"], "m");
        assert!(
            refusal.message.contains(expected),
            "{decl}: {}",
            refusal.message
        );
    }
}

#[test]
fn constructs_outside_the_subset_are_refused_by_name() {
    let files = Sources::new();
    let refusal = |name: &str, source: &str| {
        files.write(name, source);
        files.refusal(&[name], "m")
    };
    let structured = refusal(
        "struct.sv",
        "module m;\n  nettype struct packed { real v; } s;\nendmodule\n",
    );
    assert!(
        structured.message.contains("struct data"),
        "{}",
        structured.message
    );
    let variable = refusal(
        "variable.sv",
        "package p;\n  automatic real v;\nendpackage\nmodule m;\nendmodule\n",
    );
    assert!(
        variable.message.contains("package variables"),
        "{}",
        variable.message
    );
    let export = refusal(
        "export.sv",
        "package p;\n  export q::*;\nendpackage\nmodule m;\nendmodule\n",
    );
    assert!(export.message.contains("`export`"), "{}", export.message);
    let outside = refusal("outside.sv", "module m;\n  shortreal l;\nendmodule\n");
    assert_eq!(outside.code, "VA-PARSE-SV-OUTSIDE-SUBSET");
    assert!(
        outside.message.contains("`shortreal`")
            && outside.message.contains("outside the RSpice SV-RNM subset"),
        "{}",
        outside.message
    );
    assert_eq!((outside.line, outside.column), (Some(2), Some(3)));
}

/// A Verilog-AMS discipline is analog content wherever it types a net of a
/// SystemVerilog module, and `wreal` is told it is Verilog-AMS's.
#[test]
fn disciplines_and_wreal_are_not_nettypes() {
    let files = Sources::new();
    files.write(
        "disc.sv",
        "module m(p);\n  inout p;\n  electrical p;\nendmodule\n",
    );
    let refusal = files.refusal(&["disc.sv"], "m");
    assert_eq!(refusal.code, "VA-SV-ANALOG", "{refusal:?}");
    assert_eq!(refusal.line, Some(3));
    files.write("wreal.sv", "module m;\n  wreal w;\nendmodule\n");
    let refusal = files.refusal(&["wreal.sv"], "m");
    assert_eq!(refusal.code, "VA-SEM-SV-NETTYPE");
    assert!(
        refusal.message.contains("Verilog-AMS net type"),
        "{}",
        refusal.message
    );
    files.write("unknown.sv", "module m;\n  missing_type w;\nendmodule\n");
    let refusal = files.refusal(&["unknown.sv"], "m");
    assert!(
        refusal.message.contains("no nettype `missing_type`"),
        "{}",
        refusal.message
    );
}

/// IEEE 1800-2017 section 26.2: a package name is declared once in the
/// compilation unit, and the refusal names both files that declare it.
#[test]
fn a_duplicate_package_names_both_files() {
    let files = Sources::new();
    files.write(
        "one.sv",
        "package p;\n  localparam real K = 1.0;\nendpackage\n",
    );
    files.write(
        "two.sv",
        "// again\npackage p;\n  localparam real K = 2.0;\nendpackage\n",
    );
    files.write("m.sv", "module m;\nendmodule\n");
    let refusal = files.refusal(&["one.sv", "two.sv", "m.sv"], "m");
    assert_eq!(refusal.code, "VA-UNIT-DUPLICATE-PACKAGE");
    assert!(
        refusal.message.contains("one.sv") && refusal.message.contains("two.sv"),
        "{}",
        refusal.message
    );
    assert_eq!((file_of(&refusal), refusal.line), ("two.sv", Some(2)));
}

/// Section 6.6.7: a real nettype declared without a resolution function
/// admits one driver. Two are refused once at each, on its line, and a
/// `wreal_resolution=sum`, which folds the plain `wreal` beside them, leaves
/// that refusal as it is: the nettype net is never summed.
#[test]
fn a_real_nettype_net_with_two_drivers_is_refused_at_each_under_every_resolution() {
    let files = Sources::new();
    files.write(
        "two.sv",
        "package pk;\n  nettype real rnet;\nendpackage\nmodule two;\n  import pk::*;\n  \
         rnet n;\n  real a, b;\n  assign n = a;\n  assign n = b;\nendmodule\n",
    );
    files.write(
        "w.vams",
        "module w;\n  wreal a, b, n;\n  assign n = a;\n  assign n = b;\nendmodule\n",
    );
    for resolution in [DigitalRealResolution::Single, DigitalRealResolution::Sum] {
        let compiler = VerilogACompiler::new(CompilerOptions {
            enable_ams: true,
            wreal_resolution: resolution,
            ..CompilerOptions::default()
        });
        let refusals = files.refusals_with(&compiler, &["two.sv"], "two");
        let lines: Vec<_> = refusals.iter().map(|refusal| refusal.line).collect();
        assert_eq!(lines, [Some(8), Some(9)], "{resolution:?}: {refusals:?}");
        for (refusal, which) in refusals
            .iter()
            .zip(["driver 1 of its 2", "driver 2 of its 2"])
        {
            for expected in ["`n`", which, "section 6.6.7"] {
                assert!(
                    refusal.message.contains(expected),
                    "{expected}: {}",
                    refusal.message
                );
            }
        }
    }
    let sum = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        wreal_resolution: DigitalRealResolution::Sum,
        ..CompilerOptions::default()
    });
    files.compiles_with(&sum, &["w.vams"], "w");
}

/// A `.sv` file in a virtual bundle, as a project or the browser worker
/// hands one over, is read under the 1800-2017 keywords too.
#[test]
fn a_virtual_systemverilog_file_reads_under_its_keywords() {
    let bundle = rspice_veriloga::VirtualSourceBundle::new(
        "m.sv",
        [rspice_veriloga::VirtualSourceFile::new(
            "m.sv",
            "// a real nettype\n`timescale 1ns/1ps\npackage p;\n  nettype real rnet;\nendpackage\n\
             module m(x, y);\n  import p::*;\n  input rnet x;\n  output rnet y;\n  \
             assign y = 2.0 * x;\nendmodule\n",
        )],
    )
    .unwrap();
    let limits = rspice_veriloga::VirtualCompileLimits::default();
    let prepared = compiler()
        .prepare_virtual_runtime_source(&bundle, limits)
        .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(prepared.module_names().collect::<Vec<_>>(), ["m"]);
    compiler()
        .compile_virtual_runtime(&bundle, "m", limits)
        .unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn traditional_ams_math_does_not_claim_systemverilog_routine_names() {
    let files = Sources::new();
    files.write("m.sv", "module m; real y; initial y=sqrt(25.0); endmodule");
    let refusal = files.refusal(&["m.sv"], "m");
    assert!(refusal.message.contains("sqrt"), "{refusal:?}");
    files.write("m.sv", "module m; real y; initial y=$sqrt(25.0); endmodule");
    files.compiles(&["m.sv"], "m");
    files.write("m.sv", "module m; function integer abs(input integer i); abs=i; endfunction integer y; initial y=abs(-1); endmodule");
    files.compiles(&["m.sv"], "m");
}

#[test]
fn real_data_on_a_builtin_systemverilog_wire_requires_a_nettype() {
    let files = Sources::new();
    for source in [
        "module m;\nwire real r; endmodule",
        "module m(\ninput wire real r); endmodule",
        "module m(\noutput wire real r); endmodule",
        "module m(r);\ninout tri real r; endmodule",
    ] {
        files.write("m.sv", source);
        let refusal = files.refusal(&["m.sv"], "m");
        assert_eq!(refusal.line, Some(2), "{refusal:?}");
        assert_eq!(refusal.code, "VA-PARSE-EXPECTED", "{refusal:?}");
        assert!(refusal.message.contains("nettype"), "{refusal:?}");
        assert!(refusal.message.contains("built-in net"), "{refusal:?}");
    }
    files.write(
        "m.sv",
        "package pk; nettype real rn; endpackage\n\
        module m(input pk::rn src, output pk::rn dst); assign dst=src; endmodule",
    );
    files.compiles(&["m.sv"], "m");
}

#[test]
fn plain_verilog_requires_an_input_port_even_in_a_parameterized_function() {
    let files = Sources::new();
    let compiler = compiler();
    let plain = |source: &str| compiler.prepare_verilog_testbench(source)?.compile(None);
    for declaration in ["", "parameter n=7;"] {
        let source = format!(
            "module m; function integer value; {declaration} value=1; endfunction initial $display(value()); endmodule"
        );
        for path in ["m.sv", "m.vams"] {
            files.write(path, &source);
            files.compiles(&[path], "m");
        }
        plain(
            &source
                .replace("value;", "value; input x;")
                .replace("value()", "value(1)"),
        )
        .unwrap();
        let error = plain(&source).unwrap_err().to_string();
        assert!(
            error.contains("input port") && error.contains("value"),
            "{error}"
        );
    }
    plain("module m; task t; begin end endtask initial t; endmodule").unwrap();
}

#[test]
fn sv_macro_defaults_preserve_nested_text_and_expand_at_the_call() {
    let compiler = compiler();
    let roots = [
        (
            "library.svh".into(),
            r#"
`define CLK old_clk
`define SEQ(q,d,clk=`CLK,rst=reset_n) always @(posedge clk or negedge rst) q <= d;
`define PAIR(a,b) {a,b}
`define ITEMS(a=`PAIR(1,2),b=fn("a,)",{3,4}),c=5) [a|b|c]
`define SKIP(x,y=`IGNORED) x
`define NOTHING
`define OPTIONAL(a=1,b,c=3) [a|b|c]
"#
            .into(),
        ),
        (
            "top.sv".into(),
            r#"`define CLK new_clk
`SEQ(q,d)
`SEQ(r,e, ,clear_n)
`ITEMS()
`ITEMS(,fn(7,8),`NOTHING)
`SKIP(kept)
`OPTIONAL(,)
`OPTIONAL(,v,)
"#
            .into(),
        ),
    ];
    let unit = compiler
        .prepare_testbench_roots(&roots, Verilog2005, None)
        .unwrap();
    let text = unit.source();
    for expected in [
        "always @(posedge new_clk or negedge reset_n) q <= d;",
        "always @(posedge new_clk or negedge clear_n) r <= e;",
        r#"[{1,2}|fn("a,)",{3,4})|5]"#,
        "[{1,2}|fn(7,8)|]",
        "kept",
        "[1||3]",
        "[1|v|3]",
    ] {
        assert!(text.contains(expected), "{expected} missing from {text}");
    }
    assert_eq!(
        unit.origin(text.find("new_clk").unwrap()),
        Some((roots[1].0.as_path(), 2))
    );
}

#[test]
fn sv_macro_default_keeps_its_call_site_and_obeys_the_expansion_limit() {
    let files = Sources::new();
    files.write("defs.svh", "`define ASSIGN(dst, value=?) dst = value;\n");
    files.write(
        "call.sv",
        "module top;\ninteger x;\ninitial `ASSIGN(x)\nendmodule\n",
    );
    let error = files.refusal(&["defs.svh", "call.sv"], "top");
    assert_eq!(
        (file_of(&error), error.line),
        ("call.sv", Some(3)),
        "{error:?}"
    );
    let path = files.write(
        "large.sv",
        &format!("`define F(x={}) x x x\n`F()\n", "a".repeat(500)),
    );
    let prepared = compiler().prepare_unit_runtime_source_with_diagnostics(
        &[path.as_path()],
        SourceProviderLimits {
            max_expanded_bytes: 1024,
            ..SourceProviderLimits::UNBOUNDED
        },
        &NoPipelineControl,
    );
    assert!(matches!(prepared, Err(ProviderCompileError::Source(e)) if e.resource_limit.is_some()));
}

#[test]
fn macro_defaults_need_sv_and_cannot_hide_missing_or_extra_arguments() {
    let compiler = compiler();
    let prepare = |path: &str, body: &str| {
        compiler
            .prepare_testbench_roots(&[(path.into(), body.into())], Verilog2005, None)
            .map(|unit| unit.source().to_owned())
    };
    let definition = "`define F(a=1,b,c=3) [a|b|c]\n";
    assert!(prepare("old.v", definition).is_err());
    assert!(
        prepare(
            "old.v",
            &format!("`begin_keywords \"1800-2017\"\n{definition}`F(,2)\n`end_keywords\n")
        )
        .unwrap()
        .contains("[1|2|3]")
    );
    for call in ["`F", "`F(2)", "`F()", "`F(1,2,3,4)"] {
        assert!(
            prepare("m.sv", &format!("{definition}{call}\n")).is_err(),
            "{call}"
        );
    }
    for invalid in ["x=1,x=2", "x=fn(,1]", "=123", "x=1,,b"] {
        assert!(
            prepare("m.sv", &format!("`define F({invalid}) x\n")).is_err(),
            "{invalid}"
        );
    }
    for path in ["old.v", "m.sv"] {
        assert!(
            prepare(path, "`define G(a,b) [a|b]\n`G(,)\n")
                .unwrap()
                .contains("[|]")
        );
        assert!(prepare(path, "`define G(a,b) [a|b]\n`G(x)\n").is_err());
    }
}

#[test]
fn only_active_macro_defaults_can_cause_recursion() {
    let files = Sources::new();
    let path = files.write("loop.sv", "`define F(x=`F()) x x\n`F()\n");
    let error = compiler().prepare_unit_runtime_source_with_diagnostics(
        &[path.as_path()],
        SourceProviderLimits {
            max_expanded_bytes: 256,
            ..SourceProviderLimits::UNBOUNDED
        },
        &NoPipelineControl,
    );
    assert!(
        matches!(error, Err(ProviderCompileError::Source(e)) if e.message.contains("recursive macro"))
    );
    let roots = [(
        "safe.sv".into(),
        "\
        `define IGNORE(x) 1\n\
        `define SKIP(x=`SKIP()) `IGNORE(x)\n\
        `define F(x=`F(3)) x x\n\
        `define G `SKIP() `F()\n\
        `G\n"
            .into(),
    )];
    let compiler = compiler();
    let unit = compiler
        .prepare_testbench_roots(&roots, Verilog2005, None)
        .unwrap();
    assert!(unit.source().contains("1 3 3 3 3"));
}

#[test]
fn rescan_selects_sv_macro_branches_before_expanding_their_text() {
    let compiler = compiler();
    let roots = [
        (
            "defs.svh".into(),
            r#"
`define PICK(value, fallback=7) \
    `ifdef FIRST `MISSING \
    `elsif TAKE `ifndef SKIP value `else fallback `endif \
    `else fallback `endif
`define CALL(x) `PICK(x)
`define ANNOTATE(name) `ifndef OFF /``* attribute `"name`" `UNUSED *``/ `endif
"#
            .into(),
        ),
        (
            "top.sv".into(),
            r#"
`define TAKE
`ANNOTATE(mark) first = `CALL(42);
`define SKIP
second = `PICK(`NO_SUCH_MACRO,3);
`undef TAKE
`define OFF
`ANNOTATE(mark) third = `CALL(`NO_SUCH_MACRO);
fourth = "`ifdef NO // unmodified `endif";
"#
            .into(),
        ),
    ];
    let unit = compiler
        .prepare_testbench_roots(&roots, Verilog2005, None)
        .unwrap();
    let text = unit.source();
    let compact = text.split_whitespace().collect::<String>();
    for expected in ["first=42;", "second=3;", "third=7;"] {
        assert!(compact.contains(expected), "{expected} missing from {text}");
    }
    assert!(
        !text.contains("attribute") && !text.contains("MISSING"),
        "{text}"
    );
    assert!(
        text.contains(r#""`ifdef NO // unmodified `endif""#),
        "{text}"
    );
    assert_eq!(
        unit.origin(text.find("42").unwrap()),
        Some((roots[1].0.as_path(), 3))
    );
}

#[test]
fn generated_directives_use_the_invoking_file_and_its_active_guards() {
    let files = Sources::new();
    files.write(
        "defs.svh",
        "\
        `define OPEN `ifndef BLOCK\n\
        `define SET(v) `define VALUE v\n\
        `define LOAD(file) `include file\n\
        `define CLEAR `undef VALUE\n",
    );
    files.write(
        "loaded.svh",
        "\
        `ifndef ALREADY\n`define ALREADY\n`SET(8)\n\
        `else\n`MUST_NOT_RUN\n`endif\n",
    );
    files.write(
        "main.sv",
        "\
        `include \"defs.svh\"\n\
        `OPEN\n`LOAD(\"loaded.svh\")\n`endif\n\
        `define BLOCK\n`OPEN\n`LOAD(\"absent.svh\")\n`else\n\
        module top; initial $display(`VALUE); endmodule\n\
        `endif\n`CLEAR\n`ifdef VALUE\n`MUST_NOT_RUN\n`endif\n",
    );
    let prepared = files.unit(&["main.sv"]).unwrap();
    assert!(prepared.preprocessed_source().contains("$display(8)"));
    files.compiles(&["main.sv"], "top");

    // A directive introduced this way uses the same include-depth budget.
    let root = files.write(
        "limited.sv",
        "`define LOAD `include \"loaded.svh\"\n`LOAD\n",
    );
    let error = compiler().prepare_unit_runtime_source_with_diagnostics(
        &[root.as_path()],
        SourceProviderLimits {
            max_include_depth: 0,
            ..SourceProviderLimits::UNBOUNDED
        },
        &NoPipelineControl,
    );
    assert!(matches!(error, Err(ProviderCompileError::Source(e)) if e.resource_limit.is_some()));
}

#[test]
fn sv_generated_directive_errors_and_recursion_stay_at_the_invocation() {
    let files = Sources::new();
    for (body, message) in [
        ("`else", "without matching"),
        ("`ifdef A", "Unclosed conditional"),
        ("`ifdef A `else `else `endif", "after `else"),
        ("`ifdef A `else `elsif X `endif", "after `else"),
        ("`ifdef", "requires a macro name"),
        ("`ifndef X `BAD `endif", "undefined macro"),
        ("`ifndef X `SELF `SELF `endif", "recursive macro"),
        ("/``* unclosed", "Unterminated block comment"),
    ] {
        files.write("defs.svh", &format!("`define SELF {body}\n"));
        files.write("call.sv", "\n\n`SELF\n");
        let error = files.preprocessor_refusal(&["defs.svh", "call.sv"]);
        assert_eq!(error.line, 3, "{body}: {error}");
        assert!(error.file.unwrap().ends_with("call.sv"));
        assert!(error.message.contains(message), "{body}: {}", error.message);
    }
    let old = "`define F `ifndef X 1 `endif\n`F\n";
    assert!(compiler().prepare_verilog_testbench(old).is_err());
}

#[test]
fn generated_conditionals_preserve_actual_locations_with_comments_and_multiline_calls() {
    let files = Sources::new();
    files.write("defs.svh", "`define ASSIGN(x) `ifndef OFF y = x; `endif\n");
    files.write(
        "main.sv",
        "module top;\r\ninteger y;\r\n\
        initial /* here */ `ifndef NO `ASSIGN(\r\n  ?)\r\n`endif\r\nendmodule\r\n",
    );
    let error = files.refusal(&["defs.svh", "main.sv"], "top");
    assert_eq!(
        (file_of(&error), error.line),
        ("main.sv", Some(4)),
        "{error:?}"
    );
    files.write(
        "main.sv",
        "`define CALL(x) `ASSIGN(x)\n`CALL(\n  `UNKNOWN)\n",
    );
    let error = files.preprocessor_refusal(&["defs.svh", "main.sv"]);
    assert_eq!((error.line, error.column), (3, Some(3)), "{error}");
}

#[test]
fn a_macro_can_guard_the_remainder_of_its_callers_line() {
    let files = Sources::new();
    files.write(
        "main.sv",
        "\
        `define CHECK(name) `ifdef name\n\
        `define TWO(a,b) a + b\n\
        `CHECK(MISSING) `UNKNOWN `else module top; `endif\n\
        `CHECK(MISSING) `TWO(1)\n\
        `else initial $display(1); `endif\n\
        `define PRESENT\n\
        `CHECK(PRESENT) endmodule `else `UNKNOWN `endif\n",
    );
    files.compiles(&["main.sv"], "top");
}
