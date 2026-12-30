//! `$simprobe` reads a device that runs on a built-in Verilog-A module like
//! any other.

use rspice_core::{Engine, Netlist};

/// 1 V across 1k, once as a resistor whose model card names the module and
/// once as an instance of the module itself.
#[test]
fn a_probe_reads_a_built_in_module() {
    let directory =
        std::env::temp_dir().join(format!("rspice_simprobe_built_in_{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("m.va"),
        "`include \"disciplines.vams\"\n\
         module watch(card, instance, absent);\n\
         output card, instance, absent; electrical card, instance, absent;\n\
         analog begin\n\
         V(card) <+ 1k * $simprobe(\"r1\", \"i\");\n\
         V(instance) <+ 1k * $simprobe(\"x2\", \"in2\");\n\
         V(absent) <+ $simprobe(\"x2\", \"wrong\", -7.0);\n\
         end\nendmodule\n",
    )
    .unwrap();
    let path = directory.join("deck.cir");
    std::fs::write(
        &path,
        "* probe\n.hdl \"m.va\"\nv1 a 0 1\nr1 a 0 rmod 1k\nx2 a 0 r2_cmc r=1k\n\
         x1 card instance absent watch\n.model rmod r2_cmc\n.end\n",
    )
    .unwrap();
    let netlist = Netlist::parse_file(&path).unwrap();
    let result = Engine::default().run_dc_op(&netlist).unwrap();
    for (node, expected) in [("card", 1.0), ("instance", -1.0), ("absent", -7.0)] {
        let found = result.try_voltage_named(node).unwrap();
        assert!((found / expected - 1.0).abs() < 1e-5, "{node}: {found}");
    }
    let _ = std::fs::remove_dir_all(&directory);
}
