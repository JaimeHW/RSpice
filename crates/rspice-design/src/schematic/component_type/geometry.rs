//! Per-component-type geometry: terminal count and their placement on the
//! default symbol body.

use super::ComponentType;
use rspice_design_model::Point;

impl ComponentType {
    /// Get the number of terminals for this component type.
    pub fn terminal_count(&self) -> usize {
        match self {
            ComponentType::Ground => 1,
            ComponentType::Port => 1,
            ComponentType::CellInstance => 2,
            ComponentType::Transformer => 4,
            ComponentType::DiffLoopProbe => 4,
            ComponentType::NpnBjt | ComponentType::PnpBjt => 3,
            ComponentType::NpnBjt4 | ComponentType::PnpBjt4 => 4,
            ComponentType::NpnBjt5 | ComponentType::PnpBjt5 => 5,
            ComponentType::Njfet
            | ComponentType::Pjfet
            | ComponentType::Nmesfet
            | ComponentType::Pmesfet => 3,
            ComponentType::OpAmp => 3,
            ComponentType::Nmos
            | ComponentType::Pmos
            | ComponentType::NVdmos
            | ComponentType::PVdmos => 4,
            ComponentType::NmosSoi | ComponentType::PmosSoi => 5,
            ComponentType::Vcvs
            | ComponentType::Vccs
            | ComponentType::Ccvs
            | ComponentType::Cccs => 4,
            ComponentType::VSwitch
            | ComponentType::ISwitch
            | ComponentType::TransmissionLine
            | ComponentType::LossyTransmissionLine => 4,
            ComponentType::CoupledTransmissionLine => 6,
            ComponentType::CoupledInductor => 0,
            ComponentType::XspiceSummer
            | ComponentType::XspiceMultiplier
            | ComponentType::XspiceDivider => 3,
            ComponentType::XspiceAndGate
            | ComponentType::XspiceOrGate
            | ComponentType::XspiceNandGate
            | ComponentType::XspiceNorGate
            | ComponentType::XspiceXorGate
            | ComponentType::XspiceTristate => 3,
            ComponentType::XspiceDFlipFlop => 4,
            ComponentType::XspiceJkFlipFlop | ComponentType::XspiceSrLatch => 5,
            _ => 2,
        }
    }

    /// Get terminal offsets relative to component position.
    ///
    /// Static per type — the coordinates are the `symbol_dimensions`
    /// half-extents (the unit test below keeps the tables honest), and
    /// returning `&'static` keeps per-frame and hit-test paths
    /// allocation-free.
    pub fn terminal_offsets(&self) -> &'static [(&'static str, Point)] {
        match self {
            // (40, 20) / (40, 40): hw 20
            ComponentType::Resistor | ComponentType::Capacitor | ComponentType::Inductor => {
                &[("+", Point { x: -20, y: 0 }), ("-", Point { x: 20, y: 0 })]
            }
            // (60, 80): hw 30, hh 40, pins inset 10 from the sides
            ComponentType::Transformer => &[
                ("P1", Point { x: -20, y: -40 }),
                ("P2", Point { x: -20, y: 40 }),
                ("S1", Point { x: 20, y: -40 }),
                ("S2", Point { x: 20, y: 40 }),
            ],
            // (40, 20): hw 20
            ComponentType::Diode => &[("A", Point { x: -20, y: 0 }), ("K", Point { x: 20, y: 0 })],
            // (28, 40): hh 20, vertical at R0
            ComponentType::VoltageSource
            | ComponentType::VoltageSourceAc
            | ComponentType::VoltageSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::VoltageSourcePwl
            | ComponentType::VoltageSourcePwlFile
            | ComponentType::VoltageSourceExp
            | ComponentType::VoltageSourceSffm
            | ComponentType::VoltageSourceAm
            | ComponentType::VoltageSourcePat
            | ComponentType::VoltageSourceNoise
            | ComponentType::VoltageSourceRandom
            | ComponentType::VoltageSourcePrbs
            | ComponentType::VoltageSourceMultiTone
            | ComponentType::CurrentSource
            | ComponentType::CurrentSourceAc
            | ComponentType::CurrentSourcePulse
            | ComponentType::CurrentSourceSin
            | ComponentType::CurrentSourcePwl
            | ComponentType::CurrentSourcePwlFile
            | ComponentType::CurrentSourceExp
            | ComponentType::CurrentSourceSffm
            | ComponentType::CurrentSourceAm
            | ComponentType::CurrentSourcePat
            | ComponentType::CurrentSourceNoise
            | ComponentType::CurrentSourceRandom
            | ComponentType::CurrentSourcePrbs
            | ComponentType::CurrentSourceMultiTone
            | ComponentType::BehavioralSource => {
                &[("+", Point { x: 0, y: -20 }), ("-", Point { x: 0, y: 20 })]
            }
            // (32, 60): hh 30, vertical at R0
            ComponentType::ElectronicLoad => {
                &[("+", Point { x: 0, y: -30 }), ("-", Point { x: 0, y: 30 })]
            }
            // (40, 80): hw 20, hh 40
            ComponentType::NpnBjt => &[
                ("C", Point { x: 20, y: -40 }),
                ("B", Point { x: -20, y: 0 }),
                ("E", Point { x: 20, y: 40 }),
            ],
            ComponentType::PnpBjt => &[
                ("C", Point { x: 20, y: 40 }),
                ("B", Point { x: -20, y: 0 }),
                ("E", Point { x: 20, y: -40 }),
            ],
            ComponentType::Nmos
            | ComponentType::Pmos
            | ComponentType::NVdmos
            | ComponentType::PVdmos => &[
                ("D", Point { x: 20, y: -40 }),
                ("G", Point { x: -20, y: 0 }),
                ("S", Point { x: 20, y: 40 }),
                ("B", Point { x: 20, y: 0 }),
            ],
            ComponentType::Njfet
            | ComponentType::Pjfet
            | ComponentType::Nmesfet
            | ComponentType::Pmesfet => &[
                ("D", Point { x: 20, y: -40 }),
                ("G", Point { x: -20, y: 0 }),
                ("S", Point { x: 20, y: 40 }),
            ],
            // (40, 80): substrate mid-right like the MOS bulk pin, thermal
            // node at the lower-left corner. Order == Q-element node order.
            ComponentType::NpnBjt4 => &[
                ("C", Point { x: 20, y: -40 }),
                ("B", Point { x: -20, y: 0 }),
                ("E", Point { x: 20, y: 40 }),
                ("S", Point { x: 20, y: 0 }),
            ],
            ComponentType::PnpBjt4 => &[
                ("C", Point { x: 20, y: 40 }),
                ("B", Point { x: -20, y: 0 }),
                ("E", Point { x: 20, y: -40 }),
                ("S", Point { x: 20, y: 0 }),
            ],
            ComponentType::NpnBjt5 => &[
                ("C", Point { x: 20, y: -40 }),
                ("B", Point { x: -20, y: 0 }),
                ("E", Point { x: 20, y: 40 }),
                ("S", Point { x: 20, y: 0 }),
                ("dT", Point { x: -20, y: 40 }),
            ],
            ComponentType::PnpBjt5 => &[
                ("C", Point { x: 20, y: 40 }),
                ("B", Point { x: -20, y: 0 }),
                ("E", Point { x: 20, y: -40 }),
                ("S", Point { x: 20, y: 0 }),
                ("dT", Point { x: -20, y: 40 }),
            ],
            // (40, 80): SOI M-element order D G S E(back gate) P(body tie).
            ComponentType::NmosSoi | ComponentType::PmosSoi => &[
                ("D", Point { x: 20, y: -40 }),
                ("G", Point { x: -20, y: 0 }),
                ("S", Point { x: 20, y: 40 }),
                ("E", Point { x: 20, y: 0 }),
                ("P", Point { x: -20, y: 40 }),
            ],
            // (40, 20): hw 20
            ComponentType::SaturableInductor | ComponentType::Memristor => {
                &[("+", Point { x: -20, y: 0 }), ("-", Point { x: 20, y: 0 })]
            }
            // (40, 40): contact path on top, sense-coil path below (relay
            // idiom) — the coil pins are wired in series with the branch
            // whose current actuates the switch, and the netlister
            // synthesizes the 0 V sense source across them.
            ComponentType::ISwitch => &[
                ("1", Point { x: -20, y: -10 }),
                ("2", Point { x: 20, y: -10 }),
                ("c+", Point { x: -20, y: 10 }),
                ("c-", Point { x: 20, y: 10 }),
            ],
            // (28, 40): vertical two-pin port like a source.
            ComponentType::RfPort => &[("+", Point { x: 0, y: -20 }), ("-", Point { x: 0, y: 20 })],
            // (40, 20): hw 20. Drawn along the signal path like a resistor,
            // because that is where it goes: in series with the feedback leg.
            ComponentType::LoopProbe => {
                &[("+", Point { x: -20, y: 0 }), ("-", Point { x: 20, y: 0 })]
            }
            // (40, 40): hw 20, hh/2 10. Two loop probes stacked, one per half
            // of the differential path, each drawn along its conductor.
            ComponentType::DiffLoopProbe => &[
                ("P+", Point { x: -20, y: -10 }),
                ("P-", Point { x: 20, y: -10 }),
                ("N+", Point { x: -20, y: 10 }),
                ("N-", Point { x: 20, y: 10 }),
            ],
            // (60, 40): hw 30, hh/2 10 — a two-port frame, the control port
            // on the left and the output on the right. Listed in card order
            // (output then control), which is not the drawing's left to right.
            ComponentType::Vcvs
            | ComponentType::Vccs
            | ComponentType::Ccvs
            | ComponentType::Cccs => &[
                ("O+", Point { x: 30, y: -10 }),
                ("O-", Point { x: 30, y: 10 }),
                ("C+", Point { x: -30, y: -10 }),
                ("C-", Point { x: -30, y: 10 }),
            ],
            // (40, 40): hw 20, inputs at ±10, output centered
            ComponentType::OpAmp => &[
                ("in+", Point { x: -20, y: -10 }),
                ("in-", Point { x: -20, y: 10 }),
                ("out", Point { x: 20, y: 0 }),
            ],
            // (40, 40): hw 20, hh 20 — contacts upright on the right, 1 on
            // top and 2 at the pivot below; the control pair on the left.
            ComponentType::VSwitch => &[
                ("1", Point { x: 10, y: -20 }),
                ("2", Point { x: 10, y: 20 }),
                ("c+", Point { x: -20, y: -10 }),
                ("c-", Point { x: -20, y: 10 }),
            ],
            ComponentType::GenericSwitch => {
                &[("1", Point { x: -20, y: 0 }), ("2", Point { x: 20, y: 0 })]
            }
            // (60, 40): hw 30, hh/2 10 — port a left, port b right
            ComponentType::TransmissionLine | ComponentType::LossyTransmissionLine => &[
                ("a+", Point { x: -30, y: -10 }),
                ("a-", Point { x: -30, y: 10 }),
                ("b+", Point { x: 30, y: -10 }),
                ("b-", Point { x: 30, y: 10 }),
            ],
            // (60, 60): CPL P-element node order — near conductors then the
            // shared near reference, far conductors then the far reference.
            ComponentType::CoupledTransmissionLine => &[
                ("a1", Point { x: -30, y: -20 }),
                ("a2", Point { x: -30, y: 0 }),
                ("ar", Point { x: -30, y: 20 }),
                ("b1", Point { x: 30, y: -20 }),
                ("b2", Point { x: 30, y: 0 }),
                ("br", Point { x: 30, y: 20 }),
            ],
            ComponentType::CoupledInductor => &[],
            // (60, 40): hw 30
            ComponentType::CellInstance => {
                &[("1", Point { x: -30, y: 0 }), ("2", Point { x: 30, y: 0 })]
            }
            // (20, 20): hh 10
            ComponentType::Ground => &[("GND", Point { x: 0, y: -10 })],
            // (20, 20): hw 10 — single attachment point on the left, the
            // flag body extends to the right of it
            ComponentType::Port => &[("P", Point { x: -10, y: 0 })],
            // (40, 20): hw 20
            ComponentType::XspiceGain
            | ComponentType::XspiceLimiter
            | ComponentType::XspiceIntegrator
            | ComponentType::XspiceDifferentiator
            | ComponentType::XspiceInverter
            | ComponentType::XspiceBuffer
            | ComponentType::XspiceAdcBridge
            | ComponentType::XspiceDacBridge => &[
                ("in", Point { x: -20, y: 0 }),
                ("out", Point { x: 20, y: 0 }),
            ],
            // (40, 20): hw 20, hh/2 5
            ComponentType::XspiceSummer
            | ComponentType::XspiceMultiplier
            | ComponentType::XspiceDivider => &[
                ("in1", Point { x: -20, y: -5 }),
                ("in2", Point { x: -20, y: 5 }),
                ("out", Point { x: 20, y: 0 }),
            ],
            ComponentType::XspiceAndGate
            | ComponentType::XspiceOrGate
            | ComponentType::XspiceNandGate
            | ComponentType::XspiceNorGate
            | ComponentType::XspiceXorGate => &[
                ("a", Point { x: -20, y: -5 }),
                ("b", Point { x: -20, y: 5 }),
                ("out", Point { x: 20, y: 0 }),
            ],
            ComponentType::XspiceTristate => &[
                ("in", Point { x: -20, y: 0 }),
                ("en", Point { x: 0, y: -10 }),
                ("out", Point { x: 20, y: 0 }),
            ],
            // (40, 40): hw 20, hh/2 10
            ComponentType::XspiceDFlipFlop => &[
                ("d", Point { x: -20, y: -10 }),
                ("clk", Point { x: -20, y: 10 }),
                ("q", Point { x: 20, y: -10 }),
                ("qbar", Point { x: 20, y: 10 }),
            ],
            ComponentType::XspiceJkFlipFlop => &[
                ("j", Point { x: -20, y: -10 }),
                ("k", Point { x: -20, y: 10 }),
                ("clk", Point { x: -20, y: 0 }),
                ("q", Point { x: 20, y: -10 }),
                ("qbar", Point { x: 20, y: 10 }),
            ],
            // The d_srlatch code model has a mandatory enable port; it
            // enters at the top edge like the tri-state enable.
            ComponentType::XspiceSrLatch => &[
                ("s", Point { x: -20, y: -10 }),
                ("r", Point { x: -20, y: 10 }),
                ("en", Point { x: 0, y: -20 }),
                ("q", Point { x: 20, y: -10 }),
                ("qbar", Point { x: 20, y: 10 }),
            ],
        }
    }

    /// The terminal a MOSFET's body is reached through, or `None` for any
    /// other type.
    ///
    /// It is the M card's fourth node, and the terminal table lists a
    /// MOSFET's terminals in card order: the bulk `B` of a bulk or vertical
    /// device, and the substrate `E` of an SOI one — whose fifth node, the
    /// body tie `P`, is not this terminal, because a floating body is a way
    /// SOI devices are deliberately used.
    pub fn bulk_terminal(&self) -> Option<&'static str> {
        let mosfet = matches!(
            self,
            ComponentType::Nmos
                | ComponentType::Pmos
                | ComponentType::NVdmos
                | ComponentType::PVdmos
                | ComponentType::NmosSoi
                | ComponentType::PmosSoi
        );
        mosfet
            .then(|| self.terminal_offsets().get(3).map(|(name, _)| *name))
            .flatten()
    }

    /// The text the type's symbol letters inside its body, upright at every
    /// turn: none for a symbol whose artwork says what it is.
    pub fn symbol_letters(&self) -> &'static [crate::schematic::electronic_load::SymbolLetters] {
        match self {
            ComponentType::ElectronicLoad => &crate::schematic::electronic_load::LOAD_LETTERS,
            _ => &[],
        }
    }

    /// Get symbol dimensions in grid units (width, height).
    pub const fn symbol_dimensions(&self) -> (i32, i32) {
        match self {
            ComponentType::Resistor | ComponentType::Inductor => (40, 20),
            ComponentType::Transformer => (60, 80),
            ComponentType::Capacitor => (40, 40),
            ComponentType::VoltageSource
            | ComponentType::VoltageSourceAc
            | ComponentType::VoltageSourcePulse
            | ComponentType::VoltageSourceSin
            | ComponentType::VoltageSourcePwl
            | ComponentType::VoltageSourcePwlFile
            | ComponentType::VoltageSourceExp
            | ComponentType::VoltageSourceSffm
            | ComponentType::VoltageSourceAm
            | ComponentType::VoltageSourcePat
            | ComponentType::VoltageSourceNoise
            | ComponentType::VoltageSourceRandom
            | ComponentType::VoltageSourcePrbs
            | ComponentType::VoltageSourceMultiTone
            | ComponentType::CurrentSource
            | ComponentType::CurrentSourceAc
            | ComponentType::CurrentSourcePulse
            | ComponentType::CurrentSourceSin
            | ComponentType::CurrentSourcePwl
            | ComponentType::CurrentSourcePwlFile
            | ComponentType::CurrentSourceExp
            | ComponentType::CurrentSourceSffm
            | ComponentType::CurrentSourceAm
            | ComponentType::CurrentSourcePat
            | ComponentType::CurrentSourceNoise
            | ComponentType::CurrentSourceRandom
            | ComponentType::CurrentSourcePrbs
            | ComponentType::CurrentSourceMultiTone
            | ComponentType::BehavioralSource => (28, 40),
            // A 32x44 box between leads of 8.
            ComponentType::ElectronicLoad => (32, 60),
            ComponentType::Ground => (20, 20),
            ComponentType::Port => (20, 20),
            ComponentType::CellInstance => (60, 40),
            ComponentType::Diode => (40, 20),
            ComponentType::NpnBjt
            | ComponentType::PnpBjt
            | ComponentType::NpnBjt4
            | ComponentType::PnpBjt4
            | ComponentType::NpnBjt5
            | ComponentType::PnpBjt5 => (40, 80),
            ComponentType::Nmos
            | ComponentType::Pmos
            | ComponentType::Njfet
            | ComponentType::Pjfet
            | ComponentType::Nmesfet
            | ComponentType::Pmesfet
            | ComponentType::NVdmos
            | ComponentType::PVdmos
            | ComponentType::NmosSoi
            | ComponentType::PmosSoi => (40, 80),
            ComponentType::SaturableInductor | ComponentType::Memristor => (40, 20),
            ComponentType::ISwitch => (40, 40),
            ComponentType::RfPort => (28, 40),
            ComponentType::LoopProbe => (40, 20),
            ComponentType::DiffLoopProbe => (40, 40),
            ComponentType::Vcvs
            | ComponentType::Vccs
            | ComponentType::Ccvs
            | ComponentType::Cccs => (60, 40),
            ComponentType::OpAmp => (40, 40),
            ComponentType::VSwitch => (40, 40),
            ComponentType::GenericSwitch => (40, 40),
            ComponentType::TransmissionLine | ComponentType::LossyTransmissionLine => (60, 40),
            ComponentType::CoupledTransmissionLine => (60, 60),
            ComponentType::CoupledInductor => (40, 20),
            ComponentType::XspiceGain
            | ComponentType::XspiceSummer
            | ComponentType::XspiceMultiplier
            | ComponentType::XspiceDivider
            | ComponentType::XspiceLimiter
            | ComponentType::XspiceIntegrator
            | ComponentType::XspiceDifferentiator => (40, 20),
            ComponentType::XspiceInverter
            | ComponentType::XspiceBuffer
            | ComponentType::XspiceAndGate
            | ComponentType::XspiceOrGate
            | ComponentType::XspiceNandGate
            | ComponentType::XspiceNorGate
            | ComponentType::XspiceXorGate
            | ComponentType::XspiceTristate => (40, 20),
            ComponentType::XspiceDFlipFlop
            | ComponentType::XspiceJkFlipFlop
            | ComponentType::XspiceSrLatch => (40, 40),
            ComponentType::XspiceAdcBridge | ComponentType::XspiceDacBridge => (40, 20),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_TYPES: &[ComponentType] = &[
        ComponentType::Resistor,
        ComponentType::Capacitor,
        ComponentType::Inductor,
        ComponentType::Transformer,
        ComponentType::SaturableInductor,
        ComponentType::Diode,
        ComponentType::VoltageSource,
        ComponentType::VoltageSourceAc,
        ComponentType::VoltageSourcePulse,
        ComponentType::VoltageSourceSin,
        ComponentType::VoltageSourcePwl,
        ComponentType::VoltageSourcePwlFile,
        ComponentType::VoltageSourceExp,
        ComponentType::VoltageSourceSffm,
        ComponentType::VoltageSourceAm,
        ComponentType::VoltageSourcePat,
        ComponentType::VoltageSourceNoise,
        ComponentType::VoltageSourceRandom,
        ComponentType::CurrentSource,
        ComponentType::CurrentSourceAc,
        ComponentType::CurrentSourcePulse,
        ComponentType::CurrentSourceSin,
        ComponentType::CurrentSourcePwl,
        ComponentType::CurrentSourcePwlFile,
        ComponentType::CurrentSourceExp,
        ComponentType::CurrentSourceSffm,
        ComponentType::CurrentSourceAm,
        ComponentType::CurrentSourcePat,
        ComponentType::CurrentSourceNoise,
        ComponentType::CurrentSourceRandom,
        ComponentType::ElectronicLoad,
        ComponentType::NpnBjt,
        ComponentType::PnpBjt,
        ComponentType::NpnBjt4,
        ComponentType::PnpBjt4,
        ComponentType::NpnBjt5,
        ComponentType::PnpBjt5,
        ComponentType::Nmos,
        ComponentType::Pmos,
        ComponentType::Njfet,
        ComponentType::Pjfet,
        ComponentType::Nmesfet,
        ComponentType::Pmesfet,
        ComponentType::NVdmos,
        ComponentType::PVdmos,
        ComponentType::NmosSoi,
        ComponentType::PmosSoi,
        ComponentType::Vcvs,
        ComponentType::Vccs,
        ComponentType::Ccvs,
        ComponentType::Cccs,
        ComponentType::OpAmp,
        ComponentType::BehavioralSource,
        ComponentType::VSwitch,
        ComponentType::ISwitch,
        ComponentType::GenericSwitch,
        ComponentType::TransmissionLine,
        ComponentType::LossyTransmissionLine,
        ComponentType::CoupledTransmissionLine,
        ComponentType::RfPort,
        ComponentType::LoopProbe,
        ComponentType::DiffLoopProbe,
        ComponentType::Memristor,
        ComponentType::CoupledInductor,
        ComponentType::CellInstance,
        ComponentType::Ground,
        ComponentType::Port,
        ComponentType::XspiceGain,
        ComponentType::XspiceLimiter,
        ComponentType::XspiceIntegrator,
        ComponentType::XspiceDifferentiator,
        ComponentType::XspiceInverter,
        ComponentType::XspiceBuffer,
        ComponentType::XspiceAndGate,
        ComponentType::XspiceOrGate,
        ComponentType::XspiceNandGate,
        ComponentType::XspiceNorGate,
        ComponentType::XspiceXorGate,
        ComponentType::XspiceTristate,
        ComponentType::XspiceSummer,
        ComponentType::XspiceMultiplier,
        ComponentType::XspiceDivider,
        ComponentType::XspiceDFlipFlop,
        ComponentType::XspiceJkFlipFlop,
        ComponentType::XspiceSrLatch,
        ComponentType::XspiceAdcBridge,
        ComponentType::XspiceDacBridge,
    ];

    /// The static terminal tables must stay consistent with the declared
    /// symbol dimensions and terminal counts.
    #[test]
    fn terminal_tables_match_symbol_dimensions() {
        for kind in ALL_TYPES {
            let offsets = kind.terminal_offsets();
            assert_eq!(
                offsets.len(),
                kind.terminal_count(),
                "{kind:?}: table length vs terminal_count"
            );

            let (w, h) = kind.symbol_dimensions();
            let (hw, hh) = (w / 2, h / 2);
            for (name, offset) in offsets {
                assert!(
                    offset.x.abs() <= hw && offset.y.abs() <= hh,
                    "{kind:?} terminal {name}: offset {offset:?} outside (+/-{hw}, +/-{hh})"
                );
                // Terminals sit on the symbol boundary, never inside corners.
                assert!(
                    offset.x.abs() == hw || offset.y.abs() == hh || offset.x.abs() == hw - 10,
                    "{kind:?} terminal {name}: offset {offset:?} floats inside the symbol"
                );
            }
        }
    }

    #[test]
    fn a_mosfets_bulk_is_its_fourth_card_node() {
        let bulk = ALL_TYPES
            .iter()
            .filter_map(|kind| Some((*kind, kind.bulk_terminal()?)))
            .collect::<Vec<_>>();
        assert_eq!(
            bulk,
            [
                (ComponentType::Nmos, "B"),
                (ComponentType::Pmos, "B"),
                (ComponentType::NVdmos, "B"),
                (ComponentType::PVdmos, "B"),
                (ComponentType::NmosSoi, "E"),
                (ComponentType::PmosSoi, "E"),
            ]
        );
    }
}
