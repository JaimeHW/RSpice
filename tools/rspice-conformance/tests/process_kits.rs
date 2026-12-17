//! Three foundry process kits, run as their own ngspice decks are written.
//!
//! Each kit's transistors are instantiated the way the kit's documentation
//! instantiates them, with `X` lines naming the kit's own subcircuits, in an
//! inverter swept from rail to rail. The output over every corner section
//! is held to ngspice 46's on the same deck, and the switching threshold over
//! every Monte Carlo section to the spread ngspice draws. IHP SG13G2's
//! transistors are its own Verilog-A PSP 103, compiled from the kit's source
//! by RSpice with no OSDI step, and its resistors its own r3_cmc.
//!
//! GF180MCU is vendored in the repository (`tests/gf180mcu`). SKY130 and IHP
//! SG13G2 are Apache-2.0 kits too large to vendor: on first use the test
//! fetches each, pinned to one release, into `process-kits` in the target
//! directory (or `RSPICE_PROCESS_KITS_DIR`), and reads it from there after.
//! A kit that cannot be fetched (no network, no curl, tar or git) is skipped
//! and the test says which and why. RSPICE_PROCESS_KITS_REQUIRED=1 in the
//! dedicated job makes either a missing input or a disabled compiler fatal.
//!
//! The stored references (`tests/process-kits/`) are ngspice 46 with
//! `RELTOL=1e-6 VNTOL=1e-9 ABSTOL=1e-15`: at its default tolerances
//! ngspice's DC sweep accepts points millivolts from the solution its own
//! operating point finds at the same input. With
//! `RSPICE_NGSPICE_EXE` set, live ngspice runs the same decks as well, and
//! IHP's through the PSP 103 and r3_cmc OSDI files ngspice ships.

#![cfg(not(target_arch = "wasm32"))]

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The largest difference allowed between an inverter's output in RSpice
/// and in ngspice at any input, volts. The two evaluators of the kits' cards
/// differ by at most a few tenths of a millivolt (GF180's fs corner, the
/// worst, by 0.28 mV); a binning, corner or parameter defect moves the curve
/// by tens of millivolts.
const OUTPUT_TOLERANCE: f64 = 1e-3;

/// Trials drawn for each Monte Carlo section.
const TRIALS: u64 = 16;

/// The volare release of the SKY130 kit, as open_pdks builds it: the
/// ngspice library with its `mc` and `tt_mm` sections, and the device cards.
const SKY130_RELEASE: &str = "sky130-fa87f8f4bbcc7255b6f0c0fb506960f531ae2392";

/// The IHP-Open-PDK commit the IHP SG13G2 references were taken at.
const IHP_COMMIT: &str = "e73adb4045731ddec21634146d536380057f6a26";

#[derive(Clone, Copy)]
enum KitName {
    Gf180,
    Sky130,
    Ihp,
}

struct Kit {
    name: KitName,
    root: PathBuf,
}

impl Kit {
    fn label(&self) -> &'static str {
        match self.name {
            KitName::Gf180 => "gf180mcu",
            KitName::Sky130 => "sky130",
            KitName::Ihp => "ihp-sg13g2",
        }
    }

    fn supply(&self) -> f64 {
        match self.name {
            KitName::Gf180 => 3.3,
            KitName::Sky130 => 1.8,
            KitName::Ihp => 1.2,
        }
    }

    /// The inverter, reading `section` of the kit's corner library.
    /// `simulator` says whose Verilog-A route IHP takes: RSpice compiles the
    /// kit's own source, ngspice loads its OSDI build.
    fn inverter(&self, section: &str, simulator: Simulator) -> String {
        let root = slashed(&self.root);
        let vdd = self.supply();
        match self.name {
            KitName::Gf180 => {
                let switch = u8::from(section == "statistical");
                format!(
                    "GF180MCU inverter, {section}\n\
                     .param sw_stat_global={switch} sw_stat_mismatch={switch} mc_skew=3 \
                     res_mc_skew=3 cap_mc_skew=3 fnoicor=0\n\
                     .lib \"{root}/sm141064.ngspice\" {section}\n\
                     vdd vdd 0 {vdd}\nvin in 0 0\n\
                     xp out in vdd vdd pmos_3p3 w=2u l=0.28u\n\
                     xn out in 0 0 nmos_3p3 w=1u l=0.28u\n"
                )
            }
            KitName::Sky130 => format!(
                "SKY130 inverter, {section}\n\
                 .lib \"{root}/libs.tech/ngspice/sky130.lib.spice\" {section}\n\
                 vdd vdd 0 {vdd}\nvin in 0 0\n\
                 xp out in vdd vdd sky130_fd_pr__pfet_01v8 w=2 l=0.15 nf=1\n\
                 xn out in 0 0 sky130_fd_pr__nfet_01v8 w=1 l=0.15 nf=1\n"
            ),
            KitName::Ihp => {
                let source = match simulator {
                    Simulator::Rspice => {
                        format!(".hdl \"{root}/libs.tech/verilog-a/psp103/psp103.va\"\n")
                    }
                    Simulator::Ngspice => String::new(),
                };
                format!(
                    "IHP SG13G2 inverter, {section}\n{source}\
                     .lib \"{root}/libs.tech/ngspice/models/cornerMOSlv.lib\" {section}\n\
                     vdd vdd 0 {vdd}\nvin in 0 0\n\
                     xp out in vdd vdd sg13_lv_pmos w=2u l=0.13u ng=1\n\
                     xn out in 0 0 sg13_lv_nmos w=1u l=0.13u ng=1\n"
                )
            }
        }
    }

    fn corners(&self) -> &'static [&'static str] {
        match self.name {
            KitName::Gf180 => &["typical", "ff", "ss", "sf", "fs"],
            KitName::Sky130 => &["tt", "ff", "ss", "sf", "fs"],
            KitName::Ihp => &["mos_tt", "mos_ff", "mos_ss", "mos_sf", "mos_fs"],
        }
    }

    fn monte_carlo_sections(&self) -> &'static [&'static str] {
        match self.name {
            KitName::Gf180 => &["statistical"],
            KitName::Sky130 => &["mc", "tt_mm"],
            KitName::Ihp => &["mos_tt_stat"],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Simulator {
    Rspice,
    Ngspice,
}

#[test]
fn gf180mcu_runs_over_its_corners_and_monte_carlo_as_ngspice_does() {
    let kit = Kit {
        name: KitName::Gf180,
        root: workspace().join("tests/gf180mcu/models"),
    };
    check_kit(&kit);
}

// Acquire both pinned kits before running a strict comparison. The local
// path retains the ability to run just one kit without fetching the other.
fn required_kits() -> Option<&'static (PathBuf, PathBuf)> {
    static KITS: std::sync::OnceLock<(PathBuf, PathBuf)> = std::sync::OnceLock::new();
    if std::env::var("RSPICE_PROCESS_KITS_REQUIRED").as_deref() != Ok("1") {
        return None;
    }
    Some(KITS.get_or_init(|| {
        assert!(compiles_verilog_a(), "IHP requires verilog-digital");
        let sky = fetched_sky130().expect("pinned SKY130 kit");
        let ihp = fetched_ihp().expect("pinned IHP kit");
        for path in [
            sky.join("libs.tech/ngspice/sky130.lib.spice"),
            ihp.join("libs.tech/ngspice/models/cornerMOSlv.lib"),
            ihp.join("libs.tech/ngspice/models/cornerRES.lib"),
            ihp.join("libs.tech/verilog-a/psp103/psp103.va"),
            ihp.join("libs.tech/verilog-a/r3_cmc/r3_cmc.va"),
        ] {
            assert!(
                path.is_file(),
                "missing required kit input {}",
                path.display()
            );
        }
        eprintln!("process kits: {SKY130_RELEASE} IHP {IHP_COMMIT}");
        (sky, ihp)
    }))
}

fn ihp_root() -> Result<PathBuf, String> {
    if let Some((_, ihp)) = required_kits() {
        return Ok(ihp.clone());
    }
    if !compiles_verilog_a() {
        return Err("missing Verilog-A compiler (feature verilog-digital)".into());
    }
    fetched_ihp()
}

#[test]
fn sky130_runs_over_its_corners_and_monte_carlo_as_ngspice_does() {
    let root = match required_kits().map_or_else(fetched_sky130, |(sky, _)| Ok(sky.clone())) {
        Ok(root) => root,
        Err(why) => {
            println!("SKY130 skipped: {why}");
            return;
        }
    };
    let kit = Kit {
        name: KitName::Sky130,
        root,
    };
    check_kit(&kit);
}

#[test]
fn ihp_sg13g2_runs_its_own_verilog_a_over_its_corners_and_monte_carlo_as_ngspice_does() {
    let root = match ihp_root() {
        Ok(root) => root,
        Err(why) => {
            println!("IHP SG13G2 skipped: {why}");
            return;
        }
    };
    let kit = Kit {
        name: KitName::Ihp,
        root,
    };
    check_kit(&kit);
}

/// IHP SG13G2's three resistors, each the kit's own r3_cmc Verilog-A inside
/// its subcircuit, swept to 3 V over the kit's typical, best and worst
/// sheet-resistance sections.
#[test]
fn ihp_sg13g2_resistors_run_its_own_r3_cmc_as_ngspice_does() {
    let root = match ihp_root() {
        Ok(root) => root,
        Err(why) => {
            println!("IHP SG13G2 skipped: {why}");
            return;
        }
    };
    let reference = Table::read(&references().join("ihp-sg13g2-resistors.tsv"));
    let mut failures = Vec::new();
    for section in ["res_typ", "res_bcs", "res_wcs"] {
        let deck = ihp_resistors(&root, section, Simulator::Rspice);
        let swept = sweep(
            &deck,
            "v1",
            0.0,
            3.0,
            0.5,
            &["vh", "vp", "vs"],
            Quantity::Current,
        );
        for (index, resistor) in ["rhigh", "rppd", "rsil"].iter().enumerate() {
            let expected = reference.column(&format!("{section} {resistor}"));
            let actual: Vec<f64> = swept.iter().map(|point| point[index]).collect();
            let worst = worst_relative(&expected, &actual);
            println!(
                "ihp-sg13g2 {section} {resistor}: worst {:.2e} of the current",
                worst
            );
            if worst > 1e-4 {
                failures.push(format!(
                    "{section} {resistor}: worst {worst:.2e} of ngspice's current; \
                     ngspice {expected:?}, RSpice {actual:?}"
                ));
            }
        }
        if let Some(ngspice) = live_ngspice()
            && let Some(osdi) = ngspice_osdi(&ngspice, "r3_cmc")
        {
            let deck = ihp_resistors(&root, section, Simulator::Ngspice);
            let live = ngspice_sweep(
                &ngspice,
                &format!("pre_osdi {}\n", slashed(&osdi)),
                &deck,
                "v1 0 3 0.5",
                "i(vh) i(vp) i(vs)",
            );
            for (index, resistor) in ["rhigh", "rppd", "rsil"].iter().enumerate() {
                let expected: Vec<f64> = live.iter().map(|row| row[index].abs()).collect();
                let actual: Vec<f64> = swept.iter().map(|point| point[index]).collect();
                let worst = worst_relative(&expected, &actual);
                if worst > 1e-4 {
                    failures.push(format!(
                        "{section} {resistor} against live ngspice: worst {worst:.2e}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Whether this build compiles a deck's own Verilog-A, which IHP's devices
/// need: the `verilog-digital` feature links the compiler.
fn compiles_verilog_a() -> bool {
    cfg!(feature = "verilog-digital")
}

fn ihp_resistors(root: &Path, section: &str, simulator: Simulator) -> String {
    let root = slashed(root);
    let source = match simulator {
        Simulator::Rspice => format!(".hdl \"{root}/libs.tech/verilog-a/r3_cmc/r3_cmc.va\"\n"),
        Simulator::Ngspice => String::new(),
    };
    format!(
        "IHP SG13G2 resistors, {section}\n{source}\
         .lib \"{root}/libs.tech/ngspice/models/cornerRES.lib\" {section}\n\
         v1 a 0 0\nvh a h 0\nvp a p 0\nvs a s 0\n\
         xh h 0 0 rhigh w=0.5e-6 l=5e-6\n\
         xp p 0 0 rppd w=0.5e-6 l=5e-6\n\
         xs s 0 0 rsil w=0.5e-6 l=5e-6\n"
    )
}

fn check_kit(kit: &Kit) {
    let label = kit.label();
    let vdd = kit.supply();
    let step = vdd / 100.0;
    let reference = Table::read(&references().join(format!("{label}.tsv")));
    let live = live_ngspice();
    let mut failures = Vec::new();

    for &corner in kit.corners() {
        let deck = kit.inverter(corner, Simulator::Rspice);
        let output: Vec<f64> = sweep(&deck, "vin", 0.0, vdd, step, &["out"], Quantity::Voltage)
            .into_iter()
            .map(|point| point[0])
            .collect();
        let inputs = reference.column("vin");
        let expected = reference.column(corner);
        let worst = worst_absolute(&expected, &output);
        println!(
            "{label} {corner}: threshold {:.6} V (ngspice {:.6} V), worst output difference {:.4} mV",
            threshold(&inputs, &output, vdd),
            threshold(&inputs, &expected, vdd),
            worst * 1e3
        );
        if worst > OUTPUT_TOLERANCE {
            failures.push(format!(
                "{corner}: the output is {:.3} mV from ngspice's at worst",
                worst * 1e3
            ));
        }
        if let Some(ngspice) = &live {
            match ngspice_preload(kit, ngspice) {
                Some(preload) => {
                    let deck = kit.inverter(corner, Simulator::Ngspice);
                    let rows = ngspice_sweep(
                        ngspice,
                        &preload,
                        &deck,
                        &format!("vin 0 {vdd} {step}"),
                        "v(out)",
                    );
                    let live: Vec<f64> = rows.iter().map(|row| row[0]).collect();
                    let worst = worst_absolute(&live, &output);
                    if worst > OUTPUT_TOLERANCE {
                        failures.push(format!(
                            "{corner}: the output is {:.3} mV from live ngspice's at worst",
                            worst * 1e3
                        ));
                    }
                }
                None => println!(
                    "{label}: live ngspice skipped, it ships no PSP 103 OSDI file beside {}",
                    ngspice.display()
                ),
            }
        }
    }

    let statistics = Table::read(&references().join("monte-carlo.tsv"));
    for &section in kit.monte_carlo_sections() {
        let thresholds: Vec<f64> = (1..=TRIALS)
            .map(|seed| {
                let deck = format!(
                    "{}.options seed={seed}\n",
                    kit.inverter(section, Simulator::Rspice)
                );
                let output: Vec<f64> =
                    sweep(&deck, "vin", 0.0, vdd, step, &["out"], Quantity::Voltage)
                        .into_iter()
                        .map(|point| point[0])
                        .collect();
                let inputs: Vec<f64> = (0..output.len()).map(|i| i as f64 * step).collect();
                threshold(&inputs, &output, vdd)
            })
            .collect();
        let (mean, deviation) = mean_and_deviation(&thresholds);
        let row = statistics.row(&format!("{label} {section}"));
        let (trials, ngspice_mean, ngspice_deviation) = (row[0], row[1], row[2]);
        let standard_error =
            (deviation.powi(2) / TRIALS as f64 + ngspice_deviation.powi(2) / trials).sqrt();
        println!(
            "{label} {section}: threshold over {TRIALS} trials {:.2} mV ± {:.2} mV \
             (ngspice over {trials} trials {:.2} mV ± {:.2} mV)",
            mean * 1e3,
            deviation * 1e3,
            ngspice_mean * 1e3,
            ngspice_deviation * 1e3
        );
        if deviation <= 0.0 {
            failures.push(format!("{section}: every trial gave the same threshold"));
        } else if (mean - ngspice_mean).abs() > 4.0 * standard_error
            || !(0.5..=2.0).contains(&(deviation / ngspice_deviation))
        {
            failures.push(format!(
                "{section}: the threshold spreads {:.2} mV ± {:.2} mV, ngspice's \
                 {:.2} mV ± {:.2} mV; trials {thresholds:?}",
                mean * 1e3,
                deviation * 1e3,
                ngspice_mean * 1e3,
                ngspice_deviation * 1e3
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{label}: {} differences from ngspice\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[derive(Clone, Copy)]
enum Quantity {
    Voltage,
    Current,
}

/// A DC sweep of `source` in RSpice: at each point, the voltage at each of
/// `probes` or the current through each of them as a positive number.
fn sweep(
    deck: &str,
    source: &str,
    start: f64,
    stop: f64,
    step: f64,
    probes: &[&str],
    quantity: Quantity,
) -> Vec<Vec<f64>> {
    let path = std::env::temp_dir().join("rspice-process-kit.cir");
    let netlist = Netlist::parse_with_path(&format!("{deck}.end\n"), &path)
        .unwrap_or_else(|error| panic!("the deck reads: {error}\n{deck}"));
    let swept = Engine::new(SimulationConfig::default())
        .run_dc_sweep(&netlist, source, start, stop, step)
        .unwrap_or_else(|error| panic!("the sweep runs: {error}\n{deck}"));
    swept
        .iter()
        .map(|(_, result)| {
            probes
                .iter()
                .map(|probe| match quantity {
                    Quantity::Voltage => {
                        let node = result
                            .node_index_named(probe)
                            .unwrap_or_else(|| panic!("a node {probe}"));
                        result.voltage(node)
                    }
                    Quantity::Current => result
                        .branch_names
                        .iter()
                        .position(|name| name.eq_ignore_ascii_case(probe))
                        .map(|index| result.branch_currents[index].abs())
                        .unwrap_or_else(|| panic!("a branch {probe}")),
                })
                .collect()
        })
        .collect()
}

/// The input at which the output crosses half the supply.
fn threshold(inputs: &[f64], outputs: &[f64], vdd: f64) -> f64 {
    let half = vdd / 2.0;
    inputs
        .windows(2)
        .zip(outputs.windows(2))
        .find(|(_, y)| (y[0] - half) * (y[1] - half) <= 0.0 && y[0] != y[1])
        .map_or(f64::NAN, |(x, y)| {
            x[0] + (half - y[0]) * (x[1] - x[0]) / (y[1] - y[0])
        })
}

fn worst_absolute(expected: &[f64], actual: &[f64]) -> f64 {
    assert_eq!(
        expected.len(),
        actual.len(),
        "the sweeps have as many points"
    );
    expected
        .iter()
        .zip(actual)
        .map(|(e, a)| (e - a).abs())
        .fold(0.0, f64::max)
}

fn worst_relative(expected: &[f64], actual: &[f64]) -> f64 {
    assert_eq!(
        expected.len(),
        actual.len(),
        "the sweeps have as many points"
    );
    let scale = expected.iter().map(|e| e.abs()).fold(0.0, f64::max);
    worst_absolute(expected, actual) / scale
}

fn mean_and_deviation(values: &[f64]) -> (f64, f64) {
    let n = values.len() as f64;
    let mean = values.iter().sum::<f64>() / n;
    let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
    (mean, variance.sqrt())
}

/// A tab-separated reference: `#` lines are comments, the first other line
/// names the columns, and each row after starts with its own name where
/// the table is keyed by row.
struct Table {
    names: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Table {
    fn read(path: &Path) -> Self {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("the reference {} reads: {error}", path.display()));
        let mut lines = text
            .lines()
            .map(str::trim_end)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let names = lines
            .next()
            .expect("a header line")
            .split('\t')
            .map(str::to_owned)
            .collect();
        let rows = lines
            .map(|line| line.split('\t').map(str::to_owned).collect())
            .collect();
        Self { names, rows }
    }

    fn column(&self, name: &str) -> Vec<f64> {
        let index = self
            .names
            .iter()
            .position(|candidate| candidate == name)
            .unwrap_or_else(|| panic!("a reference column {name}"));
        self.rows
            .iter()
            .map(|row| row[index].parse().expect("a number"))
            .collect()
    }

    /// The numbers of the row whose first cell is `key`.
    fn row(&self, key: &str) -> Vec<f64> {
        self.rows
            .iter()
            .find(|row| row[0] == key)
            .unwrap_or_else(|| panic!("a reference row {key}"))[1..]
            .iter()
            .map(|cell| cell.parse().expect("a number"))
            .collect()
    }
}

/// ngspice, where `RSPICE_NGSPICE_EXE` names it.
fn live_ngspice() -> Option<PathBuf> {
    std::env::var_os("RSPICE_NGSPICE_EXE")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

/// The OSDI file ngspice ships for `model`, in its own `lib/ngspice`.
fn ngspice_osdi(ngspice: &Path, model: &str) -> Option<PathBuf> {
    let file = ngspice
        .parent()?
        .parent()?
        .join("lib/ngspice")
        .join(format!("{model}.osdi"));
    file.is_file().then_some(file)
}

/// What ngspice loads before the kit's deck: nothing for GF180 and SKY130,
/// PSP 103's OSDI files for IHP; `None` where ngspice ships none.
fn ngspice_preload(kit: &Kit, ngspice: &Path) -> Option<String> {
    match kit.name {
        KitName::Ihp => {
            let psp = ngspice_osdi(ngspice, "psp103")?;
            let nqs = ngspice_osdi(ngspice, "psp103_nqs")?;
            Some(format!(
                "pre_osdi {}\npre_osdi {}\n",
                slashed(&psp),
                slashed(&nqs)
            ))
        }
        _ => Some(String::new()),
    }
}

/// ngspice's sweep of the same deck at the references' tolerances: each
/// row's values after the swept input.
fn ngspice_sweep(
    ngspice: &Path,
    preload: &str,
    deck: &str,
    sweep: &str,
    probes: &str,
) -> Vec<Vec<f64>> {
    let folder = tempfile::tempdir().expect("a folder for the ngspice run");
    let data = folder.path().join("sweep.txt");
    let path = folder.path().join("deck.cir");
    let text = format!(
        "{deck}.options reltol=1e-6 vntol=1e-9 abstol=1e-15\n.control\n{preload}\
         set wr_singlescale\ndc {sweep}\nwrdata {} {probes}\nquit\n.endc\n.end\n",
        slashed(&data)
    );
    std::fs::write(&path, text).expect("the deck is written");
    let run = Command::new(ngspice)
        .arg("-b")
        .arg(&path)
        .current_dir(folder.path())
        .output()
        .expect("ngspice runs");
    let written = std::fs::read_to_string(&data).unwrap_or_else(|_| {
        panic!(
            "ngspice wrote no sweep: {}",
            String::from_utf8_lossy(&run.stdout)
        )
    });
    written
        .lines()
        .filter_map(|line| {
            let values: Vec<f64> = line
                .split_whitespace()
                .filter_map(|cell| cell.parse().ok())
                .collect();
            (values.len() >= 2).then(|| values[1..].to_vec())
        })
        .collect()
}

/// The SKY130 kit's root, fetched once from the volare release.
fn fetched_sky130() -> Result<PathBuf, String> {
    let folder = kits_folder().join(SKY130_RELEASE);
    let root = folder.join("sky130A");
    if !folder.join(".fetched").is_file() {
        std::fs::create_dir_all(&folder)
            .map_err(|error| format!("{} could not be made: {error}", folder.display()))?;
        for (asset, digest) in [
            (
                "common.tar.zst",
                "c7c155596a1fd1fcf6d5414dfcffcbbcf4e35b2b33160af97f4340e763c97406",
            ),
            (
                "sky130_fd_pr.tar.zst",
                "41dc9098541ed3329eba4ec7f5dfd1422eb09e94b623ea1f6dc3895f9ccebf63",
            ),
        ] {
            let archive = folder.join(asset);
            let url = format!(
                "https://github.com/efabless/volare/releases/download/{SKY130_RELEASE}/{asset}"
            );
            if let Err(why) = run(Command::new("curl")
                .args(["-fsSL", "--retry", "2", "-o"])
                .arg(&archive)
                .arg(&url))
            .and_then(|()| {
                let bytes = std::fs::read(&archive).map_err(|err| err.to_string())?;
                if format!("{:x}", Sha256::digest(bytes)) != digest {
                    return Err(format!("unexpected {asset} digest for {SKY130_RELEASE}"));
                }
                run(Command::new(tar())
                    .arg("-xf")
                    .arg(&archive)
                    .arg("-C")
                    .arg(&folder)
                    // The release builds sky130B too; the cards here are sky130A's.
                    .arg("sky130A"))
            }) {
                return Err(format!("the kit could not be fetched ({why})"));
            }
            let _ = std::fs::remove_file(&archive);
        }
        std::fs::write(folder.join(".fetched"), SKY130_RELEASE)
            .map_err(|error| format!("{} could not be written: {error}", folder.display()))?;
    }
    Ok(root)
}

/// The IHP SG13G2 kit's root, its ngspice models and Verilog-A sources
/// fetched once from IHP-Open-PDK at the pinned commit.
fn fetched_ihp() -> Result<PathBuf, String> {
    let folder = kits_folder().join(format!("ihp-{}", &IHP_COMMIT[..12]));
    let root = folder.join("ihp-sg13g2");
    if !folder.join(".fetched").is_file() {
        std::fs::create_dir_all(&folder)
            .map_err(|error| format!("{} could not be made: {error}", folder.display()))?;
        let git = |args: &[&str]| run(Command::new("git").arg("-C").arg(&folder).args(args));
        let fetched = git(&["init", "-q"])
            .and_then(|()| {
                git(&[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/IHP-GmbH/IHP-Open-PDK.git",
                ])
                .or(Ok(()))
            })
            .and_then(|()| {
                git(&[
                    "sparse-checkout",
                    "set",
                    "--no-cone",
                    "/ihp-sg13g2/libs.tech/ngspice/models/",
                    "/ihp-sg13g2/libs.tech/verilog-a/",
                ])
            })
            .and_then(|()| {
                git(&[
                    "fetch",
                    "-q",
                    "--depth",
                    "1",
                    "--filter=blob:none",
                    "origin",
                    IHP_COMMIT,
                ])
            })
            .and_then(|()| {
                git(&[
                    "-c",
                    "advice.detachedHead=false",
                    "checkout",
                    "-q",
                    "FETCH_HEAD",
                ])
            });
        if let Err(why) = fetched {
            return Err(format!("the kit could not be fetched ({why})"));
        }
        std::fs::write(folder.join(".fetched"), IHP_COMMIT)
            .map_err(|error| format!("{} could not be written: {error}", folder.display()))?;
    }
    Ok(root)
}

fn run(command: &mut Command) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("{:?} did not start: {error}", command.get_program()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{:?} {:?} failed: {}",
            command.get_program(),
            command.get_args().collect::<Vec<_>>(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The tar that reads zstd: Windows' own bsdtar rather than whichever tar
/// another tool put first on the path.
fn tar() -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(windows) if cfg!(windows) => PathBuf::from(windows).join("System32/tar.exe"),
        _ => PathBuf::from("tar"),
    }
}

/// Where fetched kits are kept: `RSPICE_PROCESS_KITS_DIR`, or `process-kits`
/// in the target directory this test was built into.
fn kits_folder() -> PathBuf {
    if let Some(folder) = std::env::var_os("RSPICE_PROCESS_KITS_DIR") {
        return PathBuf::from(folder);
    }
    let exe = std::env::current_exe().expect("the test's own path");
    // target/<profile>/deps/process_kits-<hash>
    exe.ancestors()
        .nth(3)
        .expect("the target directory")
        .join("process-kits")
}

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the workspace root")
        .to_path_buf()
}

fn references() -> PathBuf {
    workspace().join("tests/process-kits")
}

/// A path as a deck spells it: forward slashes on every platform.
fn slashed(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}
