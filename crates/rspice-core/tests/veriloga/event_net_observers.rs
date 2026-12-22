//! A Verilog module that only watches an event net of a code-model deck.

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use std::fs;
use std::path::PathBuf;

/// A 1 MHz `d_osc` clocks a flip-flop that toggles, its output 1 ns later;
/// the output drives an RC load through a `dac_bridge`, and the run is 20 us.
const TOGGLE_DECK: &str = "\
vc cntl 0 0.5
aosc cntl dosc osc1
.model osc1 d_osc(cntl_array=[0 1] freq_array=[1e6 1e6] duty_cycle=0.5 init_phase=0 rise_delay=1e-10 fall_delay=1e-10)
aff nd dosc null null d nd flop
.model flop d_dff(clk_delay=9e-10 set_delay=1e-9 reset_delay=1e-9 ic=0 rise_delay=1e-10 fall_delay=1e-10)
abr [d] [dd] dac1
.model dac1 dac_bridge(out_low=0 out_high=1 t_rise=1n t_fall=1n)
r1 dd out 1k
c1 out 0 1p
.tran 1n 20u 0 400n
";

/// A Verilog observer of `d` reads no node voltage and drives nothing the
/// analog side reads, so the coupled deck is stepped as the deck without it
/// is: the same accepted points, at the same times and with the same `V(out)`
/// to within the instants the coupled queue keys its events on. A coupled run
/// keys a code model's output on the HDL's tick lattice, so `d` moves at a
/// whole tick where the deck alone dates it at a sum of times an ulp away; the
/// step sequence carries that ulp on.
///
/// Any mixed module used to keep a deck with code models on the generic
/// node-voltage estimator, which only a module that dates a crossing of a
/// node voltage needs, and such a deck took several times the points with an
/// observer. Then each clock edge, which the stepper lands on because a
/// coupled queue's events are exact landings, also restarted the integrator,
/// though the clock reaches only the flip-flop and nothing analog steps there.
/// A coupled event whose readers drive no analog output now lands without a
/// restart, as the uncoupled queue's does.
///
/// An observer that drives its own output node `q` gets a converter there,
/// whose zero-duration edges `q` steps on: one completion per `d` edge, and
/// the controller's resume after it, is all it adds.
#[test]
fn a_verilog_observer_of_an_event_net_leaves_the_deck_its_steps() {
    let dir =
        std::env::temp_dir().join(format!("rspice-event-net-observer-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the modules' directory");
    let observer = dir.join("obs.v");
    fs::write(
        &observer,
        "`timescale 1ns/1ps\n\
         module obs(d);\n  input d; reg q;\n  always @(d) q = d;\nendmodule\n",
    )
    .expect("write the observer");
    let follower = dir.join("follow.v");
    fs::write(
        &follower,
        "`timescale 1ns/1ps\n\
         module follow(d, q);\n  input d; output q; reg q;\n  always @(d) q = d;\nendmodule\n",
    )
    .expect("write the follower");
    let deck = |title: &str, module: Option<(&PathBuf, &str)>| {
        let hdl = module.map_or_else(String::new, |(path, card)| {
            format!(
                ".hdl \"{}\"\n{card}\n",
                path.display().to_string().replace('\\', "/")
            )
        });
        Netlist::parse(&format!("{title}\n{hdl}{TOGGLE_DECK}.end\n")).expect("the deck parses")
    };
    let decks = [
        deck("the flip-flop alone", None),
        deck("the flip-flop observed", Some((&observer, "xobs d obs"))),
        deck(
            "the flip-flop followed",
            Some((&follower, "xfol d q follow")),
        ),
    ];

    let mut runs = Vec::new();
    for netlist in &decks {
        let result = Engine::default()
            .run_tran(netlist, 20.0e-6, 400.0e-9)
            .expect("the transient runs to its stop time");
        let d = result.digital_trace_named("d").expect("d is traced");
        // `d` starts low and toggles 1 ns after each of the 20 rising edges.
        assert_eq!(d.len(), 21, "{d:?}");
        for (edge, point) in d.iter().enumerate() {
            let expected = if edge % 2 == 0 { "0s" } else { "1s" };
            assert_eq!(point.value.to_ngspice_token(), expected, "{d:?}");
            let nominal = 501.0e-9 + (edge as f64 - 1.0) * 1.0e-6;
            assert!(
                edge == 0 || (point.time - nominal).abs() <= 1.0e-15,
                "edge {edge} at {:e}: {d:?}",
                point.time
            );
        }
        let out = result.node_index_named("out").expect("V(out) is recorded");
        let volts = result
            .try_voltage_waveform(out)
            .expect("node index in range")
            .to_vec();
        runs.push((result.time.clone(), volts, d.len()));
    }
    let _ = fs::remove_dir_all(dir);
    let [
        (alone_times, alone_volts, d_edges),
        (observed_times, observed_volts, _),
        (followed_times, ..),
    ] = &runs[..]
    else {
        unreachable!("three runs");
    };
    assert_eq!(
        observed_times.len(),
        alone_times.len(),
        "the observed deck took {} points, the deck alone {}",
        observed_times.len(),
        alone_times.len()
    );
    for (index, (observed, alone)) in observed_times.iter().zip(alone_times).enumerate() {
        assert!(
            (observed - alone).abs() < 1.0e-15,
            "point {index}: observed at {observed:e} s, alone at {alone:e} s"
        );
        let (observed_v, alone_v) = (observed_volts[index], alone_volts[index]);
        assert!(
            (observed_v - alone_v).abs() < 1.0e-9,
            "V(out) at point {index}: observed {observed_v}, alone {alone_v}"
        );
    }
    assert!(
        followed_times.len() <= alone_times.len() + 3 * d_edges,
        "the followed deck took {} points, the deck alone {} over {d_edges} edges of d",
        followed_times.len(),
        alone_times.len()
    );
}
