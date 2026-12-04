//! A Spectre deck's `psp` and `hbsp` run as the deck's own analyses: the
//! deck run through the controller, its statements lowered to the `.PSP` and
//! `.HBSP` cards that state them, keep the network a hand-written SPICE deck
//! of the same circuit keeps, coefficient by coefficient. So does a `.scs`
//! file with no language line, and a Spectre deck with no file.

use crate::simulation::controller::test_execution::{run_manual_batch, run_manual_batch_at};
use crate::state::{AnalysisType, SimulationRun};
use rspice_results::run::SimulationRunLifecycle;
use std::collections::HashMap;

/// A diode the LO pumps, between two 50 ohm ports, in Spectre: the first
/// statement is the LO itself, so a deck that lost it would pump nothing.
const SPECTRE_MIXER_BODY: &str = "VLO (lo 0) vsource type=sine ampl=0.3 freq=1M sinedc=0.6 \
fundname=\"flo\"\n\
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

/// The PSS and PSP a Spectre deck states, and the cards a SPICE deck states
/// them with.
const SPECTRE_PSP: &str = "pss1 pss fund=1M\n\
psp1 psp start=10k stop=100k lin=3 ports=[P2 P1] portharmsvec=[0 0] \
maxsideband=2 donoise=no\n";
const SPICE_PSP: &str = ".PSS FUND=1Meg\n.PSP LIN 4 10k 100k PORTS=(2,1) MAXSIDEBAND=2\n.end\n";

/// Every complex coefficient the run's analysis of `kind` keeps, by name.
fn network(run: &SimulationRun, kind: AnalysisType) -> HashMap<String, Vec<(f64, f64)>> {
    let analysis = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == kind)
        .unwrap_or_else(|| panic!("the run keeps its {kind:?}: {:?}", run.analyses));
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

/// The Spectre deck `source`, saved as `name` in a folder of its own and run
/// from there, as Simulate opens one.
fn run_saved(source: &str, name: &str, kind: AnalysisType) -> HashMap<String, Vec<(f64, f64)>> {
    // Tests run at once, so each saved deck has a folder no other uses.
    static SAVED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let directory = std::env::temp_dir().join(format!(
        "rspice-spectre-periodic-network-{}-{}",
        std::process::id(),
        SAVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join(name);
    std::fs::write(&path, source).unwrap();
    let network = network(
        &run_manual_batch_at(source, &path, SimulationRunLifecycle::Completed),
        kind,
    );
    std::fs::remove_dir_all(&directory).unwrap();
    network
}

/// `lowered`, the network a Spectre deck ran to, is `written`, the one its
/// SPICE deck ran to, to 1e-12 of the largest coefficient: two ports, five
/// sidebands, each port pair at every sideband pair, and each port pair's
/// own sideband once more under its plain name, at four offsets.
fn assert_same_network(
    kind: AnalysisType,
    lowered: &HashMap<String, Vec<(f64, f64)>>,
    written: &HashMap<String, Vec<(f64, f64)>>,
) {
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
    for (name, values) in written {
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

#[test]
fn a_spectre_periodic_network_runs_as_the_deck_route_runs_its_spice_card() {
    for (kind, spectre, spice) in [
        (AnalysisType::Psp, SPECTRE_PSP, SPICE_PSP),
        (
            AnalysisType::Hbsp,
            "hb1 hb funds=[\"flo\"] maxharms=[8]\n\
             hsp1 hbsp start=10k stop=100k lin=3 maxsideband=2 portharmsvec=[0 0] \
             donoise=no\n",
            ".HB 1Meg HARMS=8 SOURCE1=VVLO\n.HBSP LIN 4 10k 100k MAXSIDEBAND=2 FROM=HB\n.end\n",
        ),
    ] {
        // The Spectre deck read from its own `.scs` file, with no `.end`.
        let lowered = run_saved(
            &format!("simulator lang=spectre\n{SPECTRE_MIXER_BODY}{spectre}"),
            "mixer.scs",
            kind,
        );
        let written = network(&run_manual_batch(&format!("{SPICE_MIXER}{spice}")), kind);
        assert_same_network(kind, &lowered, &written);
    }
}

/// Unless it says donoise=no, a Spectre `psp` or `hbsp` computes its port
/// noise from port 1 to port 2, each at its port's harmonic, port 1 at its
/// 290 K: the noise traces a SPICE card with those noise keywords keeps,
/// trace by trace, beside the same network.
#[test]
fn a_spectre_periodic_network_keeps_the_port_noise_its_spice_card_keeps() {
    let spice_mixer = SPICE_MIXER
        .replace("PORT=1 Z0=50", "PORT=1 Z0=50 NOISETEMP=290")
        .replace("PORT=2 Z0=50", "PORT=2 Z0=50 NOISETEMP=290");
    let noise = "MAXSIDEBAND=2 DONOISE=YES NOISEIN=1 NOISEOUT=2 TREF=290 TUNUSED=PORTS";
    for (kind, spectre, spice) in [
        (
            AnalysisType::Psp,
            "pss1 pss fund=1M\n\
             psp1 psp start=10k stop=100k lin=3 portharmsvec=[0 0] maxsideband=2\n"
                .to_owned(),
            format!(".PSS FUND=1Meg\n.PSP LIN 4 10k 100k {noise}\n.end\n"),
        ),
        (
            AnalysisType::Hbsp,
            "hb1 hb funds=[\"flo\"] maxharms=[8]\n\
             hsp1 hbsp start=10k stop=100k lin=3 maxsideband=2 portharmsvec=[0 0] \
             donoise=yes\n"
                .to_owned(),
            format!(".HB 1Meg HARMS=8 SOURCE1=VVLO\n.HBSP LIN 4 10k 100k {noise} FROM=HB\n.end\n"),
        ),
    ] {
        let traces = |run: &SimulationRun| -> HashMap<String, Vec<f64>> {
            let analysis = run
                .analyses
                .iter()
                .find(|analysis| analysis.analysis_type == kind)
                .unwrap_or_else(|| panic!("the run keeps its {kind:?}"));
            assert!(analysis.success, "{kind:?}: {:?}", analysis.error_message);
            analysis
                .waveforms
                .iter()
                .map(|wave| (wave.name.clone(), wave.y.samples(..).collect()))
                .collect()
        };
        let lowered = traces(&run_manual_batch(&format!(
            "simulator lang=spectre\n{SPECTRE_MIXER_BODY}{spectre}"
        )));
        let written = traces(&run_manual_batch(&format!("{spice_mixer}{spice}")));
        let mut names = written.keys().collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            {
                let mut lowered = lowered.keys().collect::<Vec<_>>();
                lowered.sort();
                lowered
            },
            names,
            "{kind:?}"
        );
        for name in ["PN_F", "PN_Fmin", "PN_Rn"] {
            assert!(written.contains_key(name), "{kind:?} keeps {name}");
        }
        for name in names {
            let (spectre, spice) = (&lowered[name], &written[name]);
            assert_eq!(spectre.len(), spice.len(), "{kind:?} {name}");
            let scale = spice
                .iter()
                .fold(0.0_f64, |scale, value| scale.max(value.abs()));
            for (index, (spectre, spice)) in spectre.iter().zip(spice).enumerate() {
                assert!(
                    (spectre - spice).abs() <= 1e-12 * scale
                        || (spectre.is_nan() && spice.is_nan()),
                    "{kind:?} {name} at {index}: Spectre {spectre}, SPICE {spice}"
                );
            }
        }
    }
}

/// A `.scs` file is Spectre from its first line and has no title line, so
/// its first statement, the LO, is a statement, and the file ends in
/// Spectre with no language line to say so.
#[test]
fn a_spectre_file_with_no_language_line_keeps_its_first_statement() {
    let lowered = run_saved(
        &format!("{SPECTRE_MIXER_BODY}{SPECTRE_PSP}"),
        "mixer.scs",
        AnalysisType::Psp,
    );
    let written = network(
        &run_manual_batch(&format!("{SPICE_MIXER}{SPICE_PSP}")),
        AnalysisType::Psp,
    );
    assert_same_network(AnalysisType::Psp, &lowered, &written);
}

/// A deck with no file that switches to Spectre on its first line is read
/// as a file holding it would be: the switch is no title, and the Spectre
/// after it is Spectre.
#[test]
fn a_spectre_deck_with_no_file_runs_as_its_file_does() {
    let lowered = network(
        &run_manual_batch(&format!(
            "simulator lang=spectre\n{SPECTRE_MIXER_BODY}{SPECTRE_PSP}"
        )),
        AnalysisType::Psp,
    );
    let written = network(
        &run_manual_batch(&format!("{SPICE_MIXER}{SPICE_PSP}")),
        AnalysisType::Psp,
    );
    assert_same_network(AnalysisType::Psp, &lowered, &written);
}
