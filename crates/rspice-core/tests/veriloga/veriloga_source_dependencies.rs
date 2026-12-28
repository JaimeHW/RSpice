use super::veriloga_source_fixture as fixture;

use fixture::Fixture;
use rspice_core::abort_signal::{AbortSignal, NoAbort};
use rspice_core::{Engine, Netlist, ResourceKind, SimulationConfig, SimulationError};

#[test]
fn discovery_tracks_active_nested_sources_without_compiling_a_module() {
    let tree = Fixture::new("dependency_discovery");
    let root = tree.write("model.va", "`include \"disciplines.vams\"\n`define ACTIVE\n`include \"header.vh\"\nThis is not a valid module.\n");
    let header = tree.write(
        "header.vh",
        "`ifdef ACTIVE\n`include \"empty.vh\"\n`else\n`include \"does-not-exist.vh\"\n`endif\n",
    );
    let empty = tree.write("empty.vh", "");
    let deck = tree.write(
        "deck.cir",
        "sources\n.va model.va FIRST module=first\n.va model.va SECOND module=second\n.end\n",
    );
    let netlist = Netlist::parse_file(&deck).unwrap();
    let actual = Engine::default()
        .veriloga_source_dependencies_with_abort(&netlist, &NoAbort)
        .unwrap();
    let mut expected = vec![
        root.canonicalize().unwrap(),
        header.canonicalize().unwrap(),
        empty.canonicalize().unwrap(),
    ];
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
fn ordered_discovery_shares_directives_only_with_the_same_unit() {
    let tree = Fixture::new("ordered_dependencies");
    let defs = tree.write("defs.sv", "`define SHARED\n`define COUNT 2\n");
    let other = tree.write(
        "other.sv",
        "`ifdef SHARED\n`include \"absent.svh\"\n`endif\n`ifdef OWN\n`include \"private.svh\"\n`endif\n",
    );
    let private = tree.write("private.svh", "`define LOCAL\n");
    let top = tree.write(
        "top.sv",
        "`ifdef LOCAL\n`include \"absent.svh\"\n`endif\n`ifdef SHARED\n`include \"active.svh\"\n`endif\n",
    );
    let header = tree.write("active.svh", "localparam int n = `COUNT;\n");
    let deck = tree.write(
        "deck.cir",
        "sources\n.hdl defs.sv\n.hdl other.sv define=OWN\n.hdl top.sv\n.end\n",
    );
    let netlist = Netlist::parse_file(&deck).unwrap();
    let actual = Engine::default()
        .veriloga_source_dependencies_with_abort(&netlist, &NoAbort)
        .unwrap();
    let mut expected = [defs, other, private, top, header].map(|p| p.canonicalize().unwrap());
    expected.sort();
    assert_eq!(actual, expected);

    // Each source fits individually, but the pair of shared roots does not.
    let mut config = SimulationConfig::default();
    config.resource_limits.max_dependency_source_bytes = 115;
    assert!(matches!(
        Engine::new(config).veriloga_source_dependencies_with_abort(&netlist, &NoAbort),
        Err(SimulationError::ResourceLimit(error))
            if error.resource == ResourceKind::DependencySourceBytes
    ));
}

#[test]
fn discovery_protects_nested_library_maps_and_the_sources_they_add() {
    let tree = Fixture::new("mapped_dependencies");
    let root = tree.write("top.sv", "`define LIVE\n");
    let map = tree.write("lib.map", "include maps/more.map;\n");
    let included = tree.write("maps/more.map", "library lib ../device.sv;\n");
    let device = tree.write("device.sv", "`ifdef LIVE\n`include \"model.svh\"\n`endif\n");
    let header = tree.write("model.svh", "// active\n");
    let deck = tree.write("deck.cir", "sources\n.hdl top.sv\n.end\n");
    let netlist = Netlist::parse_file(&deck).unwrap();
    let mut config = SimulationConfig::default();
    config.hdl.library_map = Some("lib.map".into());
    let actual = Engine::new(config)
        .veriloga_source_dependencies_with_abort(&netlist, &NoAbort)
        .unwrap();
    let mut expected = [root, map, included, device, header].map(|p| p.canonicalize().unwrap());
    expected.sort();
    assert_eq!(actual, expected);

    let deck = tree.write(
        "mapped.cir",
        "sources\n.options hdl_libmap=\"lib.map\"\n.hdl top.sv\n.end\n",
    );
    let netlist = Netlist::parse_file(&deck).unwrap();
    let from_deck = Engine::default()
        .veriloga_source_dependencies_with_abort(&netlist, &NoAbort)
        .unwrap();
    assert_eq!(from_deck, expected);
}

#[test]
fn compiler_dependency_discovery_honors_macro_options_and_include_paths() {
    use rspice_veriloga::{CompilerOptions, FileSystemSourceProvider, VerilogACompiler};
    let tree = Fixture::new("configured_dependency_discovery");
    let root = tree.write(
        "model.va",
        "`ifdef CHOSEN\n`include \"selected.vh\"\n`else\n`include \"absent.vh\"\n`endif\n",
    );
    let header = tree.write("headers/selected.vh", "");
    let compiler = VerilogACompiler::new(CompilerOptions {
        include_paths: vec![tree.root().join("headers")],
        defines: vec![("CHOSEN".into(), None)],
        ..CompilerOptions::default()
    });
    let actual = compiler
        .provider_source_dependencies(&FileSystemSourceProvider, &root)
        .unwrap();
    let mut expected = vec![root.canonicalize().unwrap(), header.canonicalize().unwrap()];
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
fn dependency_discovery_preserves_cancellation_and_typed_resource_limits() {
    struct Cancel;
    impl AbortSignal for Cancel {
        fn is_aborted(&self) -> bool {
            true
        }
    }
    let tree = Fixture::new("bounded_dependency_discovery");
    tree.write("model.va", "`include \"large.vh\"\n");
    tree.write("large.vh", &" ".repeat(1024));
    let deck = tree.write("deck.cir", "sources\n.va model.va\n.end\n");
    let netlist = Netlist::parse_file(&deck).unwrap();
    assert!(matches!(
        Engine::default().veriloga_source_dependencies_with_abort(&netlist, &Cancel),
        Err(SimulationError::Aborted)
    ));
    struct CancelDuringRead(std::sync::atomic::AtomicUsize);
    impl AbortSignal for CancelDuringRead {
        fn is_aborted(&self) -> bool {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 7
        }
    }
    let cancel_during_read = CancelDuringRead(std::sync::atomic::AtomicUsize::new(0));
    assert!(matches!(
        Engine::default().veriloga_source_dependencies_with_abort(&netlist, &cancel_during_read),
        Err(SimulationError::Aborted)
    ));
    let mut config = SimulationConfig::default();
    config.resource_limits.max_dependency_source_bytes = 128;
    assert!(
        matches!(Engine::new(config).veriloga_source_dependencies_with_abort(&netlist, &NoAbort), Err(SimulationError::ResourceLimit(error)) if error.resource == ResourceKind::DependencySourceBytes)
    );
    for (depth, expanded, expected) in [
        (1, 4096, ResourceKind::IncludeDepth),
        (8, 32, ResourceKind::ExpandedSourceBytes),
    ] {
        let mut config = SimulationConfig::default();
        config.resource_limits.max_include_depth = depth;
        config.resource_limits.max_expanded_source_bytes = expanded;
        assert!(
            matches!(Engine::new(config).veriloga_source_dependencies_with_abort(&netlist, &NoAbort), Err(SimulationError::ResourceLimit(error)) if error.resource == expected)
        );
    }
}

#[test]
fn virtual_models_have_no_filesystem_dependency() {
    let netlist = Netlist::parse("virtual\n.va __rspice_project__/model.va\n.end\n").unwrap();
    assert!(
        Engine::default()
            .veriloga_source_dependencies_with_abort(&netlist, &NoAbort)
            .unwrap()
            .is_empty()
    );
}
