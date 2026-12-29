//! `$simprobe` (Verilog-AMS LRM 2.4 section 9.16): a module reads what another
//! instance of the design reports.

#![cfg(feature = "veriloga")]

use rspice_core::config::{HdlOutputCollector, HdlStream};
use rspice_core::{Engine, Netlist};
use std::path::PathBuf;
use std::sync::Arc;

/// A deck and its module file, in a directory of their own.
struct Bench {
    directory: PathBuf,
    netlist: Netlist,
}

impl Bench {
    fn new(name: &str, modules: &str, deck: &str) -> Self {
        let directory =
            std::env::temp_dir().join(format!("rspice_va_simprobe_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("m.va"),
            format!("`include \"disciplines.vams\"\n{modules}"),
        )
        .unwrap();
        let path = directory.join("deck.cir");
        std::fs::write(&path, format!("* probe\n.hdl \"m.va\"\n{deck}.end\n")).unwrap();
        let netlist = Netlist::parse_file(&path).unwrap();
        Self { directory, netlist }
    }

    /// Run `run`, and return what the modules printed, line by line.
    fn printed<T>(
        &self,
        run: impl FnOnce(&Engine, &Netlist) -> Result<T, rspice_core::SimulationError>,
    ) -> Result<(T, Vec<String>), String> {
        let collector = Arc::new(HdlOutputCollector::new());
        let mut config = rspice_core::SimulationConfig::default();
        config.hdl.output = Some(collector.clone());
        config.hdl.deck_directory = Some(self.directory.clone());
        let result = run(&Engine::new(config), &self.netlist).map_err(|error| error.to_string())?;
        let lines = collector
            .take()
            .into_iter()
            .filter(|record| record.stream == HdlStream::Stdout)
            .map(|record| record.text.trim_end().to_owned())
            .collect();
        Ok((result, lines))
    }

    fn operating_point(&self) -> Result<Vec<String>, String> {
        self.printed(|engine, netlist| engine.run_dc_op(netlist))
            .map(|(_, lines)| lines)
    }
}

/// The numbers of each printed line.
fn numbers(lines: &[String]) -> Vec<Vec<f64>> {
    lines
        .iter()
        .map(|line| {
            line.split_whitespace()
                .map(|word| word.parse().unwrap_or_else(|_| panic!("{line}")))
                .collect()
        })
        .collect()
}

fn close(found: f64, expected: f64) {
    assert!(
        (found - expected).abs() <= 1e-6 * expected.abs().max(1e-12),
        "{found} is not {expected}"
    );
}

/// A module that prints what each of `calls` returns.
fn reader(name: &str, calls: &[&str]) -> String {
    let format = vec!["%.12g"; calls.len()].join(" ");
    format!(
        "module {name}(p, n); inout p, n; electrical p, n;\nanalog begin\n\
         I(p, n) <+ V(p, n) / 1k;\n$strobe(\"{format}\", {});\nend\nendmodule\n",
        calls.join(", ")
    )
}

/// The value is the operating point's own, whether the instance comes before
/// or after the module that reads it, and the module prints it once.
#[test]
fn an_operating_point_reads_devices_and_modules_at_that_point() {
    // 1 V across 2k is 0.5 mA and 0.5 mW. Three copies of 1k take 3 mA more
    // from the source. The other module's variable is 2 * V(a), and its port
    // takes V(a) / 4k.
    let modules = reader(
        "watch",
        &[
            "$simprobe(\"r1\", \"i\")",
            "$simprobe(\"r1\", \"p\")",
            "$simprobe(\"R1\", \"r\")",
            "$simprobe(\"v1\", \"i\", -7.0)",
            "$simprobe(\"x2\", \"twice\")",
            "$simprobe(\"x2\", \"p\")",
            "$simprobe(\"x2\", \"i\")",
            "$simprobe(\"r9\", \"i\", -7.0)",
            "$simprobe(\"r1\", \"gm\", -8.0)",
        ],
    ) + "module other(p, n); inout p, n; electrical p, n; real twice;\n\
         analog begin twice = 2 * V(p, n); I(p, n) <+ V(p, n) / 4k; end\nendmodule\n";
    for deck in [
        "v1 a 0 1\nr1 a 0 2k\nx1 a 0 watch m=3\nx2 a 0 other\n",
        "x1 a 0 watch m=3\nx2 a 0 other\nr1 a 0 2k\nv1 a 0 1\n",
    ] {
        let lines = Bench::new("point", &modules, deck)
            .operating_point()
            .unwrap();
        let [values] = &numbers(&lines)[..] else {
            panic!("{lines:?}");
        };
        let source = -(0.5e-3 + 3e-3 + 0.25e-3);
        for (found, expected) in values.iter().zip([
            0.5e-3, 0.5e-3, 2e3, source, 2.0, 0.25e-3, 0.25e-3, -7.0, -8.0,
        ]) {
            close(*found, expected);
        }
        assert_eq!(values.len(), 9);
    }
}
