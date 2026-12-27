//! A project root is an occurrence, even if the file was already included.
use super::*;
use rspice_veriloga::{NoPipelineControl, PipelineControl, ast::SourceLanguage::*};
use std::sync::atomic::{AtomicUsize, Ordering};

fn compiler() -> VerilogACompiler {
    VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
}

fn ordered<const N: usize>(bundle: VirtualSourceBundle, paths: [&str; N]) -> VirtualSourceBundle {
    bundle.with_unit_roots(&paths.map(str::to_owned)).unwrap()
}

#[test]
fn order_and_repeated_roots_participate_in_every_executable_identity() {
    let compiler = compiler();
    let original = VirtualSourceBundle::from_sources("first.sv", [
        ("first.sv", "`include \"flags.sv\"\n`include \"other.sv\"\n"),
        ("flags.sv", "`ifdef SEEN\n`define TWICE\n`endif\n`define SEEN 1\n"),
        ("other.sv", "// nothing\n"),
        ("top.sv", "`ifdef TWICE\nmodule top(output logic [1:0] q);\n`else\nmodule top(output logic q);\n`endif\ninitial q='1; endmodule\n"),
    ]).unwrap();
    let mut runs = Vec::new();
    for (middle, width) in [("other.sv", 1), ("flags.sv", 2), ("other.sv", 1)] {
        let bundle = ordered(original.clone(), ["first.sv", middle, "top.sv"]);
        let prepared = compiler
            .prepare_virtual_runtime_source(&bundle, Default::default())
            .unwrap();
        let closure = compiler
            .virtual_source_closure(&bundle, Default::default())
            .unwrap();
        let run = prepared.compile_runtime("top").unwrap();
        run.validate_integrity().unwrap();
        assert_eq!(run.runtime.canonical_ir.digital.signals[0].width, width);
        assert_eq!(run.dependency_closure, closure.dependency_closure);
        assert_eq!(run.include_graph, closure.include_graph);
        assert_eq!(prepared.unit_files().len(), 3);
        runs.push(run);
    }
    for (i, j, same) in [(0, 1, false), (0, 2, true)] {
        let (a, b) = (&runs[i], &runs[j]);
        assert_eq!(a.dependency_closure, b.dependency_closure);
        assert_eq!(a.include_graph, b.include_graph);
        assert_eq!(a.source_bundle_identity == b.source_bundle_identity, same);
        assert_eq!(
            a.dependency_closure_identity == b.dependency_closure_identity,
            same
        );
        assert_eq!(
            a.compiler_contract_identity == b.compiler_contract_identity,
            same
        );
        assert_eq!(
            a.runtime_contract_identity == b.runtime_contract_identity,
            same
        );
    }
    let mut wrong = runs.remove(0);
    wrong.dependency_closure_identity = runs[0].dependency_closure_identity.clone();
    assert!(wrong.validate_integrity().is_err());
}

#[test]
fn explicit_modes_and_included_declaration_owners_match_editor_and_runtime() {
    let compiler = compiler();
    let limits = VirtualCompileLimits::default();
    let header = "`line 71 \"emitted/wrong.sv\" 0\nmodule top(output logic [3:0] y); initial y=`VALUE; endmodule\n";
    let bundle = ordered(
        VirtualSourceBundle::from_sources(
            "helpers/before.v",
            [
                (
                    "helpers/before.v",
                    "module helper; reg logic; endmodule\n`define VALUE 4'hb\n",
                ),
                ("rtl/top.v", "`include \"header.vh\"\n"),
                ("rtl/header.vh", header),
                ("helpers/header.vh", "module wrong; endmodule\n"),
                ("late/last.sv", "module plain; reg always_ff; endmodule\n"),
            ],
        )
        .unwrap(),
        ["helpers/before.v", "rtl/top.v", "late/last.sv"],
    )
    .with_root_languages(&[Some(Verilog2005), Some(SystemVerilog), Some(Verilog2005)])
    .unwrap();
    let (mapped, closure) = compiler
        .preprocess_virtual_source_mapped(&bundle, limits)
        .unwrap();
    assert_eq!(
        mapped.physical_path(mapped.source().find("module top").unwrap()),
        Some("rtl/header.vh")
    );
    assert!(!mapped.source().contains("module wrong"));
    let prepared = compiler
        .prepare_virtual_runtime_source(&bundle, limits)
        .unwrap();
    assert_eq!(
        prepared.module_origin("helper"),
        Some(("helpers/before.v", Verilog2005))
    );
    assert_eq!(
        prepared.module_origin("top"),
        Some(("rtl/header.vh", SystemVerilog))
    );
    assert_eq!(
        prepared.module_origin("plain"),
        Some(("late/last.sv", Verilog2005))
    );
    assert_eq!(prepared.module_origin("wrong"), None);
    assert_eq!(closure.dependency_closure, prepared.dependency_closure());
    let run = prepared.compile_runtime("top").unwrap();
    run.validate_integrity().unwrap();
    let origin = run.runtime.canonical_ir.digital.processes[0]
        .origin
        .as_ref()
        .unwrap();
    assert_eq!(
        (origin.file.as_str(), origin.line),
        ("emitted/wrong.sv", 71)
    );
    let reading = compiler
        .read_virtual_source(&bundle, limits, &NoPipelineControl)
        .unwrap();
    assert!(reading.stops.is_empty(), "{:?}", reading.stops);
    for (name, path) in [
        ("top", "rtl/header.vh"),
        ("helper", "helpers/before.v"),
        ("plain", "late/last.sv"),
    ] {
        let owner = reading.modules.iter().find(|m| m.name == name).unwrap();
        assert_eq!(reading.files[owner.place.file as usize].path, path);
        let source = &bundle
            .files()
            .iter()
            .find(|f| f.logical_path == path)
            .unwrap()
            .source;
        assert_eq!(&source[owner.place.range()], name);
    }
}

#[test]
fn language_alone_can_change_a_single_root_identity() {
    let compiler = compiler();
    let base = VirtualSourceBundle::from_sources(
        "top.v",
        [("top.v", "module top; reg a; initial a=1; endmodule")],
    )
    .unwrap();
    let mut results = vec![];
    for lang in [Verilog2005, SystemVerilog] {
        let bundle = base.clone().with_root_languages(&[Some(lang)]).unwrap();
        let unit = compiler
            .prepare_virtual_runtime_source(&bundle, Default::default())
            .unwrap();
        assert_eq!(unit.module_origin("top"), Some(("top.v", lang)));
        results.push(unit.compile_runtime("top").unwrap());
    }
    assert_eq!(results[0].dependency_closure, results[1].dependency_closure);
    assert_ne!(
        results[0].compiler_contract_identity,
        results[1].compiler_contract_identity
    );
}

#[test]
fn invalid_roots_and_cumulative_unit_limits_stop_before_execution() {
    let compiler = compiler();
    let base = VirtualSourceBundle::from_sources(
        "a.v",
        [
            ("a.v", "// long enough for a forced resource failure\n"),
            ("b.v", "module m; endmodule\n"),
        ],
    )
    .unwrap();
    for bad in [
        vec!["b.v".into()],
        vec!["a.v".into(), "missing.sv".into()],
        vec!["a.v".into(), "../b.v".into()],
    ] {
        assert!(base.clone().with_unit_roots(&bad).is_err());
    }
    let bundle = ordered(base, ["a.v", "a.v", "b.v"]);
    assert!(
        bundle
            .clone()
            .with_root_languages(&[Some(SystemVerilog)])
            .is_err()
    );
    let count = VirtualCompileLimits {
        max_files: 2,
        ..Default::default()
    };
    assert!(compiler.preprocess_virtual_source(&bundle, count).is_err());
    assert!(
        compiler
            .prepare_virtual_runtime_source(&bundle, count)
            .is_err()
    );
    let bytes = VirtualCompileLimits {
        max_expanded_bytes: 18,
        ..Default::default()
    };
    let nonempty = ordered(
        VirtualSourceBundle::from_sources("f.v", [("f.v", "wire test;\n")]).unwrap(),
        ["f.v", "f.v"],
    );
    assert!(
        compiler
            .preprocess_virtual_source(&nonempty, bytes)
            .is_err()
    );
    assert!(
        compiler
            .prepare_virtual_unit_runtime_source(&bundle, &["a.v", "b.v"], Default::default())
            .is_err()
    );
    struct Cancel(AtomicUsize);
    impl PipelineControl for Cancel {
        fn is_cancelled(&self) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed) >= 3
        }
    }
    let cancel = Cancel(AtomicUsize::new(0));
    let error = compiler
        .prepare_virtual_runtime_source_with_control(&bundle, Default::default(), &cancel)
        .unwrap_err();
    assert!(format!("{error:?}").to_ascii_lowercase().contains("cancel"));
}

#[test]
fn empty_occurrences_do_not_shift_module_ownership_or_copy_source_bytes() {
    let base = VirtualSourceBundle::from_sources(
        "A.sv",
        [
            ("a.sv", "module a; endmodule\n"),
            ("empty.sv", ""),
            ("b.sv", "module b; endmodule\n"),
        ],
    )
    .unwrap();
    let unit = ordered(
        base.clone(),
        ["a.sv", "empty.sv", "empty.sv", "b.sv", "empty.sv"],
    );
    assert!(std::ptr::eq(base.files(), unit.files()));
    let prepared = compiler()
        .prepare_virtual_runtime_source(&unit, Default::default())
        .unwrap();
    let modules: Vec<Vec<_>> = prepared
        .unit_files()
        .iter()
        .map(|file| file.modules.iter().map(|name| name.as_str()).collect())
        .collect();
    assert_eq!(modules, [vec!["a"], vec![], vec![], vec!["b"], vec![]]);
    prepared
        .compile_runtime("b")
        .unwrap()
        .validate_integrity()
        .unwrap();
}
