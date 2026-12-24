//! A Gummel-Poon transistor evaluated for the load of a transient.
//!
//! [`Bjt::update_mna`] works out every branch of either bipolar model with
//! its slopes against twelve states. A transistor whose lead resistances are
//! resistors of the circuit has four terminals and three junctions: what it
//! carries and stores follows from the voltages across those three. Here one
//! evaluation gives all of it, by the same equations, with what depends on the
//! card alone worked out once.
//!
//! The junction voltages are limited, and the iterate judged, by the functions
//! that serve [`Bjt::update_mna`].

use super::{Bjt, NonlinearConvergenceCriteria};
use super::{
    BjtLinearization, BjtSubstrateTopology, EXT_B, EXT_C, EXT_E, EXT_S, EXTERNAL_DIM, IDX_VBI,
    IDX_VCI, IDX_VEI, IDX_VSI, INTERNAL_DIM, LegacyCurrent, MnaTerminalRows,
};
use crate::{NodeId, Value};

/// A junction that conducts `saturation * (exp(v / thermal) - 1)` down to
/// three thermal voltages of reverse bias, and saturates by a cubic law below.
#[derive(Debug, Clone, Copy)]
struct Conduction {
    /// Zero where the card has no such current.
    saturation: Value,
    thermal: Value,
}

impl Conduction {
    /// None where the current would lose range on the way.
    fn of(bjt: &Bjt, kind: LegacyCurrent, saturation: Value, emission: Value) -> Option<Self> {
        if bjt.legacy_current_scale(kind).is_some() {
            return None;
        }
        let thermal = bjt.legacy_junction_emission(kind, emission) * bjt.vt;
        if !(saturation.is_finite() && saturation > 0.0 && thermal.is_finite() && thermal > 0.0) {
            // As `Bjt::diode_iv_with_is` has it.
            return Some(Self {
                saturation: 0.0,
                thermal: 1.0,
            });
        }
        let ordinary = 1e-200..1e200;
        (ordinary.contains(&saturation) && ordinary.contains(&thermal)).then_some(Self {
            saturation,
            thermal,
        })
    }

    /// The current at `v`, and its slope: those of `Bjt::diode_iv_with_is`.
    #[inline]
    fn at(&self, v: Value) -> (Value, Value) {
        let Self {
            saturation,
            thermal,
        } = *self;
        if saturation == 0.0 {
            return (0.0, 0.0);
        }
        if v >= -3.0 * thermal {
            let argument = v / thermal;
            let exponential = if argument <= 700.0 {
                saturation * argument.exp()
            } else {
                // The exponential alone would leave the range first.
                crate::numerics::scaled_exp_product(&[saturation], &[], argument)
            };
            let current = if argument.abs() < 0.5 {
                saturation * argument.exp_m1()
            } else {
                exponential - saturation
            };
            return (current, exponential / thermal);
        }
        let inverse = 1.0 / v;
        let ratio = 3.0 / std::f64::consts::E * thermal * inverse;
        let cube = ratio * ratio * ratio;
        (
            -saturation * (1.0 + cube),
            3.0 * saturation * cube * inverse,
        )
    }
}

/// The depletion charge of a junction and its capacitance, both of a unit of
/// zero-bias capacitance: [`Bjt::vbic_depletion_charge_and_derivative`]
/// without smoothing.
#[derive(Debug, Clone, Copy)]
struct Depletion {
    potential: Value,
    grading: Value,
    /// `1 - grading`, and the potential divided by it.
    exponent: Value,
    scale: Value,
    /// Where the capacitance goes on along its tangent, the charge there, and
    /// the factors of the tangent.
    join: Value,
    at_join: Value,
    beside: Value,
    gain: Value,
}

impl Depletion {
    /// None where the general law must serve.
    fn of(potential: Value, grading: Value, coefficient: Value) -> Option<Self> {
        let potential = potential.max(1e-12);
        let coefficient = coefficient.clamp(0.0, 0.999_999);
        let exponent = 1.0 - grading;
        let beside = (1.0 - coefficient).max(1e-18);
        let join = potential * coefficient;
        let depletion = Self {
            potential,
            grading,
            exponent,
            scale: potential / exponent,
            join,
            at_join: Bjt::depletion_charge_base(potential, grading, join),
            beside,
            gain: beside.powf(-1.0 - grading),
        };
        (exponent.abs() > 1e-3
            && grading >= 0.0
            && [
                potential,
                depletion.scale,
                depletion.at_join,
                depletion.gain,
            ]
            .iter()
            .all(|value| value.is_finite()))
        .then_some(depletion)
    }

    /// The charge at `v`, and the capacitance.
    #[inline]
    fn at(&self, v: Value) -> (Value, Value) {
        let beyond = v - self.join;
        if beyond > 0.0 {
            let rise = self.grading * beyond / self.potential;
            return (
                self.at_join + beyond * (self.beside + 0.5 * rise) * self.gain,
                self.gain * (self.beside + rise),
            );
        }
        // The capacitance is the power -grading of 1 - v/potential, the charge
        // the integral of that. Near zero bias either subtraction would leave
        // the rounding of one instead of the small difference.
        let ratio = -v / self.potential;
        let base = 1.0 + ratio;
        let logarithm = if ratio.abs() < 0.25 {
            ratio.ln_1p()
        } else {
            base.ln()
        };
        let argument = self.exponent * logarithm;
        let growth = if argument.abs() < 0.25 {
            argument.exp_m1()
        } else {
            argument.exp() - 1.0
        };
        (-self.scale * growth, (1.0 + growth) / base)
    }
}

/// How the forward transit time rises with the bias.
#[derive(Debug, Clone, Copy)]
struct TransitRise {
    /// XTF, and one over 1.44 times VTF, or zero without VTF.
    factor: Value,
    per_voltage: Value,
    /// Whether ITF makes it follow the current.
    follows_current: bool,
}

/// What a card has of a transistor that [`Bjt::load_junctions`] serves.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct GummelPoonCard {
    polarity: Value,
    /// Whether the substrate junction joins the base, not the collector, and
    /// the sign its own voltage has from the terminal it joins.
    lateral: bool,
    substrate_polarity: Value,
    /// The forward transport and the base's leakage, across the base-emitter
    /// junction.
    forward: Conduction,
    base_leakage: Conduction,
    /// The reverse transport and the collector's leakages, across the
    /// base-collector junction.
    reverse: Conduction,
    collector_leakages: [Conduction; 2],
    substrate: Conduction,
    /// The conductance at which the currents across a junction go on along
    /// their tangents, where the dialect has one.
    steepest: Value,
    per_forward_gain: Value,
    per_reverse_gain: Value,
    /// The Early voltages, without one infinite, and one over each.
    var: Value,
    vaf: Value,
    per_var: Value,
    per_vaf: Value,
    /// One over each knee current, zero without one.
    per_ikf: Value,
    per_ikr: Value,
    /// NKF, where the card has it.
    rolloff: Option<Value>,
    emitter_depletion: Depletion,
    collector_depletion: Depletion,
    substrate_depletion: Depletion,
    cje: Value,
    cbeo: Value,
    cjc: Value,
    cbco: Value,
    /// The part of CJC between the collector and the base's lead.
    cjc_outside: Value,
    cjs: Value,
    tf: Value,
    transit_rise: Option<TransitRise>,
    tr: Value,
    /// The limiter's thermal and critical voltages, where junctions are
    /// limited.
    limiter: Option<[Value; 3]>,
    /// The base's lead, where that part of CJC joins it past a base
    /// resistance.
    outside_base: Option<NodeId>,
    /// Which of [`JunctionLoad::charges`] there are. One with both its ends on
    /// one node is none.
    stores: [bool; GUMMEL_POON_CHARGES],
}

impl GummelPoonCard {
    /// The base's lead, where a charge joins it to the collector past a base
    /// resistance.
    pub fn lead(&self) -> Option<NodeId> {
        self.outside_base
    }

    /// Whether the substrate's junction joins the base, not the collector.
    pub fn is_lateral(&self) -> bool {
        self.lateral
    }

    /// Which of [`JunctionLoad::charges`] the transistor has.
    pub fn stores(&self) -> [bool; GUMMEL_POON_CHARGES] {
        self.stores
    }

    /// Whether the substrate conducts or stores anything.
    pub fn has_substrate(&self, bjt: &Bjt) -> bool {
        self.cjs != 0.0 || self.substrate.saturation != 0.0 || bjt.nonlinear_branch_gmin() != 0.0
    }
}

/// The charges of a transistor, in the order this file lists them.
#[doc(hidden)]
pub const GUMMEL_POON_CHARGES: usize = 4;

/// What a transistor carries and stores where its limiter put it.
#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct JunctionLoad {
    /// Of the base-emitter and the base-collector voltage and of that from
    /// the substrate's junction to the substrate, how far the iterate is from
    /// where the transistor was evaluated.
    pub offsets: [Value; 3],
    /// What flows into the collector and the base, without the substrate's,
    /// and how that rises with the first two of those voltages.
    pub collector: Value,
    pub collector_slopes: [Value; 2],
    pub base: Value,
    pub base_slopes: [Value; 2],
    /// The same of the emitter, whose current is minus the sum of theirs.
    pub emitter: Value,
    pub emitter_slopes: [Value; 2],
    /// What flows from the substrate into the terminal its junction joins, and
    /// the conductance.
    pub substrate: Value,
    pub substrate_conductance: Value,
    /// The charge from the base to the emitter, from the base to the
    /// collector, from the base's lead to the collector, and from the terminal
    /// the substrate's junction joins to the substrate.
    pub charges: [Value; GUMMEL_POON_CHARGES],
    /// How each rises with its own voltage.
    pub capacitances: [Value; GUMMEL_POON_CHARGES],
    /// How the first rises with the base-collector voltage.
    pub transcapacitance: Value,
    /// Whether the transistor was evaluated at the iterate itself.
    pub unlimited: bool,
    /// Whether it carries what its last linearization said it would, where that
    /// was to be judged.
    pub foretold: bool,
    /// Whether it has converged as well.
    pub converged: bool,
}

/// Where [`Bjt::load_junctions`] finds a transistor and what it takes the
/// place of there. What the iterate before has left is not part of it: only
/// the evaluation that writes it anew reads it.
#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct JunctionStand {
    terminals: [Value; EXTERNAL_DIM],
    currents: [Value; EXTERNAL_DIM],
    linearization: BjtLinearization,
    limited: bool,
    initial_junction_pending: bool,
    iterated: bool,
}

/// The currents across the junctions at a bias, before the polarity.
struct Transport {
    ifi: Value,
    gfi: Value,
    iri: Value,
    gri: Value,
    per_qb: Value,
    qb: Value,
    qb_slopes: [Value; 2],
}

impl Bjt {
    /// What [`Self::load_junctions`] needs of this transistor's card, or None
    /// where it must not serve the transistor: one of another model, one with
    /// a private node or a delayed transport, and a card whose currents or
    /// charges would lose range.
    #[doc(hidden)]
    pub fn gummel_poon_card(&self) -> Option<GummelPoonCard> {
        if !self.uses_legacy_gummel_poon()
            || !self.mna_promoted()
            || self.xyce_compatibility
            || self.mna_has_private_internal_nodes()
            || self.thermal_model_enabled()
            || self.nominal_excess_phase_delay() != 0.0
            || self.td > 0.0
            || self.avc1 > 0.0
            || self.isp > 0.0
            || self.legacy_quasi_saturation().is_some()
        {
            return None;
        }
        let junctions = self.legacy_junction_params.as_deref();
        let (substrate_current, substrate_emission) = junctions.map_or((0.0, 1.0), |junctions| {
            (
                junctions.substrate_current,
                junctions.substrate_emission.unwrap_or(1.0),
            )
        });
        let early = |voltage: Value| {
            if voltage > 0.0 {
                voltage
            } else {
                Value::INFINITY
            }
        };
        let (var, vaf) = (early(self.var), early(self.vaf));
        // `legacy_transport_charge_state` divides by any positive knee.
        let per_knee = |knee: Value| if knee > 0.0 { 1.0 / knee } else { 0.0 };
        let lateral = self.effective_substrate_topology() == BjtSubstrateTopology::Lateral;
        let cjc = self.cjc * self.xcjc;
        let outside_base = self.legacy_external_bc_charge_nodes().map(|[base, _]| base);
        let [collector, base, emitter, substrate] = self.external_terminal_nodes();
        let joined = if lateral { base } else { collector };
        let card = GummelPoonCard {
            polarity: self.polarity(),
            lateral,
            substrate_polarity: -self.polarity()
                * self.effective_substrate_topology().ngspice_sign(),
            forward: Conduction::of(self, LegacyCurrent::Forward, self.is, self.nf)?,
            base_leakage: Conduction::of(self, LegacyCurrent::BaseLeakage, self.iben, self.nen)?,
            reverse: Conduction::of(
                self,
                LegacyCurrent::Reverse,
                self.legacy_reverse_saturation_current(),
                self.nr,
            )?,
            collector_leakages: [
                Conduction::of(
                    self,
                    LegacyCurrent::CollectorIdealLeakage,
                    self.ibci,
                    self.nci,
                )?,
                Conduction::of(self, LegacyCurrent::CollectorLeakage, self.ibcn, self.ncn)?,
            ],
            substrate: Conduction::of(
                self,
                LegacyCurrent::Substrate,
                substrate_current,
                substrate_emission,
            )?,
            steepest: self
                .qspice_junction_conductance_limit(LegacyCurrent::Forward)
                .unwrap_or(Value::INFINITY),
            per_forward_gain: 1.0 / self.bf.max(1e-18),
            per_reverse_gain: 1.0 / self.br.max(1e-18),
            var,
            vaf,
            per_var: 1.0 / var,
            per_vaf: 1.0 / vaf,
            per_ikf: per_knee(self.ikf),
            per_ikr: per_knee(self.ikr),
            rolloff: self.nkf_given.then(|| self.nkf.clamp(1e-12, 1.0)),
            emitter_depletion: Depletion::of(self.vje, self.mje, self.fc)?,
            collector_depletion: Depletion::of(self.vjc, self.mjc, self.fc)?,
            substrate_depletion: Depletion::of(self.ps, self.ms, 0.0)?,
            cje: self.cje,
            cbeo: self.cbeo,
            cjc,
            cbco: self.cbco,
            cjc_outside: self.cjc - cjc,
            cjs: self.cjcp,
            tf: self.tf,
            transit_rise: (self.tf != 0.0 && self.xtf != 0.0).then(|| TransitRise {
                factor: self.xtf,
                per_voltage: if self.vtf > 0.0 {
                    1.0 / (self.vtf * 1.44)
                } else {
                    0.0
                },
                follows_current: self.itf > 0.0,
            }),
            tr: self.tr,
            limiter: self.uses_legacy_junction_limiting().then(|| {
                let (thermal, critical, of_substrate) = self.legacy_limiting_parameters(0.0);
                [thermal, critical, of_substrate]
            }),
            outside_base,
            stores: [
                base != emitter && (self.tf != 0.0 || self.cje != 0.0 || self.cbeo != 0.0),
                base != collector && (self.tr != 0.0 || cjc != 0.0 || self.cbco != 0.0),
                outside_base.unwrap_or(base) != collector && self.cjc - cjc != 0.0,
                joined != substrate && self.cjcp != 0.0,
            ],
        };
        [
            card.per_forward_gain,
            card.per_reverse_gain,
            card.per_var,
            card.per_vaf,
            card.per_ikf,
            card.per_ikr,
        ]
        .iter()
        .all(|value| value.is_finite())
        .then_some(card)
    }

    /// Move the transistor to `solution`, as [`Self::update_mna`] does, and
    /// take what it carries and stores there. `criteria` has it judge whether
    /// it has converged. `card` is its [`Self::gummel_poon_card`].
    #[doc(hidden)]
    pub fn load_junctions(
        &mut self,
        card: &GummelPoonCard,
        solution: &[Value],
        criteria: Option<NonlinearConvergenceCriteria>,
    ) -> JunctionLoad {
        let raw = self.external_terminal_voltages(solution);
        let at = self.limited_terminals(card, raw);
        self.remember_mna_iteration();
        self.legacy_initial_junction_pending = false;

        let p = card.polarity;
        let joined = if card.lateral { EXT_B } else { EXT_C };
        let across = |nodes: [Value; EXTERNAL_DIM]| {
            [
                nodes[EXT_B] - nodes[EXT_E],
                nodes[EXT_B] - nodes[EXT_C],
                nodes[joined] - nodes[EXT_S],
            ]
        };
        let [vbe, vbc, vjs] = across(at);
        let unlimited = at.map(Value::to_bits) == raw.map(Value::to_bits);
        let mut load = JunctionLoad {
            unlimited,
            ..JunctionLoad::default()
        };
        if !unlimited {
            for ((offset, raw), at) in load
                .offsets
                .iter_mut()
                .zip(across(raw))
                .zip([vbe, vbc, vjs])
            {
                *offset = raw - at;
            }
        }

        let (vbe_eff, vbc_eff) = (p * vbe, p * vbc);
        let gmin = self.nonlinear_branch_gmin();
        let [(ifi, gfi), (iben, gben)] =
            self.across_emitter(card, vbe_eff, [card.forward, card.base_leakage]);
        let [(iri, gri), (ibci, gbci), (ibcn, gbcn)] = self.across_collector(card, vbc_eff);
        let transport = card.transport([ifi, gfi, iri, gri], vbe_eff, vbc_eff);
        let Transport {
            per_qb,
            qb,
            qb_slopes: [dqb_dvbe, dqb_dvbc],
            ..
        } = transport;

        // What the transport carries from the collector to the emitter.
        let net = (ifi - iri) * per_qb;
        let net_slopes = [
            (gfi - net * dqb_dvbe) * per_qb,
            (-gri - net * dqb_dvbc) * per_qb,
        ];
        // What the junctions take from the base.
        let from_base_to_emitter = ifi * card.per_forward_gain + iben + gmin * vbe_eff;
        let emitter_conductance = gfi * card.per_forward_gain + gben + gmin;
        let from_base_to_collector = ibci + ibcn + iri * card.per_reverse_gain + gmin * vbc_eff;
        let collector_conductance = gbci + gbcn + gri * card.per_reverse_gain + gmin;
        load.collector = p * (net - from_base_to_collector);
        load.collector_slopes = [net_slopes[0], net_slopes[1] - collector_conductance];
        load.base = p * (from_base_to_emitter + from_base_to_collector);
        load.base_slopes = [emitter_conductance, collector_conductance];
        load.emitter = -p * (net + from_base_to_emitter);
        load.emitter_slopes = [-(net_slopes[0] + emitter_conductance), -net_slopes[1]];
        // The substrate's junction conducts towards the terminal it joins.
        let vsub_eff = card.substrate_polarity * vjs;
        let (isub, gsub) = card.substrate.at(vsub_eff);
        load.substrate = -gmin * vjs - card.substrate_polarity * isub;
        load.substrate_conductance = gmin + gsub;

        card.store(
            &mut load,
            self,
            &transport,
            [vbe, vbc],
            [vbe_eff, vbc_eff, vsub_eff],
        );
        if card.outside_base.is_some() {
            card.store_outside(&mut load, self, solution);
        }

        self.stand_at(at);
        self.intrinsic_linearization = BjtLinearization {
            ic: load.collector,
            ib: load.base,
            dic_dvbe: load.collector_slopes[0],
            dic_dvbc: load.collector_slopes[1],
            dic_dvrth: 0.0,
            dib_dvbe: load.base_slopes[0],
            dib_dvbc: load.base_slopes[1],
            dib_dvrth: 0.0,
            qb,
            dqb_dvbe: p * dqb_dvbe,
            dqb_dvbc: p * dqb_dvbc,
            dqb_dvrth: 0.0,
        };
        self.ie = load.emitter;
        let (from_collector, from_base) = if card.lateral {
            (0.0, load.substrate)
        } else {
            (load.substrate, 0.0)
        };
        self.ic = load.collector - from_collector;
        self.ib = load.base - from_base;
        self.isub = load.substrate;
        self.drop_mna_evaluation();
        self.mna_loaded = true;
        load.foretold = criteria.is_some_and(|criteria| self.follows_linearization(criteria));
        load.converged = load.foretold
            && criteria.is_some_and(|criteria| self.legacy_bjt_is_converged(criteria));
        load
    }

    /// Where the transistor stands, for [`Self::return_to`].
    #[doc(hidden)]
    pub fn stand(&self) -> JunctionStand {
        JunctionStand {
            terminals: self.eval_anchor,
            currents: [self.ic, self.ib, self.ie, self.isub],
            linearization: self.intrinsic_linearization,
            limited: self.legacy_junction_limited,
            initial_junction_pending: self.legacy_initial_junction_pending,
            iterated: self.has_mna_iterate(),
        }
    }

    /// Have a transistor that [`Self::load_junctions`] has moved stand where
    /// it stood before.
    #[doc(hidden)]
    pub fn return_to(&mut self, stand: &JunctionStand) {
        self.stand_at(stand.terminals);
        [self.ic, self.ib, self.ie, self.isub] = stand.currents;
        self.intrinsic_linearization = stand.linearization;
        self.legacy_junction_limited = stand.limited;
        self.legacy_initial_junction_pending = stand.initial_junction_pending;
        self.drop_mna_evaluation();
        self.mna_loaded = stand.iterated;
    }

    /// Take the terminals' voltages for those of the nodes inside, too.
    fn stand_at(&mut self, terminals: [Value; EXTERNAL_DIM]) {
        let [vc, vb, ve, vs] = terminals;
        [self.vc_ext, self.vb_ext, self.ve_ext, self.vs_ext] = terminals;
        self.eval_anchor = terminals;
        (self.vcx, self.vci, self.vbp) = (vc, vc, vc);
        (self.vbx, self.vbi, self.vei, self.vsi) = (vb, vb, ve, vs);
        self.vrth = 0.0;
        (self.vbe, self.vbc) = (vb - ve, vb - vc);
    }

    /// Forget the branches of the last evaluation, and what was made of them.
    fn drop_mna_evaluation(&mut self) {
        self.mna_eval = None;
        self.mna_terminal_rows = MnaTerminalRows(None);
        self.mna_eval_at_state = false;
        self.mna_dissipation_drops = None;
        self.mna_limited_from.set(None);
        self.mna_charge_cache_valid.set(false);
        self.reduced_linearization_cache_valid.set(false);
        self.charge_snapshot_cache_valid.set(false);
    }

    /// Whether the transistor stands at an iterate, which the next is limited
    /// against.
    #[inline]
    pub(super) fn has_mna_iterate(&self) -> bool {
        self.mna_eval.is_some() || self.mna_loaded
    }

    /// This transistor with the branches of its evaluation, which
    /// [`Self::load_junctions`] leaves out.
    #[cold]
    pub(super) fn with_mna_evaluation(&self) -> Box<Self> {
        let mut whole = Box::new(self.clone());
        whole.evaluate_mna_bias(
            self.eval_anchor,
            [
                self.vcx, self.vci, self.vbx, self.vbi, self.vei, self.vbp, self.vsi, self.vrth,
            ],
            [self.vxf1, self.vxf2],
            self.mna_rbi_current,
        );
        whole
    }

    /// Where the limiter puts the terminals of a transistor whose solution is
    /// at `raw`.
    #[inline]
    fn limited_terminals(
        &mut self,
        card: &GummelPoonCard,
        raw: [Value; EXTERNAL_DIM],
    ) -> [Value; EXTERNAL_DIM] {
        self.legacy_junction_limited = false;
        let iterated = self.has_mna_iterate();
        if let (Some([thermal, critical, of_substrate]), true) = (card.limiter, iterated) {
            let p = card.polarity;
            let across = |[vc, vb, ve, vs]: [Value; EXTERNAL_DIM]| {
                [
                    p * (vb - ve),
                    p * (vb - vc),
                    if card.lateral {
                        p * (vb - vs)
                    } else {
                        p * (vs - vc)
                    },
                ]
            };
            let new = across(raw);
            let old = across([self.vci, self.vbi, self.vei, self.vsi]);
            let moves = (new.iter().zip(old))
                .zip([critical, critical, of_substrate])
                .any(|((&new, old), critical)| {
                    let limited = Self::limit_junction_voltage(new, old, thermal, critical);
                    limited.to_bits() != new.to_bits()
                });
            if !moves {
                return raw;
            }
        } else if card.limiter.is_none() && (iterated || !self.initial_off) {
            return raw;
        }
        self.project_limited_terminals(raw, iterated)
    }

    /// The part of [`Self::limited_terminals`] for a junction that moved.
    #[cold]
    fn project_limited_terminals(
        &mut self,
        raw: [Value; EXTERNAL_DIM],
        iterated: bool,
    ) -> [Value; EXTERNAL_DIM] {
        let [vc, vb, ve, vs] = raw;
        let before: [Value; INTERNAL_DIM] = [vc, vc, vb, vb, ve, vc, vs, 0.0];
        let state = self.limit_legacy_terminal_state_against_iterate(
            self.intrinsic_state_from_internal_vector(before),
            iterated,
        );
        let mut after = before;
        (after[IDX_VCI], after[IDX_VBI]) = (state.vci, state.vbi);
        (after[IDX_VEI], after[IDX_VSI]) = (state.vei, state.vsi);
        let before = self.legacy_nonlinear_branch_voltages(before);
        let across = self.legacy_nonlinear_branch_voltages(after);
        self.legacy_junction_limited = (before.vbe - across.vbe).abs() > 1e-12
            || (before.vbc - across.vbc).abs() > 1e-12
            || (before.vsub - across.vsub).abs() > 1e-12;
        [
            after[IDX_VCI],
            after[IDX_VBI],
            after[IDX_VEI],
            after[IDX_VSI],
        ]
    }

    /// Two currents across the base-emitter junction at `v`, with their
    /// slopes.
    #[inline]
    fn across_emitter(
        &self,
        card: &GummelPoonCard,
        v: Value,
        laws: [Conduction; 2],
    ) -> [(Value, Value); 2] {
        let carried = laws.map(|law| law.at(v));
        if v > 0.0 && carried[0].1 + carried[1].1 > card.steepest {
            return [
                self.legacy_junction_iv(LegacyCurrent::Forward, self.is, v, self.nf),
                self.legacy_junction_iv(LegacyCurrent::BaseLeakage, self.iben, v, self.nen),
            ];
        }
        carried
    }

    /// The reverse transport and the collector's two leakages at `v` across
    /// the base-collector junction, with their slopes.
    #[inline]
    fn across_collector(&self, card: &GummelPoonCard, v: Value) -> [(Value, Value); 3] {
        let [ideal, leakage] = card.collector_leakages;
        let carried = [card.reverse, ideal, leakage].map(|law| law.at(v));
        if v > 0.0 && carried[0].1 + carried[1].1 + carried[2].1 > card.steepest {
            let saturation = self.legacy_reverse_saturation_current();
            return [
                self.legacy_junction_iv(LegacyCurrent::Reverse, saturation, v, self.nr),
                self.legacy_junction_iv(
                    LegacyCurrent::CollectorIdealLeakage,
                    self.ibci,
                    v,
                    self.nci,
                ),
                self.legacy_junction_iv(LegacyCurrent::CollectorLeakage, self.ibcn, v, self.ncn),
            ];
        }
        carried
    }
}

impl GummelPoonCard {
    /// The base charge at a bias where the junctions carry the transport
    /// currents `[ifi, gfi, iri, gri]`: `Bjt::legacy_transport_charge_state`.
    #[inline]
    fn transport(
        &self,
        [ifi, gfi, iri, gri]: [Value; 4],
        vbe_eff: Value,
        vbc_eff: Value,
    ) -> Transport {
        let inverse = 1.0 - vbe_eff * self.per_var - vbc_eff * self.per_vaf;
        // Far above the floor the smooth one is the value itself.
        let (inverse, slope) = if inverse > 0.25 {
            (inverse, 1.0)
        } else {
            // It magnifies the rounding of what it is given.
            let inverse = 1.0 - vbe_eff / self.var - vbc_eff / self.vaf;
            Bjt::smooth_positive_floor(inverse, 1e-9)
        };
        let q1 = 1.0 / inverse.max(1e-18);
        let of_early = slope * q1 * q1;
        let q1_slopes = [of_early * self.per_var, of_early * self.per_vaf];
        let (qb, qb_slopes) = if self.per_ikf == 0.0 && self.per_ikr == 0.0 {
            (q1.max(1e-12), q1_slopes)
        } else {
            let q2 = ifi * self.per_ikf + iri * self.per_ikr;
            let argument = (1.0 + 4.0 * q2).max(0.0);
            let (term, rise) = match self.rolloff {
                _ if argument <= 0.0 => (1.0, 0.0),
                Some(power) => {
                    let term = argument.powf(power).max(1e-18);
                    (term, 4.0 * power * term / argument)
                }
                None => {
                    let term = argument.sqrt().max(1e-18);
                    (term, 2.0 / term)
                }
            };
            let half = 0.5 * (1.0 + term);
            let of_knee = 0.5 * q1 * rise;
            (
                (q1 * half).max(1e-12),
                [
                    half * q1_slopes[0] + of_knee * (gfi * self.per_ikf),
                    half * q1_slopes[1] + of_knee * (gri * self.per_ikr),
                ],
            )
        };
        Transport {
            ifi,
            gfi,
            iri,
            gri,
            per_qb: 1.0 / qb,
            qb,
            qb_slopes,
        }
    }

    /// The charges and capacitances at a bias, as
    /// `Bjt::legacy_transient_charge_state_from` has them.
    #[inline]
    fn store(
        &self,
        load: &mut JunctionLoad,
        bjt: &Bjt,
        transport: &Transport,
        [vbe, vbc]: [Value; 2],
        [vbe_eff, vbc_eff, vsub_eff]: [Value; 3],
    ) {
        let p = self.polarity;
        let [of_emitter, of_collector, outside, of_substrate] = self.stores;
        if of_emitter {
            let (mut charge, mut capacitance) = (0.0, 0.0);
            if self.tf != 0.0 {
                let [current, slope, by_collector] = if vbe_eff > 0.0 {
                    self.forward_diffusion(bjt, transport, vbc_eff)
                } else {
                    [transport.ifi, transport.gfi, 0.0]
                };
                charge = self.tf * current;
                capacitance = self.tf * slope;
                load.transcapacitance = self.tf * by_collector;
            }
            if self.cje != 0.0 {
                let (depletion, of_depletion) = self.emitter_depletion.at(vbe_eff);
                charge += self.cje * depletion;
                capacitance += self.cje * of_depletion;
            }
            load.charges[0] = p * charge + self.cbeo * vbe;
            load.capacitances[0] = capacitance + self.cbeo;
        }
        let outside = outside && self.outside_base.is_none();
        if outside || (of_collector && self.cjc != 0.0) {
            let (depletion, of_depletion) = self.collector_depletion.at(vbc_eff);
            if outside {
                load.charges[2] = p * (self.cjc_outside * depletion);
                load.capacitances[2] = self.cjc_outside * of_depletion;
            }
            if of_collector {
                load.charges[1] = self.cjc * depletion;
                load.capacitances[1] = self.cjc * of_depletion;
            }
        }
        if of_collector {
            load.charges[1] = p * (self.tr * transport.iri + load.charges[1]) + self.cbco * vbc;
            load.capacitances[1] += self.tr * transport.gri + self.cbco;
        }
        if of_substrate {
            let (depletion, of_depletion) = self.substrate_depletion.at(vsub_eff);
            load.charges[3] = self.substrate_polarity * (self.cjs * depletion);
            load.capacitances[3] = self.cjs * of_depletion;
        }
    }

    /// The current whose charge the forward transit time holds under forward
    /// bias, and its slopes by the two junction voltages.
    #[inline]
    fn forward_diffusion(&self, bjt: &Bjt, transport: &Transport, vbc_eff: Value) -> [Value; 3] {
        let (mut rise, mut slope_rise, mut by_collector) = (0.0, 0.0, 0.0);
        if let Some(law) = self.transit_rise {
            rise = law.factor;
            if law.per_voltage != 0.0 {
                rise *= Bjt::limited_exp(vbc_eff * law.per_voltage).0;
            }
            slope_rise = rise;
            if law.follows_current {
                let part = bjt.legacy_transit_current_fraction(transport.ifi);
                rise *= part * part;
                slope_rise = rise * (3.0 - part - part);
            }
            by_collector = transport.ifi * rise * law.per_voltage;
        }
        let per_qb = transport.per_qb;
        let [dqb_dvbe, dqb_dvbc] = transport.qb_slopes;
        let current = transport.ifi * (1.0 + rise) * per_qb;
        [
            current,
            (transport.gfi * (1.0 + slope_rise) - current * dqb_dvbe) * per_qb,
            (by_collector - current * dqb_dvbc) * per_qb,
        ]
    }

    /// The charge from the base's lead to the collector, past the resistance
    /// between the lead and the base: `Bjt::legacy_external_bc_charge`.
    fn store_outside(&self, load: &mut JunctionLoad, bjt: &Bjt, solution: &[Value]) {
        let Some(base) = self.outside_base else {
            return;
        };
        if !self.stores[2] {
            return;
        }
        let voltage =
            Bjt::node_voltage(solution, base) - Bjt::node_voltage(solution, bjt.node_collector);
        let (depletion, of_depletion) = self.collector_depletion.at(self.polarity * voltage);
        load.charges[2] = self.polarity * self.cjc_outside * depletion;
        load.capacitances[2] = self.cjc_outside * of_depletion;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::semiconductor::bjt::{BjtType, IDX_VBP, IDX_VBX, IDX_VCX};
    use crate::device::traits::NonlinearDevice;

    /// The nodes of the transistors below: collector, base, emitter,
    /// substrate, and the base's lead.
    const NODES: usize = 5;

    fn transistor(kind: BjtType, params: &[(&str, Value)], lead: bool) -> Bjt {
        joined_transistor(kind, params, lead, if lead { 5 } else { 2 })
    }

    fn joined_transistor(kind: BjtType, params: &[(&str, Value)], lead: bool, base: NodeId) -> Bjt {
        let params = params
            .iter()
            .map(|&(name, value)| (name.to_owned(), value))
            .collect();
        let mut bjt = match kind {
            BjtType::Npn => Bjt::new_npn("q".into(), 1, base, 3),
            BjtType::Pnp => Bjt::new_pnp("q".into(), 1, base, 3),
        }
        .with_params(&params);
        bjt.set_substrate_node(4);
        if lead {
            bjt.externalize_legacy_base_lead(2, 100.0);
        }
        bjt.assign_mna_internal_nodes(|_| unreachable!("no node inside"));
        bjt
    }

    const PLAIN: &[(&str, Value)] = &[
        ("IS", 1e-14),
        ("BF", 200.0),
        ("VAF", 100.0),
        ("CJE", 10e-12),
        ("CJC", 4e-12),
        ("TF", 400e-12),
        ("TR", 50e-9),
    ];
    /// High injection, leakages, a bias-dependent transit time and a substrate
    /// that conducts.
    const WHOLE: &[(&str, Value)] = &[
        ("IS", 3.3e-15),
        ("BF", 120.0),
        ("BR", 4.0),
        ("NF", 1.01),
        ("NR", 0.99),
        ("VAF", 80.0),
        ("VAR", 12.0),
        ("IKF", 0.04),
        ("IKR", 0.01),
        ("ISE", 2e-13),
        ("NE", 1.6),
        ("ISC", 4e-13),
        ("NC", 1.8),
        ("CJE", 8e-12),
        ("VJE", 0.7),
        ("MJE", 0.35),
        ("CJC", 5e-12),
        ("VJC", 0.6),
        ("MJC", 0.4),
        ("XCJC", 0.6),
        ("FC", 0.6),
        ("TF", 300e-12),
        ("XTF", 3.0),
        ("VTF", 4.0),
        ("ITF", 0.06),
        ("TR", 20e-9),
        ("CJS", 2e-12),
        ("VJS", 0.5),
        ("MJS", 0.3),
        ("ISS", 1e-16),
        ("NS", 1.1),
    ];
    const ROLLOFF: &[(&str, Value)] = &[
        ("IS", 1e-15),
        ("BF", 80.0),
        ("IKF", 0.01),
        ("NKF", 0.6),
        ("CJC", 3e-12),
        ("CJS", 1e-12),
        ("MJS", 0.0),
        ("TF", 1e-10),
        ("XTF", 2.0),
    ];
    /// No charge but a leakage's.
    const STATIC: &[(&str, Value)] = &[("IS", 1e-16), ("BF", 50.0), ("VAR", 3.0)];

    /// The devices the two ways are compared on.
    fn transistors() -> Vec<Bjt> {
        let mut all = Vec::new();
        for kind in [BjtType::Npn, BjtType::Pnp] {
            for params in [PLAIN, WHOLE, ROLLOFF, STATIC] {
                for lead in [false, true] {
                    for (gmin, limiting) in [(1e-12, true), (0.0, false)] {
                        let mut bjt = transistor(kind, params, lead);
                        bjt.set_junction_gmin(gmin);
                        bjt.set_voltage_limiting_enabled(limiting);
                        all.push(bjt);
                        let mut sideways = transistor(kind, params, lead);
                        sideways.substrate_topology = match kind {
                            BjtType::Npn => BjtSubstrateTopology::Lateral,
                            BjtType::Pnp => BjtSubstrateTopology::Vertical,
                        };
                        all.push(sideways);
                    }
                }
            }
        }
        // The transistor of a current mirror that makes a diode.
        all.push(joined_transistor(BjtType::Npn, WHOLE, false, 1));
        all
    }

    /// Biases a solve may pass through, among them some that repeat.
    fn iterates() -> Vec<[Value; NODES]> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as Value / (1_u64 << 53) as Value
        };
        let mut all = vec![[0.0; NODES]];
        for index in 0..400 {
            let last = all[all.len() - 1];
            let reach = [2.0, 0.05, 1e-3, 1e-9, 0.7, 5.0, 0.0][index % 7];
            all.push(last.map(|v| (v * 0.9) + reach * (2.0 * random() - 1.0)));
        }
        all
    }

    fn terminal_of(internal: usize) -> usize {
        match internal {
            IDX_VCX | IDX_VCI | IDX_VBP => EXT_C,
            IDX_VBX | IDX_VBI => EXT_B,
            IDX_VEI => EXT_E,
            _ => EXT_S,
        }
    }

    /// The slopes of a branch by the terminals.
    fn by_terminal(internal: &[Value], external: &[Value]) -> [Value; EXTERNAL_DIM] {
        let mut slopes: [Value; EXTERNAL_DIM] = external.try_into().unwrap();
        for (index, slope) in internal.iter().enumerate().take(INTERNAL_DIM - 1) {
            slopes[terminal_of(index)] += slope;
        }
        slopes
    }

    /// The slopes by the terminals of what rises by `slopes` with the
    /// base-emitter and the base-collector voltage, and by `substrate` with
    /// that across the substrate's junction.
    fn of_junctions(slopes: [Value; 2], substrate: Value, joined: usize) -> [Value; EXTERNAL_DIM] {
        let mut by = [0.0; EXTERNAL_DIM];
        by[EXT_B] += slopes[0] + slopes[1];
        by[EXT_E] -= slopes[0];
        by[EXT_C] -= slopes[1];
        by[joined] += substrate;
        by[EXT_S] -= substrate;
        by
    }

    #[track_caller]
    fn close(ours: &[Value], theirs: &[Value], what: &str) {
        close_beside(0.0, ours, theirs, what);
    }

    /// [`close`] of sums whose terms may be as large as `terms`.
    #[track_caller]
    fn close_beside(terms: Value, ours: &[Value], theirs: &[Value], what: &str) {
        let scale = (ours.iter().chain(theirs))
            .map(|value| value.abs())
            .fold(terms, Value::max);
        for (a, b) in ours.iter().zip(theirs) {
            assert!(
                a.to_bits() == b.to_bits() || (a - b).abs() <= 4e-14 * scale,
                "{what}: {ours:?} against {theirs:?}"
            );
        }
    }

    /// One evaluation gives what [`Bjt::update_mna`] makes of the same
    /// iterate: the bias its limiter chooses to the bit, whether it has
    /// converged, and every current, charge and slope but for rounding.
    #[test]
    fn the_junction_load_is_the_general_evaluation() {
        let criteria = NonlinearConvergenceCriteria::new(1e-6, 1e-12, 1e-3);
        for start in transistors() {
            let card = start.gummel_poon_card().expect("the card is served");
            let (mut whole, mut loaded) = (start.clone(), start);
            for solution in iterates() {
                whole.update(&solution);
                let load = loaded.load_junctions(&card, &solution, Some(criteria));

                assert_eq!(whole.eval_anchor, loaded.eval_anchor);
                assert_eq!(
                    whole.internal_state_vector(),
                    loaded.internal_state_vector()
                );
                assert_eq!(
                    whole.legacy_junction_limited,
                    loaded.legacy_junction_limited
                );
                assert_eq!([whole.vbe, whole.vbc], [loaded.vbe, loaded.vbc]);
                assert_eq!(
                    [whole.vbe_prev, whole.vbc_prev],
                    [loaded.vbe_prev, loaded.vbc_prev]
                );
                assert_eq!(whole.is_converged(criteria), load.converged);

                let joined = if card.lateral { EXT_B } else { EXT_C };
                let mut currents = [load.collector, load.base, load.emitter, load.substrate];
                currents[joined] -= load.substrate;
                close(
                    &currents,
                    &[whole.ic, whole.ib, whole.ie, whole.isub],
                    "currents",
                );
                close(
                    &[loaded.ic, loaded.ib, loaded.ie, loaded.isub],
                    &currents,
                    "device's currents",
                );
                let rows = whole.mna_terminal_rows.0.expect("the update summed them");
                let slopes = [
                    load.collector_slopes,
                    load.base_slopes,
                    load.emitter_slopes,
                    [0.0; 2],
                ];
                // The two transport currents and what the base charge takes from
                // each may all but cancel.
                let forward = card.forward.at(card.polarity * loaded.vbe);
                let reverse = card.reverse.at(card.polarity * loaded.vbc);
                let of_charge = whole.intrinsic_linearization;
                let tilt = (of_charge.dqb_dvbe.abs() + of_charge.dqb_dvbc.abs()) / of_charge.qb;
                let tilted = ((forward.0.abs() + reverse.0.abs()) * tilt + forward.1 + reverse.1)
                    / of_charge.qb;
                for (row, (slopes, theirs)) in slopes.into_iter().zip(rows).enumerate() {
                    let substrate = Value::from(row == joined) - Value::from(row == EXT_S);
                    close_beside(
                        tilted,
                        &of_junctions(slopes, substrate * load.substrate_conductance, joined),
                        &by_terminal(&theirs.d_internal, &theirs.d_external),
                        "slopes",
                    );
                }
                let (ours, theirs) = (
                    loaded.intrinsic_linearization,
                    whole.intrinsic_linearization,
                );
                close(
                    &[ours.qb, ours.dqb_dvbe, ours.dqb_dvbc],
                    &[theirs.qb, theirs.dqb_dvbe, theirs.dqb_dvbc],
                    "base charge",
                );

                let (branches, ..) = whole.mna_charge_state();
                for (index, branch) in [0, 2, 3, 7].into_iter().enumerate() {
                    if index == 2 && card.outside_base.is_some() {
                        let outside = whole.legacy_external_bc_charge(&solution).unwrap();
                        close(&[load.charges[2]], &[outside.charge], "outside charge");
                        close(
                            &[load.capacitances[2]],
                            &[outside.capacitance],
                            "outside slope",
                        );
                        continue;
                    }
                    close(&[load.charges[index]], &[branches[branch].charge], "charge");
                    let slopes = match index {
                        0 => {
                            of_junctions([load.capacitances[0], load.transcapacitance], 0.0, joined)
                        }
                        3 => of_junctions([0.0; 2], load.capacitances[3], joined),
                        _ => of_junctions([0.0, load.capacitances[index]], 0.0, joined),
                    };
                    close(
                        &slopes,
                        &by_terminal(&branches[branch].d_internal, &branches[branch].d_external),
                        "capacitance",
                    );
                }
            }
        }
    }

    /// A device that goes back to where it stood gives what it gave before,
    /// and one that the general evaluation takes over goes on alike.
    #[test]
    fn a_loaded_transistor_returns_and_is_taken_over() {
        for start in transistors() {
            let card = start.gummel_poon_card().unwrap();
            let mut loaded = start;
            let mut iterates = iterates();
            iterates.retain(|iterate| iterate.iter().all(|v| v.abs() < 1.5));
            for pair in iterates.windows(2) {
                loaded.load_junctions(&card, &pair[0], None);
                let stand = loaded.stand();
                let first = loaded.load_junctions(&card, &pair[1], None);
                let ahead = loaded.clone();
                loaded.return_to(&stand);
                let second = loaded.load_junctions(&card, &pair[1], None);
                assert_eq!(format!("{first:?}"), format!("{second:?}"));
                assert_eq!(ahead.eval_anchor, loaded.eval_anchor);

                let mut general = ahead.clone();
                let kept = ahead.capture_mna_checkpoint().unwrap();
                general.restore_mna_checkpoint(&kept);
                assert!(general.mna_eval.is_some() && !general.mna_loaded);
                general.update(&pair[0]);
                loaded.update(&pair[0]);
                assert_eq!(general.eval_anchor, loaded.eval_anchor);
                close(
                    &[general.ic, general.ib, general.ie, general.isub],
                    &[loaded.ic, loaded.ib, loaded.ie, loaded.isub],
                    "after the general evaluation",
                );
            }
        }
    }

    /// Cards with a part the one evaluation leaves out are refused.
    #[test]
    fn other_transistors_are_left_to_the_general_evaluation() {
        for part in [
            ("PTF", 30.0),
            ("RCO", 10.0),
            ("RB", 100.0),
            ("RC", 1.0),
            ("RE", 0.5),
        ] {
            let mut params = PLAIN.to_vec();
            params.push(part);
            let params = params
                .iter()
                .map(|&(name, value)| (name.to_owned(), value))
                .collect();
            let mut bjt = Bjt::new_npn("q".into(), 1, 2, 3).with_params(&params);
            let mut last = NODES;
            bjt.assign_mna_internal_nodes(|_| {
                last += 1;
                last
            });
            assert!(bjt.gummel_poon_card().is_none(), "{part:?}");
        }
        // A delay the circuit holds as two unknowns is one all the same.
        let mut delayed = PLAIN.to_vec();
        delayed.push(("PTF", 30.0));
        let params = (delayed.iter())
            .map(|&(name, value)| (name.to_owned(), value))
            .collect();
        let mut network = Bjt::new_npn("q".into(), 1, 2, 3).with_params(&params);
        network.carry_legacy_excess_phase_network();
        let mut last = NODES;
        network.assign_mna_internal_nodes(|_| {
            last += 1;
            last
        });
        assert!(network.carries_legacy_excess_phase_network());
        assert!(network.gummel_poon_card().is_none());
        let params = PLAIN
            .iter()
            .map(|&(name, value)| (name.to_owned(), value))
            .collect();
        let mut unpromoted = Bjt::new_npn("q".into(), 1, 2, 3).with_params(&params);
        assert!(unpromoted.gummel_poon_card().is_none());
        unpromoted.assign_mna_internal_nodes(|_| unreachable!("no node inside"));
        assert!(unpromoted.gummel_poon_card().is_some());
    }
}
