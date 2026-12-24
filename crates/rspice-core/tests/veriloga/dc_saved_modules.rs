//! A DC sweep that keeps a save list evaluates a module once more only for
//! values the list keeps, and keeps what the whole sweep reports.

use crate::veriloga_source_fixture::Fixture;
use rspice_core::NoAbort;
use rspice_core::circuit::DeviceOpReport;
use rspice_core::engine::Engine;
use rspice_core::netlist::{DcSweepSpec, Netlist, SaveSignal};

const MODULES: &str = r#"`include "disciplines.vams"
module twostage(p, n);
    inout p, n; electrical p, n, mid;
    parameter real r = 1000.0;
    (* desc = "Upper half voltage", units = "V" *) real upper;
    branch (mid, n) low;
    analog begin
        upper = V(p, mid);
        I(p, mid) <+ upper / r + 1.0e-6 * upper * upper * upper;
        V(low) <+ r * I(low);
    end
endmodule
"#;

#[test]
fn a_sweep_keeping_saves_keeps_what_the_whole_sweep_reports_of_a_module() {
    let fixture = Fixture::new("dc_saved_modules");
    let source = fixture.write("twostage.va", MODULES).display().to_string();
    let mut netlist = Netlist::parse(&format!(
        "* saved values of modules\nV1 in 0 1\nX1 in mid twostage\nX2 mid 0 twostage r=2k\n\
         .hdl \"{}\"\n.end\n",
        source.replace('\\', "/")
    ))
    .expect("the deck parses");
    let engine = Engine::default();
    let spec = DcSweepSpec::linear(-1.0, 1.0, 0.25);
    let all = engine
        .run_dc_sweep2_spec_with_report_and_abort(&netlist, "V1", &spec, None, &NoAbort)
        .expect("the whole sweep runs");
    // Whether the list keeps an observable and a value of the module's report.
    // A device's parameter is kept in the report.
    for (selection, observed, reported) in [
        (SaveSignal::Voltage("mid".into()), false, false),
        (param("X2", "upper"), false, true),
        (param("X1", "ip"), false, true),
        (SaveSignal::Raw("N(X1_mid)".into()), true, false),
        (SaveSignal::Raw("N(X2_low_BRANCH)".into()), true, false),
    ] {
        netlist.saves.signals = vec![selection.clone()];
        let kept = engine
            .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                &netlist, "V1", &spec, None, &NoAbort,
            )
            .expect("the sweep that keeps saves runs");
        assert_eq!(all.len(), kept.len());
        for (whole, point) in all.iter().zip(&kept) {
            let mut expected = whole.result.clone();
            expected.retain_dc_observables(|name| netlist.saves.selects(name));
            assert_eq!(point.result.dc_observables, expected.dc_observables);
            assert_eq!(
                !expected.dc_observables.is_empty(),
                observed,
                "{selection:?}"
            );
            let quantities = |report: &DeviceOpReport| {
                (report.entries.iter())
                    .flat_map(|entry| {
                        (entry.module.iter().flat_map(|module| &module.quantities)).map(
                            |quantity| (entry.name.clone(), quantity.name.clone(), quantity.value),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let mut expected = quantities(&whole.device_op_report);
            expected.retain(|(device, quantity, _)| {
                netlist.saves.selects_device_param(device, quantity)
            });
            assert_eq!(quantities(&point.device_op_report), expected);
            assert_eq!(!expected.is_empty(), reported, "{selection:?}");
        }
    }
}

fn param(device: &str, param: &str) -> SaveSignal {
    SaveSignal::DeviceParam {
        device: device.into(),
        param: param.into(),
    }
}
