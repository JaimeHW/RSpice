//! A Spectre deck's `psp` and `hbsp` run as the deck's own analyses: the
//! deck run through the controller, its statements lowered to the `.PSP` and
//! `.HBSP` cards that state them, keep the network a hand-written SPICE deck
//! of the same circuit keeps, coefficient by coefficient.

use crate::simulation::controller::test_execution::{run_manual_batch, run_manual_batch_at};
use crate::state::{AnalysisType, SimulationRun};
use rspice_results::run::SimulationRunLifecycle;
use std::collections::HashMap;

/// A diode the LO pumps, between two 50 ohm ports, in Spectre.
const SPECTRE_MIXER: &str = "simulator lang=spectre\n\
VLO (lo 0) vsource type=sine ampl=0.3 freq=1M sinedc=0.6 fundname=\"flo\"\n\
R0 (lo a) resistor r=100\n\
D1 (a 0) dm\n\
R1 (p1 a) resistor r=50\n\
R2 (a p2) resistor r=50\n\
P1 (p1 0) port num=1\n\
P2 (p2 0) port num=2\n\
model dm diode is=1e-14 cjo=1p\n";

/// The same circuit as SPICE writes it.
const SPICE_MIXER: &str = "pumped ports\n\
VVLO lo 0 SIN(0.6 0.3 1Meg 0 0 0)\n\
R0 lo a 100\n\
D1 a 0 dm\n\
R1 p1 a 50\n\
R2 a p2 50\n\
PP1 p1 0 PORT=1 Z0=50 DC 0\n\
PP2 p2 0 PORT=2 Z0=50 DC 0\n\
.model dm d(is=1e-14 cjo=1p)\n";

/// Every complex coefficient the run's analysis of `kind` keeps, by name.
fn network(run: &SimulationRun, kind: AnalysisType) -> HashMap<String, Vec<(f64, f64)>> {
    let analysis = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == kind)
        .unwrap_or_else(|| panic!("the run keeps its {kind:?}"));
    assert!(
        analysis.success,
        "{kind:?} failed: {:?}",
        analysis.error_message
    );
    analysis
        .waveforms
        .iter()
        .filter_map(|wave| {
            let complex = wave.complex.as_ref()?;
            let values = (0..wave.x.len())
                .map(|index| {
                    (
                        complex.real.sample(index).expect("a real part"),
                        complex.imag.sample(index).expect("an imaginary part"),
                    )
                })
                .collect();
            Some((complex.source_name.clone(), values))
        })
        .collect()
}

#[test]
fn a_spectre_periodic_network_runs_as_the_deck_route_runs_its_spice_card() {
    for (kind, spectre, spice) in [
        (
            AnalysisType::Psp,
            "pss1 pss fund=1M\n\
             psp1 psp start=10k stop=100k lin=3 ports=[P2 P1] portharmsvec=[1 0 2 0] \
             maxsideband=2 donoise=no\n",
            ".PSS FUND=1Meg\n.PSP LIN 4 10k 100k PORTS=(2,1) MAXSIDEBAND=2\n.end\n",
        ),
        (
            AnalysisType::Hbsp,
            "hb1 hb funds=[\"flo\"] maxharms=[8]\n\
             hsp1 hbsp start=10k stop=100k lin=3 maxsideband=2 portharmsvec=[1 0 2 0] \
             donoise=no\n",
            ".HB 1Meg HARMS=8 SOURCE1=VVLO\n.HBSP LIN 4 10k 100k MAXSIDEBAND=2 FROM=HB\n.end\n",
        ),
    ] {
        // The Spectre deck read from its own `.scs` file, as Simulate opens
        // one, with no `.end`.
        let directory = std::env::temp_dir().join(format!(
            "rspice-spectre-periodic-network-{}-{kind:?}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("mixer.scs");
        let source = format!("{SPECTRE_MIXER}{spectre}");
        std::fs::write(&path, &source).unwrap();
        let lowered = network(
            &run_manual_batch_at(&source, &path, SimulationRunLifecycle::Completed),
            kind,
        );
        std::fs::remove_dir_all(&directory).unwrap();
        let written = network(&run_manual_batch(&format!("{SPICE_MIXER}{spice}")), kind);
        // Two ports, five sidebands: each port pair at every sideband pair,
        // and each port pair's own sideband once more under its plain name.
        assert_eq!(lowered.len(), 4 * 25 + 4, "{kind:?}: {:?}", lowered.keys());
        for name in ["S21", "S21[k=+1,m=-1]", "S12[k=-2,m=+2]"] {
            assert!(lowered.contains_key(name), "{kind:?} keeps {name}");
        }
        let scale = written
            .values()
            .flatten()
            .map(|(re, im)| re.hypot(*im))
            .fold(0.0, f64::max);
        assert!(scale > 0.0, "{kind:?} reads nothing");
        for (name, values) in &written {
            let other = &lowered[name];
            assert_eq!(other.len(), 4, "{kind:?} {name} at four offsets");
            for ((re, im), (other_re, other_im)) in values.iter().zip(other) {
                assert!(
                    re.is_finite() && im.is_finite(),
                    "{kind:?} {name} is finite"
                );
                assert!(
                    (re - other_re).hypot(im - other_im) <= 1e-12 * scale,
                    "{kind:?} {name}: Spectre {other_re}{other_im:+}j, SPICE {re}{im:+}j"
                );
            }
        }
    }
}
