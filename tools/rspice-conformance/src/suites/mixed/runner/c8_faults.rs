//! Six real transients, opt in with `--lib c8_faults -- --ignored`. Keep
//! instrumentation in scratch copies. The shipped controller is untouched.
use super::*;
use crate::suites::mixed::dispatch::{CaseRequest, run_case};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Fault {
    Control,
    LateFilter,
    Clock(usize),
    LostWrite,
    SameValue,
}

fn edit(source: &str, before: &str, after: &str) -> String {
    assert_eq!(source.matches(before).count(), 1, "expected one {before}");
    source.replace(before, after)
}

fn fixture(root: &Path, destination: &Path, fault: Fault) {
    for name in ["deck", "net"] {
        fs::create_dir(destination.join(name)).unwrap();
    }
    for name in [
        "design.toml",
        "tolerance.toml",
        "deck/sv.tran.cir",
        "net/tb_c8.vams",
    ] {
        fs::copy(root.join(name), destination.join(name)).unwrap();
    }
    let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
    let filter = "net/biquad_sv.sv";
    let quantizer = "net/quant4.vams";
    // The markers are committed diagnostics, including updates that do
    // not produce a value change. A guarded write includes its marker.
    let mut y = edit(&read(filter), "y1 = y0;", r#"y1 = y0; $info("filter");"#);
    let mut q = read(quantizer);
    let guard = match fault {
        Fault::Control => "",
        Fault::LateFilter => {
            y = edit(&y, "#500;", "#750;");
            ""
        }
        Fault::Clock(rises) => {
            q = edit(
                &q,
                "always #5000 clk = ~clk;",
                &format!("initial repeat ({}) #5000 clk = ~clk;", 2 * rises),
            );
            ""
        }
        Fault::LostWrite => "if ($time < 695000) ",
        Fault::SameValue => {
            // Repeat the first zero-valued calculation and omit the first
            // zero-valued register write. The total marker count stays 770.
            y = edit(
                &y,
                "forever begin",
                "forever begin repeat (($time == 500) ? 2 : 1) begin",
            );
            y = edit(&y, "#1000;", "end #1000;");
            "if ($time != 5000) "
        }
    };
    let write = "{q3, q2, q1, q0} = code;";
    q = edit(
        &q,
        write,
        &format!(r#"{guard}begin {write} $info("quantizer"); end"#),
    );
    fs::write(destination.join(filter), y).unwrap();
    fs::write(destination.join(quantizer), q).unwrap();
}

fn check_sites(fault: Fault, observed: &Observation) {
    let offset = if fault == Fault::LateFilter {
        750_000
    } else {
        500_000
    };
    let mut filters: Vec<u64> = (0..700).map(|n| offset + n * 1_000_000).collect();
    let mut writes: Vec<u64> = (0..70).map(|k| 5_000_000 + k * 10_000_000).collect();
    match fault {
        Fault::Clock(rises) => writes.truncate(rises),
        Fault::LostWrite => writes.truncate(69),
        Fault::SameValue => {
            filters.insert(0, offset);
            writes.remove(0);
        }
        _ => {}
    }
    let checks = &observed.hdl_checks;
    assert_eq!(checks.len(), filters.len() + writes.len(), "{fault:?}");
    for (site, expected) in [("biquad_sv.sv:", filters), ("quant4.vams:", writes)] {
        let mut records = checks.iter().filter(|check| check.site.starts_with(site));
        for ps in expected {
            let record = records
                .next()
                .unwrap_or_else(|| panic!("{fault:?} missing {site} at {ps} ps"));
            assert_eq!(record.severity, "info");
            assert!(
                (record.at * 1e12 - ps as f64).abs() < 1e-5,
                "{fault:?} {site} {record:?}, expected {ps} ps"
            );
        }
        assert!(records.next().is_none(), "{fault:?} extra {site}");
    }
}

#[test]
#[ignore = "six full C8 simulations with controller instrumentation"]
fn c8_faults_require_their_own_diagnostics_and_same_value_sites() {
    assert!(perturb::active().is_none() && perturb::active_time().is_none());
    let original = selected_designs(&["C8".into()]).unwrap().remove(0);
    let mut settled = None;
    for fault in [
        Fault::Control,
        Fault::LateFilter,
        Fault::Clock(2),
        Fault::Clock(69),
        Fault::LostWrite,
        Fault::SameValue,
    ] {
        let dir = tempfile::tempdir().unwrap();
        fixture(&original.dir, dir.path(), fault);
        let design = Design::load(dir.path()).unwrap();
        let request = CaseRequest {
            design: &design,
            variant: "sv",
            analysis: "tran",
            o5: false,
            budget: Duration::from_secs(design.analysis("tran").unwrap().timeout_s),
            worker: None,
        };
        let result = run_case(&request);
        assert_eq!(result.outcome, "completed", "{fault:?}: {:?}", result.error);
        let observation = primary_observation(&result, "tran").expect("C8 transient");
        check_sites(fault, observation);
        if fault == Fault::Control {
            settled = Some(observation.events.clone());
        } else if fault == Fault::SameValue {
            assert!(
                settled.as_ref() == Some(&observation.events),
                "changed settled vectors"
            );
        }
        let (classification, _, route, quantities) = evaluate_cell(
            &RunOptions::default(),
            &design,
            "sv",
            "tran",
            &CaseEnd::Completed(Box::new(result)),
            request.budget,
        );
        assert_eq!(route, Route::compiled());
        let check = |name: &str, failed: Option<&str>| {
            let report = quantities.iter().find(|q| q.name == name).unwrap();
            assert_eq!(
                report.passed,
                Some(failed.is_none()),
                "{fault:?}: {report:?}"
            );
            if let Some(expected) = failed {
                assert!(report.detail.contains(expected), "{fault:?}: {report:?}");
            }
        };
        match fault {
            Fault::Control | Fault::SameValue => {
                assert_eq!(
                    classification.outcome,
                    Outcome::Pass,
                    "{fault:?}: {classification:?}"
                );
                assert!(quantities.iter().all(|q| q.passed == Some(true)));
                continue;
            }
            Fault::LateFilter => {
                check("sv_biquad (O6)", Some("680 displaced"));
                check("sv_codes (O6)", None);
            }
            Fault::Clock(n) => check(
                "sv_clock (O6)",
                Some(&format!("rising {}, falling {}", 70 - n, 70 - n)),
            ),
            Fault::LostWrite => {
                check("sv_clock (O6)", None);
                check("sv_codes (O6)", Some("Q at 695001000 ps: 5, expected 6"));
            }
        }
        assert_eq!(
            classification.outcome,
            Outcome::Wrong,
            "{fault:?}: {classification:?}"
        );
    }
}
