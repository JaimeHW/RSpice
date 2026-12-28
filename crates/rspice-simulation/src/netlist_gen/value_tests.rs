//! The values parts store, on the lines the deck writes for them and in what
//! those lines solve to.

use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;
use rspice_design::properties::PropertyCatalog;
use rspice_design::properties::component::{missing_value, place_model, value_is_a_field};
use rspice_design::properties::field_edit::{FieldEdit, NumberInput, field_text, part_with_fields};
use rspice_design::schematic::component::{Component, explicit_component_model};
use rspice_design::schematic::component_palette::component_palette;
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

/// What `part` does to four driven nets at a temperature that is not nominal:
/// the operating point, a microsecond of a sine and, but for a memristor,
/// which has none, the response at 1 MHz.
fn response(part: &Component, model: &str) -> Vec<f64> {
    const NETS: [&str; 5] = ["n0", "n1", "n2", "n3", "n4"];
    let nets = &NETS[..part.terminal_positions().len()];
    let deck = Bench::default().add(part.clone(), nets).deck();
    let (title, body) = deck.split_once('\n').expect("a title line");
    let mut results = Vec::new();
    // Once with rising and once with falling voltages across the terminals,
    // so a device conducts one way or the other.
    for step in [0.7, -0.7] {
        let drives = (0..nets.len())
            .map(|net| {
                let level = step * net as f64;
                format!(
                    "V_n{net} s{net} 0 DC {level} AC {ac} SIN({level} 0.3 1meg)\nR_n{net} s{net} n{net} 1k\n",
                    ac = net + 1
                )
            })
            .collect::<String>();
        let deck = format!("{title}\n{model}\n{drives}{body}");
        let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
        let engine = Engine::new(SimulationConfig {
            temperature: 350.0,
            ..SimulationConfig::default()
        });
        let point = engine
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{error}\n{deck}"));
        let ac = (part.kind != ComponentType::Memristor).then(|| {
            engine
                .run_ac(&netlist, &[1e6])
                .unwrap_or_else(|error| panic!("{error}\n{deck}"))
                .remove(0)
        });
        let sine = engine
            .run_tran(&netlist, 1e-6, 5e-8)
            .unwrap_or_else(|error| panic!("{error}\n{deck}"));
        for net in nets {
            results.push(point.try_voltage_named(net).expect("a driven net"));
            if let Some(ac) = &ac {
                let index = ac
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(net))
                    .expect("a driven net");
                results.extend([ac.voltages[index].re, ac.voltages[index].im]);
            }
            let wave = sine.try_voltage_waveform_named(net).expect("a driven net");
            results.push(*wave.last().expect("a sample"));
        }
    }
    results
}

/// A field left empty runs as the number it shows: typing that number into it
/// changes nothing that is solved. A new transistor once showed 1 um by 180 nm
/// and ran 100 um by 100 um.
#[test]
fn an_empty_field_runs_as_the_number_it_shows() {
    use ComponentType as K;
    let berkeley = ".model m1 nmos level=1 vto=0.4 kp=1m rsh=10 cj=1m cjsw=1n cgso=1n";
    let bsim3 = ".model m1 nmos level=8 version=3.3.0 rsh=10 cj=1m cjsw=1n";
    let bsim4 = ".model m1 nmos level=14 version=4.8.0 rsh=10 geomod=1 rgeomod=1";
    let power = ".model m1 vdmos vto=0.4 kp=1 rd=1 cgdmax=1n cgdmin=100p cjo=1n";
    let mut wrong = Vec::new();
    for (kind, value, params, model) in [
        (K::Resistor, "1k", "tc1=1m tc2=1u", ""),
        (K::Capacitor, "100p", "tc1=1m tc2=1u", ""),
        (K::Inductor, "100u", "tc1=1m tc2=1u", ""),
        (K::SaturableInductor, "100u", "", ""),
        (K::Transformer, "100u", "", ""),
        (K::Vcvs, "2", "", ""),
        (K::Vccs, "1m", "", ""),
        (K::Ccvs, "1k", "", ""),
        (K::Cccs, "2", "", ""),
        (K::BehavioralSource, "V=1", "tc1=1m tc2=1u", ""),
        (K::VSwitch, "", "", ""),
        (K::VSwitch, "", "vh=0.1", ""),
        (K::ISwitch, "", "", ""),
        (K::GenericSwitch, "0.5", "", ""),
        (K::TransmissionLine, "", "", ""),
        (K::LossyTransmissionLine, "", "", ""),
        (K::Memristor, "", "", ""),
        (K::Diode, "", "", ""),
        (K::NpnBjt, "", "", ""),
        (K::Njfet, "", "", ""),
        (K::Nmesfet, "", "", ""),
        (K::Nmos, "", "model=m1 w=1u l=180n", berkeley),
        (K::Nmos, "", "model=m1 w=1u l=180n", bsim3),
        (K::Nmos, "", "model=m1 w=1u l=180n", bsim4),
        (K::Nmos, "", "model=m1 w=1u l=180n sa=1u sb=1u", bsim4),
        (K::NmosSoi, "", "", ""),
        (K::NVdmos, "", "model=m1", power),
    ] {
        let sheet = PropertyCatalog::shared().get(kind).expect("a sheet");
        let mut empty = Component::new(1, kind, Point::new(0, 0))
            .with_name_value(format!("{}1", kind.spice_prefix()), value);
        empty.params = params.to_owned();
        let runs = response(&empty, model);
        let mut checked = 0;
        for definition in sheet.iter() {
            let shown = definition.empty_reading();
            if !field_text(&empty, &definition.name).is_empty()
                || shown.is_empty()
                || shown.parse::<f64>().is_err() && !shown.starts_with(char::is_numeric)
            {
                continue;
            }
            let edit = [FieldEdit::new(&definition.name, &shown)];
            let typed = part_with_fields(&empty, Some(sheet), &edit, NumberInput::default())
                .unwrap_or_else(|error| panic!("{kind:?} {}: {error}", definition.name));
            if typed == empty || missing_value(&typed).is_some() {
                continue;
            }
            checked += 1;
            let asked = response(&typed, model);
            let same = runs
                .iter()
                .zip(&asked)
                .all(|(empty, typed)| (empty - typed).abs() <= 1e-9 * empty.abs().max(1e-3));
            if !same {
                wrong.push(format!(
                    "{kind:?} ({params}) {}: shows {shown}",
                    definition.name
                ));
            }
        }
        if checked == 0 {
            wrong.push(format!("{kind:?} ({params}): no field was checked"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A part without a value of its own stops the run and is named, unless
/// something else it holds gives the value.
#[test]
fn a_part_without_a_value_is_refused_by_name() {
    use ComponentType as K;
    let place = |kind, name: &str, params: &str| {
        let nets = ["a", "0", "c", "0"];
        let count = Component::new(1, kind, Point::new(0, 0))
            .terminal_positions()
            .len();
        Bench::default().place(kind, [name, "", params], &nets[..count])
    };
    for (kind, name, value) in [
        (K::Resistor, "R1", "resistance"),
        (K::Capacitor, "C1", "capacitance"),
        (K::Inductor, "L1", "inductance"),
        (K::SaturableInductor, "L1", "inductance"),
        (K::Vcvs, "E1", "voltage gain"),
        (K::Cccs, "F1", "current gain"),
    ] {
        let generated = generate_netlist(&place(kind, name, "").schematic);
        let said = format!("{name} has no {value}. Type one in its properties.");
        assert!(
            generated.errors.iter().any(|error| **error == *said),
            "{said}: {:?}",
            generated.errors
        );
    }
    // A model works the value out from the size.
    let film = place(K::Resistor, "R1", "model=film l=20u w=1u");
    assert_eq!(film.line("R1"), "R1 a 0 model=film l=20u w=1u");
    let deck = film.deck();
    let (title, body) = deck.split_once('\n').expect("a title line");
    let deck = format!("{title}\nI1 0 a 1m\n.model film r rsh=50\n{body}");
    let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
    let point = Engine::default().run_dc_op(&netlist).expect("solves");
    let level = point.try_voltage_named("a").expect("a net");
    assert!((level - 1.0).abs() < 1e-9, "{level} V across 20 squares");
}

/// A resistor or a capacitor placed from a model has the value its model
/// works out from the length and the width typed on it.
#[test]
fn a_model_gives_a_placed_part_its_value_from_its_size() {
    for (kind, card, size, expected) in [
        (
            ComponentType::Resistor,
            ".model poly r(rsh=200)",
            ["10u", "1u"],
            2e3,
        ),
        (
            ComponentType::Capacitor,
            ".model poly c(cj=1m)",
            ["100u", "10u"],
            1.0 / (std::f64::consts::TAU * 1e6 * 1e-12),
        ),
    ] {
        let mut placed = Component::new(1, kind, Point::new(0, 0))
            .with_name_value(format!("{}1", kind.spice_prefix()), kind.default_value());
        place_model(&mut placed, "poly");
        let sheet = PropertyCatalog::shared().get(kind).expect("a sheet");
        let edits = [FieldEdit::new("l", size[0]), FieldEdit::new("w", size[1])];
        let sized = part_with_fields(&placed, Some(sheet), &edits, NumberInput::default())
            .expect("takes a size");
        let deck = Bench::default().add(sized, &["a", "0"]).deck();
        let (title, body) = deck.split_once('\n').expect("a title line");
        let deck = format!("{title}\n{card}\nI1 0 a DC 0 AC 1\nRdc a 0 1e12\n{body}");
        let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
        let solved = Engine::default()
            .run_ac(&netlist, &[1e6])
            .unwrap_or_else(|error| panic!("{error}\n{deck}"))
            .remove(0);
        let at = solved
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("a"))
            .expect("the driven net");
        let impedance = solved.voltages[at].norm();
        assert!(
            (impedance / expected - 1.0).abs() < 1e-6,
            "{impedance} ohms\n{deck}"
        );
    }
}

/// The value of a part is on its line where its sheet has a field for it. In
/// any other part one is an older drawing's: a model's name, the DC voltage
/// of an RF port, or nothing the netlist writes.
#[test]
fn a_value_is_written_for_the_parts_that_have_one() {
    let mut checked = 0;
    for kind in component_palette()
        .iter()
        .flat_map(|section| section.entries)
        .map(|entry| entry.kind)
    {
        // The value of an interface pin names its net, and has no line; a
        // source that plays a file reads one, and this bench holds none.
        if matches!(
            kind,
            ComponentType::Ground
                | ComponentType::CellInstance
                | ComponentType::Port
                | ComponentType::VoltageSourcePwlFile
                | ComponentType::CurrentSourcePwlFile
        ) {
            continue;
        }
        let name = format!("{}1", kind.spice_prefix());
        let [without, seven] = ["", "7"].map(|value| {
            let part = Component::new(1, kind, Point::new(0, 0)).with_name_value(&name, value);
            let nets = ["a", "b", "c", "d", "e", "f"];
            let count = part.terminal_positions().len();
            let deck = generate_netlist(&Bench::default().add(part, &nets[..count]).schematic);
            (deck.errors, deck.netlist)
        });
        if !seven.0.is_empty() {
            continue;
        }
        checked += 1;
        let part = Component::new(1, kind, Point::new(0, 0)).with_name_value(&name, "7");
        let read = value_is_a_field(kind)
            || kind == ComponentType::RfPort
            || explicit_component_model(&part).is_some();
        assert_eq!(without.1 != seven.1, read, "{kind:?}:\n{}", seven.1);
    }
    assert!(checked > 30, "{checked} parts");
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
