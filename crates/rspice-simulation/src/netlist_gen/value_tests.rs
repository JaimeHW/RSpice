//! The values parts store, on the lines the deck writes for them and in what
//! those lines solve to.

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use rspice_design::schematic::component::Component;
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::owned::Schematic;
use rspice_design_model::Point;

use super::generate_netlist;

/// A sheet of parts whose terminals are tied to their nets by labels.
#[derive(Default)]
struct Bench {
    schematic: Schematic,
    next_id: u64,
}

impl Bench {
    fn place(
        mut self,
        kind: ComponentType,
        [name, value, params]: [&str; 3],
        nets: &[&str],
    ) -> Self {
        self.next_id += 1;
        let at = Point::new(400 * self.next_id as i32, 0);
        let mut component = Component::new(self.next_id, kind, at).with_name_value(name, value);
        component.params = params.to_owned();
        self.add(component, nets)
    }

    fn add(mut self, component: Component, nets: &[&str]) -> Self {
        let terminals = component.terminal_positions();
        assert_eq!(terminals.len(), nets.len(), "{}", component.name);
        let document = self.schematic.document_mut_for_test();
        for ((_, point), net) in terminals.into_iter().zip(nets) {
            self.next_id += 1;
            document
                .net_labels
                .push(NetLabel::new(1000 + self.next_id, point, *net));
        }
        document.components.push(component);
        self
    }

    fn deck(&self) -> String {
        let generated = generate_netlist(&self.schematic);
        assert!(generated.errors.is_empty(), "{:?}", generated.errors);
        generated.netlist
    }

    /// The first line of the deck that starts with `head`.
    fn line(&self, head: &str) -> String {
        let deck = self.deck();
        deck.lines()
            .find(|line| line.starts_with(head))
            .unwrap_or_else(|| panic!("no {head} line in\n{deck}"))
            .to_owned()
    }

    /// The operating-point voltage of `node` with `parameters` set.
    fn voltage(&self, parameters: &str, node: &str) -> f64 {
        let deck = self.deck();
        let (title, body) = deck.split_once('\n').expect("a title line");
        let deck = format!("{title}\n.param {parameters}\n{body}");
        let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
        Engine::default()
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{error}\n{deck}"))
            .try_voltage_named(node)
            .unwrap_or_else(|| panic!("no node {node}\n{deck}"))
    }
}

/// A formula is one value of its line whichever field holds it, with a space
/// in it or not and stored in braces, in quotes or bare; text stays the text
/// it is.
#[test]
fn a_formula_is_one_value_of_its_line_and_text_stays_text() {
    use ComponentType as K;
    let two: &[&str] = &["a", "0"];
    let four: &[&str] = &["a", "0", "c", "0"];
    let mos: &[&str] = &["d", "g", "0", "0"];
    for (kind, part, nets, written) in [
        (
            K::VoltageSourcePulse,
            [
                "V1",
                "0",
                "v2=\"vhi - 1\" td=0 tr=1n tf=1n pw=1u per={2 * tw}",
            ],
            two,
            "PULSE(0 {vhi - 1} 0 1n 1n 1u {2 * tw}",
        ),
        (
            K::VoltageSourceSin,
            ["V1", "vhi-1", "va=1 freq=1k"],
            two,
            "SIN({vhi-1} 1 1k",
        ),
        (
            K::CurrentSourceExp,
            ["I1", "0", "i2='vhi - 1' td1=0 tau1=1n td2=1u tau2=1n"],
            two,
            "EXP(0 {vhi - 1} 0 1n 1u 1n",
        ),
        (
            K::VoltageSource,
            ["V1", "-vhi", "ac=\"2 * vhi\""],
            two,
            "DC {-vhi} AC {2 * vhi} 0",
        ),
        (
            K::VoltageSourceNoise,
            ["V1", "0", "na=\"vhi / 1k\" nt=1n"],
            two,
            "TRNOISE({vhi / 1k} 1n",
        ),
        (
            K::VoltageSourceMultiTone,
            ["V1", "0", "va=1 freq=1k tones=\"vhi-1 2k 0; {vhi - 1} 3k\""],
            two,
            "TONE({vhi-1} 2k 0) TONE({vhi - 1} 3k)",
        ),
        (
            K::VoltageSourcePwl,
            ["V1", "", "pwl_data=\"0 0 1u vhi-1\""],
            two,
            "PWL(0 0 1u {vhi-1})",
        ),
        (K::Vcvs, ["E1", "2 * vhi", ""], four, " {2 * vhi}"),
        (
            K::Vcvs,
            ["E1", "2 * vhi", "m=2"],
            four,
            " {({2 * vhi})*(2)}",
        ),
        (
            K::Resistor,
            ["R1", "1k*vhi", "tc1=\"vhi / 1k\""],
            two,
            " {1k*vhi} tc1={vhi / 1k}",
        ),
        (K::Resistor, ["R1", "rload", "m=2"], two, " rload m=2"),
        (
            K::Nmos,
            ["M1", "", "model=n-lv l=1u w=\"2 * wn\""],
            mos,
            " n-lv l=1u w={2 * wn}",
        ),
        (
            K::Diode,
            ["D1", "d/fast", "area='2 * wn'"],
            two,
            " d/fast area={2 * wn}",
        ),
        (
            K::Resistor,
            ["R1", "1k", "note=\"a - b\""],
            two,
            " 1k note=\"a - b\"",
        ),
    ] {
        let line = Bench::default().place(kind, part, nets).line(part[0]);
        assert!(line.contains(written), "{written} in {line}");
    }
}

/// Each of these ran shifted, unscaled or not at all while its formula was
/// written as the bare words it is typed as.
#[test]
fn a_formula_is_solved_as_the_value_it_comes_to() {
    use ComponentType as K;
    let pulse = Bench::default().place(
        K::VoltageSourcePulse,
        ["V1", "vhi - 1", "v2=0 td=1u tr=1n tf=1n pw=1u per=2u"],
        &["in", "0"],
    );
    let level = pulse.voltage("vhi=3", "in");
    assert!((level - 2.0).abs() < 1e-9, "{level} V");

    let gain = Bench::default()
        .place(K::VoltageSource, ["V1", "1", ""], &["in", "0"])
        .place(K::Vcvs, ["E1", "2 * g", "m=2"], &["out", "0", "in", "0"])
        .place(K::Resistor, ["R1", "1k", ""], &["out", "0"]);
    let out = gain.voltage("g=3", "out");
    assert!((out - 12.0).abs() < 1e-6, "{out} V");

    let clipped = Bench::default()
        .place(K::VoltageSource, ["V1", "1", ""], &["in", "0"])
        .place(
            K::Vcvs,
            ["E1", "2 * g", "vmax=\"g + 1\""],
            &["out", "0", "in", "0"],
        )
        .place(K::Resistor, ["R1", "1k", ""], &["out", "0"]);
    let out = clipped.voltage("g=3", "out");
    assert!((out - 4.0).abs() < 1e-6, "{out} V");

    // A transformer's secondary follows from the primary and the turns.
    let transformer = Bench::default()
        .place(K::CurrentSource, ["I1", "1m", ""], &["0", "p"])
        .place(
            K::Transformer,
            ["T1", "2 * lp", "turns_ratio=\"n / 2\""],
            &["p", "0", "s", "0"],
        )
        .place(K::Resistor, ["R1", "1k", ""], &["p", "0"])
        .place(K::Resistor, ["R2", "1k", ""], &["s", "0"]);
    let primary = transformer.voltage("lp=1m n=4", "p");
    assert!(primary.abs() < 1e-6, "{primary} V across an ideal winding");
}

/// A new saturable inductor has the inductance written on it for small
/// currents, and its core levels off near the flux density of its sheet.
#[test]
fn a_saturable_inductor_has_its_inductance_and_levels_off() {
    let bench = Bench::default().place(
        ComponentType::SaturableInductor,
        ["L1", "1m", ""],
        &["a", "0"],
    );
    let deck = bench.deck();
    let (title, body) = deck.split_once('\n').expect("a title line");
    let solve = |drive: &str| {
        let deck = format!("{title}\n{drive}\n{body}");
        Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
    };
    let small = Engine::default()
        .run_ac(&solve("I1 0 a DC 0 AC 1"), &[1e3])
        .expect("solves")
        .remove(0);
    let index = small
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("a"))
        .expect("the driven net");
    let inductance = small.voltages[index].im / (std::f64::consts::TAU * 1e3);
    assert!((inductance - 1e-3).abs() < 1e-9, "{inductance} H");

    // The core's sheet: 0.4 T, 1 cm2 and, for this inductance, 121 turns.
    // A current of 10 A magnetizes it 60 times past its knee.
    let ramp = Engine::default()
        .run_tran(&solve("I1 0 a PWL(0 0 10m 10)"), 10e-3, 10e-6)
        .expect("converges");
    let voltage = ramp
        .try_voltage_waveform_named("a")
        .expect("the driven net");
    let mut flux = 0.0;
    let mut halfway = 0.0;
    for step in 1..ramp.time.len() {
        flux += 0.5 * (voltage[step] + voltage[step - 1]) * (ramp.time[step] - ramp.time[step - 1]);
        if ramp.time[step] <= 5e-3 {
            halfway = flux;
        }
    }
    let density = flux / (121.0 * 1e-4);
    assert!((0.38..0.43).contains(&density), "{density} T");
    assert!(
        flux - halfway < 0.05 * flux,
        "the second 5 A add {} of {flux} Wb",
        flux - halfway
    );
}

/// A transformer's windings have the resistance typed for them.
#[test]
fn a_transformers_winding_resistance_is_in_its_windings() {
    let bench = Bench::default()
        .place(ComponentType::CurrentSource, ["I1", "1m", ""], &["0", "p"])
        .place(ComponentType::CurrentSource, ["I2", "1m", ""], &["0", "s"])
        .place(
            ComponentType::Transformer,
            ["T1", "1m", "rp=5 rs=\"2 * r\""],
            &["p", "0", "s", "0"],
        );
    for (net, ohms) in [("p", 5.0), ("s", 14.0)] {
        let level = bench.voltage("r=7", net);
        assert!((level - ohms * 1e-3).abs() < 1e-9, "{level} V at {net}");
    }
}
