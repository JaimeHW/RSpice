//! MOSFET and FET device models
//!
//! Includes various MOSFET models (Level 1-3, BSIM3, BSIM4, VDMOS) and JFETs.
//! Also contains the shared smooth region transitions and the ngspice and Xyce FET
//! step limiters.

use crate::Value;

/// The four circuit nodes a four-terminal MOSFET attaches to. They are
/// positional in the netlist (`M<name> nd ng ns nb`) and trivial to transpose;
/// naming them makes a swapped pair a compile error rather than a device that
/// silently conducts the wrong way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MosTerminals {
    pub drain: crate::NodeId,
    pub gate: crate::NodeId,
    pub source: crate::NodeId,
    pub bulk: crate::NodeId,
}

/// ngspice `DEVlimvds`: bounds one Newton step of a drain-source voltage.
#[inline(always)]
pub(crate) fn dev_limvds<T: Lanes>(vnew: T, vold: T) -> T {
    let of = T::all;
    let rises = vold.below(vnew);
    let far = T::select(
        rises,
        vnew.min(of(3.0) * vold + of(2.0)),
        T::select(vnew.below(of(3.5)), vnew.max(of(2.0)), vnew),
    );
    let near = T::select(rises, vnew.min(of(4.0)), vnew.max(of(-0.5)));
    T::select(of(3.5).at_most(vold), far, near)
}

/// ngspice `DEVfetlim`: bounds one Newton step of a FET gate voltage around
/// the threshold `vto`.
#[inline(always)]
pub(crate) fn dev_fetlim<T: Lanes>(vnew: T, vold: T, vto: T) -> T {
    fetlim(vnew, vold, vto, (vold - vto).abs() + T::all(1.0))
}

/// Xyce's `DeviceSupport::fetlim`: ngspice's limiter with a turn-on step two
/// volts longer, half the high step plus two (N_DEV_DeviceSupport.C:309).
#[inline]
pub(crate) fn xyce_fetlim(vnew: Value, vold: Value, vto: Value) -> Value {
    fetlim(vnew, vold, vto, (vold - vto).abs() + 3.0)
}

/// Xyce's `DeviceSupport::pnjlim`, the original SPICE junction limiter:
/// ngspice's later one adds a reverse-voltage clamp and another forward
/// logarithm (N_DEV_DeviceSupport.C:188).
#[inline]
pub(crate) fn xyce_pnjlim(vnew: Value, vold: Value, vt: Value, vcrit: Value) -> Value {
    if vnew > vcrit && (vnew - vold).abs() > 2.0 * vt {
        if vold > 0.0 {
            let arg = 1.0 + (vnew - vold) / vt;
            if arg > 0.0 {
                vold + vt * arg.ln()
            } else {
                vcrit
            }
        } else {
            vt * (vnew / vt).ln()
        }
    } else {
        vnew
    }
}

/// The FET gate-step limiter both simulators share, given the step it allows
/// a device turning on (`vtstlo`).
#[inline(always)]
fn fetlim<T: Lanes>(vnew: T, vold: T, vto: T, vtstlo: T) -> T {
    let of = T::all;
    let vtsthi = (of(2.0) * (vold - vto)).abs() + of(2.0);
    let vtox = vto + of(3.5);
    let delv = vnew - vold;
    let falls = delv.at_most(of(0.0));

    let far_on = T::select(
        falls,
        T::select(
            vtox.at_most(vnew),
            T::select(vtstlo.below(-delv), vold - vtstlo, vnew),
            vnew.max(vto + of(2.0)),
        ),
        T::select(vtsthi.at_most(delv), vold + vtsthi, vnew),
    );
    let on = T::select(falls, vnew.max(vto - of(0.5)), vnew.min(vto + of(4.0)));
    let vtemp = vto + of(0.5);
    let off = T::select(
        falls,
        T::select(vtsthi.below(-delv), vold - vtsthi, vnew),
        T::select(
            vnew.at_most(vtemp),
            T::select(vtstlo.below(delv), vold + vtstlo, vnew),
            vtemp,
        ),
    );
    T::select(
        vto.at_most(vold),
        T::select(vtox.at_most(vold), far_on, on),
        off,
    )
}

/// Forward diode current and its slope with respect to V / (n Vt).
/// A very cold junction can have a finite Is exp(x) even when exp(x) overflows.
#[inline]
pub(crate) fn bsim_forward_current(isat: Value, x: Value) -> (Value, Value) {
    let exponential = x.exp();
    if exponential.is_finite() {
        (isat * (exponential - 1.0), isat * exponential)
    } else {
        let scaled = (isat.ln() + x).exp();
        (scaled - isat, scaled)
    }
}

/// BSIM3 and BSIM4 DIOMOD=1 forward linearization voltage and Is exp(Vlim / nVt).
pub(crate) fn bsim_ijth_anchor(nvt: Value, ijth: Value, isat: Value) -> (Value, Value) {
    let ratio = ijth / isat;
    if ratio.is_finite() {
        let v = nvt * (1.0 + ratio).ln();
        (v, bsim_forward_current(isat, v / nvt).1)
    } else {
        (nvt * (ijth.ln() - isat.ln()), ijth + isat)
    }
}

/// One reverse-biased BSIM junction component (b3ld.c, b4ld.c and the
/// BSIMSOI loads): the charge per unit zero-bias capacitance
/// `phi*(1 - (1 - v/phi)^(1-m))/(1-m)` and the capacitance factor
/// `(1 - v/phi)^-m`, with the reference's square root at m = 0.5. The charge
/// is formed from `ln_1p(-v/phi)`; see `graded_depletion_charge`.
#[inline]
pub(crate) fn bsim_junction_depletion(v: Value, phi: Value, grading: Value) -> (Value, Value) {
    let arg = 1.0 - v / phi;
    let sarg = if grading == 0.5 {
        1.0 / arg.sqrt()
    } else {
        (-grading * arg.ln()).exp()
    };
    let charge =
        crate::device::semiconductor::graded_depletion_charge(phi, grading, (-v / phi).ln_1p());
    (charge, sarg)
}

mod ac_nqs;
pub mod b3soi;
pub mod bsim3v3;
pub mod bsim4v8;
mod channel_load;
mod classic;
mod dual;
mod jfet;
mod lanes;
mod legacy_bsim;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod oracle_cards;
mod smooth;
mod vdmos;

pub use b3soi::{B3SoiDd, B3SoiDdModel, B3SoiFd, B3SoiFdModel, B3SoiPd, B3SoiPdModel, BodyMode};
#[doc(hidden)]
pub use b3soi::{B3SoiDdNodes, B3SoiPdNodes};
pub use bsim3v3::{Bsim3v3, Bsim3v3Device, Bsim3v3EquationSet, Bsim3v3Model};
pub use bsim4v8::{Bsim4v8, Bsim4v8Device, Bsim4v8Model};
#[doc(hidden)]
pub use channel_load::{BranchLoad, BranchPlace, CHANNEL_BRANCHES, ChannelLoad, ChannelNodes};
#[doc(hidden)]
pub use classic::{AcceptedMosfetNonlinearCheckpoint, MosBodyJunctionModel};
#[doc(hidden)]
pub use classic::{
    ClassicMosCurrents, ClassicMosTransientConstants, Level1Record, MosfetNonlinearState,
};
#[cfg(target_arch = "x86_64")]
#[doc(hidden)]
pub use classic::{FourLevel1, Level1Card};
pub use classic::{MosType, Mosfet};
#[doc(hidden)]
pub use jfet::{AcceptedJfetNonlinearCheckpoint, JFET_CHECKPOINT_RUNTIME_TAGS};
pub use jfet::{Jfet, JfetChannelModel, JfetParams, JfetType};
#[doc(hidden)]
pub use jfet::{JfetCard, JfetStand};
#[doc(hidden)]
pub use lanes::{Choice, Lanes};
#[cfg(target_arch = "x86_64")]
#[doc(hidden)]
pub use lanes::{Four, FourMask};
pub use smooth::{SMOOTH_VOLTAGE, smooth_max, smooth_min, smooth_positive, smooth_step};
pub use vdmos::{Vdmos, VdmosRegion, VdmosType};
#[doc(hidden)]
pub use vdmos::{VdmosCard, VdmosStand};
