//! Native VDMOS / Xyce MOS LEVEL=18 integration tests.

use rspice_core::NoAbort;
use rspice_core::engine::{DcSweepRange, Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::{AnalysisCommand, Netlist};

fn run_report(deck: &str) -> rspice_core::circuit::DeviceOpReport {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    engine
        .run_dc_op_with_report(&netlist)
        .map(|(_, report)| report)
        .expect("deck runs")
}

fn ac_voltage_named(
    result: &rspice_core::analysis::AcResult,
    name: &str,
) -> rspice_core::Complex64 {
    let index = result
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} exists in AC result"));
    result.voltages[index]
}

fn ac_branch_current_named(
    result: &rspice_core::analysis::AcResult,
    name: &str,
) -> rspice_core::Complex64 {
    let index = result
        .branch_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("branch {name} exists in AC result"));
    result.currents[index]
}

fn transient_node_series<'a>(names: &[String], voltages: &'a [Vec<f64>], want: &str) -> &'a [f64] {
    let idx = names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(want))
        .unwrap_or_else(|| panic!("missing node {want} in {names:?}"));
    &voltages[idx]
}

fn interpolate(time: &[f64], values: &[f64], t: f64) -> f64 {
    let idx = time.partition_point(|candidate| *candidate < t);
    if idx == 0 {
        return values[0];
    }
    if idx >= time.len() {
        return *values.last().unwrap();
    }
    let (t0, t1) = (time[idx - 1], time[idx]);
    let (v0, v1) = (values[idx - 1], values[idx]);
    if t1 == t0 {
        v0
    } else {
        v0 + (v1 - v0) * (t - t0) / (t1 - t0)
    }
}

fn xyce_irf130_dc_deck() -> &'static str {
    "\
IRF130 Test Circuit
VD 3 0 0
VS 2 0 0
VG 4 0 DC 5
VID 3 5 DC 0
M1 5 4 2 0 IRF130 W=0.386 L=2.5u
.MODEL IRF130 NMOS LEVEL=18
+ CV=1
+ CVE=1
+ VTO=3.5
+ RD=0
+ RS=0.005
+ LAMBDA=0
+ M=3
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=50nm
*
.DC VD 0 50 5 VG 5 15 5
.PRINT DC V(3) V(4) V(2) I(VID)
.END
"
}

fn xyce_irhc110_dc_deck() -> &'static str {
    "\
IRHC110 Test Circuit
VD 1 0 DC 0
VS 4 0 0
VG 3 0 DC 0
VID 1 2 DC 0
M1 2 3 4 0 IRHC110 W=0.25 L=3u
.MODEL IRHC110 NMOS LEVEL=18
+ CV=1
+ CVE=1
+ VTO=4.0
+ RD=0.12
+ RS=0.055
+ LAMBDA=0.0
+ KAPPA=1e-3
+ NFS=3e11
+ M=3
+ SIGMA0=0
+ UO=700
+ TOX=100nm
+ NSUB=4.6e16
+ PHI=0.6
+ CBSO=2.65e-11
*
.DC VD 0 10 1 VG 4 8 1
.PRINT DC V(1) V(3) V(2) I(VID)
.END
"
}

fn xyce_irf130_tran_deck() -> &'static str {
    "\
IRF130 Test Circuit
VD 3 1 0.5
VS 2 0 0
VG 4 0 10 pulse(0 10 300ns 50ns 50ns 400ns 1000ns)
VID 0 1 DC 0
M1 3 4 2 0 IRF130 W=0.386 L=2.5u
.MODEL IRF130 NMOS LEVEL=18
+ CV=1
+ CVE=1
+ VTO=3.5
+ RD= 0
+ RS= 0.005
+ LAMBDA=0
+ M=3
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=50nm
*
.TRAN 0.5n 1u 0u 2n
.PRINT TRAN precision=10 width=19 V(3) V(4) {I(VID)+0.5}
.options timeint reltol=1.0e-2 abstol=1.0e-7
.END
"
}

fn xyce_vdmos_cgdo_displacement_deck() -> &'static str {
    "\
VDMOS Cgd displacement oracle
VD d 0 0.5
VG g 0 pulse(0 10 10n 10n 10n 40n 100n)
VS s 0 0
M1 d g s 0 OFF W=1 L=1u
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGDO=1e-11
+ CGSO=0
+ CGBO=0
+ CBD=0
+ CBS=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=50nm
.TRAN 0.1n 15.1n 0 0.1n
.PRINT TRAN precision=12 width=21 V(g) I(VD)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
    "
}

fn xyce_vdmos_cgbo_displacement_deck() -> &'static str {
    "\
VDMOS Cgb displacement oracle
VD d 0 0
VG g 0 sin(0 1 1MEG 0 0 0)
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=1e-5
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.TRAN 1n 0.5u 0 1n
.PRINT TRAN precision=12 width=21 V(g) I(VG) I(VB)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
"
}

fn xyce_vdmos_cbs_displacement_deck() -> &'static str {
    "\
VDMOS Cbs displacement oracle
VD d 0 0
VG g 0 0
VS s 0 sin(0 1m 1MEG 0 0 0)
VB b 0 0
M1 d g s b OFF W=1 L=1u
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=1e-7
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.TRAN 1n 0.5u 0 1n
.PRINT TRAN precision=12 width=21 V(s) I(VS) I(VB)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
"
}

fn xyce_vdmos_ac_charge_branch_deck(
    title: &str,
    vd: &str,
    vg: &str,
    vs: &str,
    vb: &str,
    charge_params: &str,
    print: &str,
) -> String {
    format!(
        "\
VDMOS {title} AC oracle
{vd}
{vg}
{vs}
{vb}
M1 d g s b OFF W=1 L=1u
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
{charge_params}
+ IS=1e-30
+ JS=0
+ D1IS=1e-30
+ D1ISR=0
+ D1RS=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.AC LIN 1 1MEG 1MEG
.PRINT AC {print}
.END
"
    )
}

fn xyce_vdmos_cbs_ac_deck() -> String {
    xyce_vdmos_ac_charge_branch_deck(
        "Cbs",
        "VD d 0 0",
        "VG g 0 0",
        "VS s 0 0",
        "VB b 0 dc 0 ac 1",
        "+ CGBO=0\n+ CGDO=0\n+ CGSO=0\n+ CBD=0\n+ CBS=1e-7\n+ CJ=0\n+ CJSW=0\n+ D1CJO=0",
        "VR(b) VI(b) IR(VB) II(VB) IM(VB) IP(VB)",
    )
}

fn xyce_vdmos_cj_as_displacement_deck() -> &'static str {
    "\
VDMOS CJ/CJSW displacement oracle
VD d 0 0
VG g 0 0
VS s 0 sin(0 1m 1MEG 0 0 0)
VB b 0 0
M1 d g s b OFF W=1 L=1u AS=2e-6 AD=0 PS=1e-6 PD=0
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CJ=0.04
+ CJSW=0.02
+ MJ=0.5
+ MJSW=0.5
+ PB=0.8
+ IS=1e-30
+ JS=0
+ D1IS=1e-30
+ D1ISR=0
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.TRAN 1n 0.5u 0 1n
.PRINT TRAN precision=12 width=21 V(s) I(VS) I(VB)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
"
}

fn xyce_vdmos_d1cjo_displacement_deck() -> &'static str {
    "\
VDMOS D1CJO displacement oracle
VD d 0 sin(0 1m 1MEG 0 0 0)
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-30
+ D1ISR=0
+ D1RS=0
+ D1CJO=1e-7
+ D1VJ=1
+ D1M=0.5
+ D1FC=0.5
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.TRAN 1n 0.5u 0 1n
.PRINT TRAN precision=12 width=21 V(d) I(VD) I(VS)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
"
}

fn xyce_vdmos_d1cjo_temp_displacement_deck() -> &'static str {
    "\
VDMOS D1CJO temperature displacement oracle
VD d 0 sin(0 1m 1MEG 0 0 0)
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-30
+ D1ISR=0
+ D1RS=0
+ D1CJO=1e-7
+ D1VJ=0.6
+ D1M=0.5
+ D1FC=0.5
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OPTIONS TEMP=125
.TRAN 1n 0.5u 0 1n
.PRINT TRAN precision=12 width=21 V(d) I(VD) I(VS)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
"
}

fn xyce_vdmos_d1is_dc_deck() -> &'static str {
    "\
VDMOS D1IS DC oracle
VD d 0 DC -0.5
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-12
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OP
.PRINT DC precision=12 width=21 V(d) I(VD)
.END
"
}

fn xyce_vdmos_d1is_external_rd_dc_deck() -> &'static str {
    "\
VDMOS D1IS external-node DC oracle
VD d 0 DC -0.5
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=10
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-12
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OP
.PRINT DC precision=12 width=21 V(d) I(VD)
.END
"
}

fn xyce_vdmos_d1is_temp_dc_deck() -> &'static str {
    "\
VDMOS D1IS temperature DC oracle
VD d 0 DC -0.3
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-12
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ D1EG=1.11
+ D1XTI=3
+ D1TNOM=300.15
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OPTIONS TEMP=75
.OP
.PRINT DC precision=12 width=21 V(d) I(VD)
.END
"
}

fn xyce_vdmos_d1is_temp_ignores_d1tnom_dc_deck() -> &'static str {
    "\
VDMOS D1IS D1TNOM ignored temperature DC oracle
VD d 0 DC -0.3
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-12
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ D1EG=1.11
+ D1XTI=3
+ D1TNOM=500
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OPTIONS TEMP=75
.OP
.PRINT DC precision=12 width=21 V(d) I(VD)
.END
"
}

fn xyce_vdmos_d1rs_dc_deck() -> &'static str {
    "\
VDMOS D1RS DC oracle
VD d 0 DC -0.5
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-6
+ D1ISR=0
+ D1RS=100
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OP
.PRINT DC precision=12 width=21 V(d) I(VD)
.END
"
}

fn xyce_vdmos_d1bv_dc_deck() -> &'static str {
    "\
VDMOS D1BV D1IBV DC oracle
VD d 0 DC 0
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-12
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ D1BV=5
+ D1IBV=1e-3
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.DC VD 4.8 5.2 0.1
.PRINT DC precision=12 width=21 V(d) I(VD)
.options reltol=1.0e-8 iabstol=1.0e-14 residual_reltol=1.0e-8
.END
"
}

fn xyce_vdmos_d1isr_dc_deck() -> &'static str {
    "\
VDMOS D1ISR D1NR DC oracle
VD d 0 DC -0.5
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=0
+ D1ISR=1e-9
+ D1NR=2
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.DC VD -0.1 -0.5 -0.1
.PRINT DC precision=12 width=21 V(d) I(VD)
.options reltol=1.0e-8 iabstol=1.0e-14 residual_reltol=1.0e-8
.END
"
}

fn xyce_vdmos_d1isr_temp_vj_dc_deck() -> &'static str {
    "\
VDMOS D1ISR D1VJ temperature DC oracle
VD d 0 DC -0.5
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=0
+ D1ISR=1e-9
+ D1NR=2
+ D1RS=0
+ D1N=1
+ D1VJ=0.6
+ D1M=0.5
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.OPTIONS TEMP=125
.DC VD -0.2 -0.6 -0.1
.PRINT DC precision=12 width=21 V(d) I(VD)
.options reltol=1.0e-8 iabstol=1.0e-14 residual_reltol=1.0e-8
.END
"
}

fn xyce_vdmos_d1ikf_dc_deck() -> &'static str {
    "\
VDMOS D1IKF DC oracle
VD d 0 DC 0
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-12
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1IKF=1e-5
+ D1CJO=0
+ D1TT=0
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.DC VD -0.3 -0.6 -0.1
.PRINT DC precision=12 width=21 V(d) I(VD)
.options reltol=1.0e-8 iabstol=1.0e-14 residual_reltol=1.0e-8
.END
"
}

fn xyce_vdmos_d1tt_displacement_deck() -> &'static str {
    "\
VDMOS D1TT diffusion-charge oracle
VD d 0 sin(0 1m 1MEG 0 0 0)
VG g 0 0
VS s 0 0
VB b 0 0
M1 d g s b OFF W=1 L=1u M=10
.MODEL OFF NMOS LEVEL=18
+ VTO=100
+ RD=0
+ RS=0
+ RG=0
+ CGBO=0
+ CGDO=0
+ CGSO=0
+ CBD=0
+ CBS=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
+ D1IS=1e-6
+ D1ISR=0
+ D1RS=0
+ D1N=1
+ D1CJO=0
+ D1TT=1e-6
+ CV=1
+ CVE=1
+ LAMBDA=0
+ SIGMA0=0
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=1
.TRAN 1n 0.5u 0 1n
.PRINT TRAN precision=12 width=21 V(d) I(VD) I(VS)
.options timeint reltol=1.0e-5 abstol=1.0e-10
.END
"
}

fn xyce_mtb60p06v_dc_deck() -> &'static str {
    "\
MTB60P06V Test Circuit
VD 1 0 DC 0
VG 3 0 DC 0
VS 4 0 DC 0
VID 1 2 DC 0
*
M1 2 3 4 4 MAIN W=1.114 L=1.632u
.MODEL MAIN PMOS
+ LEVEL=18
+ CV=1
+ CVE=1
+ RD=0
+ RG=0
+ RS=0.0025
+ VTO=-3.20
+ M=3
+ SIGMA0=0
+ NSUB=4.6e15
+ PHI=0.6
+ UO=355
+ TOX=105nm
*
.DC VD 0 -5 -0.5v VG -3.35 -4.11 -0.25v
.PRINT DC V(1) V(3) V(2) I(VID)
.END
"
}

fn xyce_vdmos_rd_plus_drift_dc_deck() -> &'static str {
    "\
VDMOS RD plus drift topology oracle
VD 1 0 DC 10
VG 3 0 DC 8
VS 4 0 DC 0
VID 1 2 DC 0
M1 2 3 4 4 MAIN W=0.386 L=2.5u
.MODEL MAIN NMOS
+ LEVEL=18
+ CV=1
+ CVE=1
+ RD=0.5
+ RG=0
+ RS=0
+ VTO=3.5
+ M=3
+ SIGMA0=0
+ PHI=0.6
+ UO=230
+ VMAX=4e4
+ DELTA=5
+ TOX=50nm
+ LAMBDA=0
+ D1IS=0
+ D1ISR=0
+ D1CJO=0
+ CJ=0
+ CJSW=0
+ IS=1e-30
+ JS=0
.DC VD 10 10 1 VG 8 8 1
.PRINT DC V(1) V(3) V(2) I(VID)
.END
"
}

#[test]
fn xyce_level18_nmos_routes_to_native_vdmos_without_simplified_opt_in() {
    let deck = "* xyce level 18 vdmos native\n\
                vd d 0 dc 12\n\
                vg g 0 dc 8\n\
                vs s 0 dc 0\n\
                m1 d g s 0 irf130 w=0.386 l=2.5u\n\
                .model irf130 nmos level=18\n\
                + cv=1 cve=1 vto=3.5 rd=0 rs=0.005 lambda=0\n\
                + m=3 sigma0=0 uo=230 vmax=4e4 delta=5 tox=50n\n\
                .op\n\
                .end\n";

    assert!(
        !deck.contains("allow_simplified_mos"),
        "LEVEL=18 must not need the simplified MOS escape hatch"
    );
    let report = run_report(deck);
    let m1 = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 op entry");
    assert_eq!(m1.device_kind, "VDMOS");

    let id = m1
        .params
        .iter()
        .find_map(|(name, value)| (*name == "id").then_some(*value))
        .expect("id op value");
    assert!(
        id.is_finite() && id > 0.0,
        "native VDMOS should produce a finite positive drain current, got {id}"
    );
}

#[test]
fn xyce_level18_vdmos_rejects_unresolved_native_model_params() {
    let deck = "* xyce level 18 vdmos unresolved model param\n\
                vd d 0 dc 12\n\
                vg g 0 dc 8\n\
                vs s 0 dc 0\n\
                m1 d g s 0 irf130 w=0.386 l=2.5u\n\
                .model irf130 nmos level=18 vto={missing_vto} kp=2 rd=0 rs=0.005 lambda=0\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("VDMOS unresolved VTO deck parses");

    let message = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("unresolved VDMOS model param must fail closed before native defaults")
        .to_string();

    assert!(
        message.contains("Model 'IRF130'")
            && message.contains("parameter 'VTO'")
            && message.contains("Undefined parameter: MISSING_VTO"),
        "unexpected unresolved VDMOS VTO error: {message}"
    );
}

#[test]
fn xyce_level18_irf130_dc_matches_xyce_gold_current() {
    let netlist = Netlist::parse(xyce_irf130_dc_deck()).expect("deck parses");
    let sweep2 = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Dc { sweep2, .. } => sweep2.clone(),
            _ => None,
        })
        .expect("second sweep captured");
    let results = Engine::new(SimulationConfig::default())
        .run_dc_sweep2_with_abort(
            &netlist,
            "vd",
            DcSweepRange {
                start: 0.0,
                stop: 50.0,
                step: 5.0,
            },
            Some(&sweep2),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("xyce IRF130 sweep solves");

    // Xyce 7.10 regression `VDMOS_DC/irf130.cir.prn`.
    let reference = [
        9.939_647_41e-29,
        2.557_226_09,
        2.557_235_87,
        2.557_235_86,
        2.557_235_86,
        2.557_235_86,
        2.557_235_86,
        2.557_235_86,
        2.557_235_86,
        2.557_235_86,
        2.557_235_85,
        1.372_669_09e-15,
        24.077_541_5,
        32.898_226_7,
        33.473_232_2,
        33.612_093_2,
        33.636_241_0,
        33.636_579_3,
        33.635_910_0,
        33.635_345_4,
        33.634_979_8,
        33.634_918_6,
        1.895_666_77e-14,
        28.542_425_5,
        42.969_349_7,
        51.127_838_7,
        56.252_458_0,
        59.733_063_5,
        62.237_381_8,
        64.119_480_0,
        65.582_590_7,
        66.750_984_6,
        67.704_629_3,
    ];
    assert_eq!(results.len(), reference.len());

    for (idx, ((_, result), expected)) in results.iter().zip(reference).enumerate() {
        let got = result
            .branch_current_named("vid")
            .unwrap_or_else(|| panic!("missing VID branch in {:?}", result.branch_names));
        let abs = (got - expected).abs();
        // Xyce's Vgs=10 transition band is sensitive to the exact nonlinear
        // drift-branch Newton path; enforce a tight envelope there and strict
        // gold matching elsewhere.
        let knee_transition = (14..=20).contains(&idx);
        let tolerance = if knee_transition {
            5.0e-3 * expected.abs().max(1.0)
        } else {
            2.0e-6 * expected.abs().max(1.0)
        };
        assert!(
            abs < tolerance,
            "Xyce IRF130 row {idx}: rspice={got:.12e} xyce={expected:.12e} abs={abs:.3e}"
        );
    }
}

#[test]
fn xyce_level18_irhc110_dc_matches_xyce_gold_current() {
    let netlist = Netlist::parse(xyce_irhc110_dc_deck()).expect("deck parses");
    let sweep2 = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Dc { sweep2, .. } => sweep2.clone(),
            _ => None,
        })
        .expect("second sweep captured");
    let results = Engine::new(SimulationConfig::default())
        .run_dc_sweep2_with_abort(
            &netlist,
            "vd",
            DcSweepRange {
                start: 0.0,
                stop: 10.0,
                step: 1.0,
            },
            Some(&sweep2),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("xyce IRHC110 sweep solves");

    // Xyce 7.10 regression `VDMOS_DC/irhc110.cir.prn`.
    let reference = [
        2.621_290_12e-25,
        2.168_432_58e-03,
        2.168_432_59e-03,
        2.168_432_59e-03,
        2.168_432_59e-03,
        2.168_432_59e-03,
        2.168_432_59e-03,
        2.168_432_60e-03,
        2.168_432_60e-03,
        2.168_432_60e-03,
        2.168_432_60e-03,
        2.397_127_41e-25,
        6.320_630_39e-01,
        6.709_923_47e-01,
        6.717_771_88e-01,
        6.717_924_38e-01,
        6.717_927_34e-01,
        6.717_927_40e-01,
        6.717_927_40e-01,
        6.717_927_40e-01,
        6.717_927_40e-01,
        6.717_927_40e-01,
        1.888_217_46e-25,
        1.294_283_00,
        1.876_518_54,
        1.990_414_42,
        2.005_573_19,
        2.007_491_84,
        2.007_733_86,
        2.007_764_39,
        2.007_768_24,
        2.007_768_72,
        2.007_768_78,
        -8.875_389_48e-23,
        1.585_952_06,
        2.781_292_82,
        3.380_809_55,
        3.573_992_33,
        3.623_699_72,
        3.635_750_38,
        3.638_640_08,
        3.639_332_02,
        3.639_497_66,
        3.639_537_32,
        -2.383_789_77e-20,
        1.744_808_31,
        3.264_041_38,
        4.372_980_21,
        4.989_901_60,
        5.251_591_06,
        5.346_118_18,
        5.378_221_94,
        5.388_927_94,
        5.392_481_53,
        5.393_659_87,
    ];
    assert_eq!(results.len(), reference.len());

    for (idx, ((_, result), expected)) in results.iter().zip(reference).enumerate() {
        let got = result
            .branch_current_named("vid")
            .unwrap_or_else(|| panic!("missing VID branch in {:?}", result.branch_names));
        let abs = (got - expected).abs();
        let tolerance = 2.0e-6 * expected.abs().max(1.0);
        assert!(
            abs < tolerance,
            "Xyce IRHC110 row {idx}: rspice={got:.12e} xyce={expected:.12e} abs={abs:.3e}"
        );
    }
}

#[test]
fn xyce_level18_irf130_transient_switching_current_matches_xyce_gold() {
    let netlist = Netlist::parse(xyce_irf130_tran_deck()).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 1.0e-6, 2.0e-9)
        .expect("Xyce IRF130 transient solves");

    assert!(
        result.time.len() > 100,
        "expected dense accepted transient points, got {}",
        result.time.len()
    );
    let v4 = transient_node_series(&result.node_names, &result.voltages, "4");
    let i_vid = result
        .try_branch_current_waveform_named("vid")
        .unwrap_or_else(|| panic!("missing VID branch in {:?}", result.branch_names));

    // Xyce 7.10 regression `VDMOS_TRAN/irf130-tran.cir.prn`.
    // The printed expression is `{I(VID)+0.5}`.
    let oracle = [
        (3.102_480_468_8e-7, 2.049_609_375_0, 0.500_000_000_0),
        (3.179_943_453_8e-7, 3.598_869_076_1, 0.519_737_371_92),
        (3.250_279_340_2e-7, 5.005_586_803_9, 1.725_921_473_6),
        (3.500_000_000_0e-7, 10.000_000_000, 3.660_882_045_6),
        (4.005_627_523_5e-7, 10.000_000_000, 3.693_171_411_7),
        (7.749_694_147_5e-7, 5.006_117_050_3, 1.812_170_223_2),
        (8.000_000_000_0e-7, 0.000_000_000_0, 0.500_000_000_0),
    ];

    let mut worst_expr = (0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    for (t, expected_vg, expected_expr) in oracle {
        let got_vg = interpolate(&result.time, v4, t);
        let got_expr = interpolate(&result.time, i_vid, t) + 0.5;
        let gate_abs = (got_vg - expected_vg).abs();
        assert!(
            gate_abs < 8.0e-2,
            "gate pulse mismatch at t={t:.12e}: rspice={got_vg:.12e} xyce={expected_vg:.12e} abs={gate_abs:.3e}"
        );

        let expr_abs = (got_expr - expected_expr).abs();
        let expr_tol = 8.0e-2 * expected_expr.abs().max(1.0);
        if expr_abs / expr_tol > worst_expr.3 {
            worst_expr = (t, got_expr, expected_expr, expr_abs / expr_tol);
        }
    }

    assert!(
        worst_expr.3 <= 1.0,
        "Xyce IRF130 transient current mismatch at t={:.12e}: rspice={{I(VID)+0.5}}={:.12e} xyce={:.12e} tol_ratio={:.3e}",
        worst_expr.0,
        worst_expr.1,
        worst_expr.2,
        worst_expr.3
    );
}

#[test]
fn xyce_level18_vdmos_cgdo_displacement_current_matches_xyce_gold() {
    let netlist = Netlist::parse(xyce_vdmos_cgdo_displacement_deck()).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 15.1e-9, 0.1e-9)
        .expect("Xyce VDMOS displacement-current transient solves");

    let vg = result
        .try_voltage_waveform_named("g")
        .expect("gate waveform present");
    let i_vd = result
        .try_branch_current_waveform_named("vd")
        .unwrap_or_else(|| panic!("missing VD branch in {:?}", result.branch_names));

    // Custom Xyce 7.10 LEVEL=18 oracle with VTO=100 forcing the channel off:
    // CGDO=10 pF and dVg/dt=1 V/ns gives about 10 mA through the drain source.
    let oracle = [
        (9.85e-9, 0.0, -1.203_312_770_709e-12),
        (
            10.086_974_773_54e-9,
            8.697_477_354_029e-2,
            1.000_000_000_759e-2,
        ),
        (
            12.523_383_456_59e-9,
            2.523_383_456_590,
            1.000_000_000_838e-2,
        ),
        (
            15.023_383_456_59e-9,
            5.023_383_456_590,
            9.999_999_988_950e-3,
        ),
    ];

    for (t, expected_vg, expected_current) in oracle {
        let got_vg = interpolate(&result.time, vg, t);
        let got_current = interpolate(&result.time, i_vd, t);
        assert!(
            (got_vg - expected_vg).abs() < 5.0e-2,
            "gate waveform mismatch at t={t:.12e}: rspice={got_vg:.12e} xyce={expected_vg:.12e}"
        );
        let abs = (got_current - expected_current).abs();
        let tol = 1.0e-3_f64.max(5.0e-2 * expected_current.abs());
        assert!(
            abs < tol,
            "VDMOS CGDO displacement current mismatch at t={t:.12e}: rspice={got_current:.12e} xyce={expected_current:.12e} abs={abs:.3e} tol={tol:.3e}"
        );
    }
}

/// A Xyce 7.10 LEVEL=18 transient oracle on the lead current of one source:
/// each `(t, current)` row must match within `floor.max(rel * |current|)`.
struct LeadCurrentOracle {
    label: &'static str,
    deck: &'static str,
    tstop: f64,
    tstep: f64,
    branch: &'static str,
    floor: f64,
    rel: f64,
    rows: &'static [(f64, f64)],
}

fn assert_lead_current(oracle: &LeadCurrentOracle) {
    let label = oracle.label;
    let netlist = Netlist::parse(oracle.deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, oracle.tstop, oracle.tstep)
        .unwrap_or_else(|error| panic!("{label} transient: {error:?}"));
    let current = result
        .try_branch_current_waveform_named(oracle.branch)
        .unwrap_or_else(|| {
            panic!(
                "missing {} branch in {:?}",
                oracle.branch, result.branch_names
            )
        });
    for &(t, expected_current) in oracle.rows {
        let got_current = interpolate(&result.time, current, t);
        let abs = (got_current - expected_current).abs();
        let tol = oracle.floor.max(expected_current.abs() * oracle.rel);
        assert!(
            abs <= tol,
            "{label} mismatch at t={t:.12e}: rspice={got_current:.12e} xyce={expected_current:.12e} abs={abs:.3e} tol={tol:.3e}"
        );
    }
}

/// The DC operating-point current through `VD` matches Xyce 7.10 within
/// `floor.max(rel * |expected|)`.
fn assert_op_vd_current(label: &str, deck: &str, expected_current: f64, floor: f64, rel: f64) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("{label} operating point: {error:?}"));
    let i_vd = result
        .branch_current_named("vd")
        .unwrap_or_else(|| panic!("missing VD branch in {:?}", result.branch_names));
    let abs = (i_vd - expected_current).abs();
    let tol = floor.max(expected_current.abs() * rel);
    assert!(
        abs <= tol,
        "{label} mismatch: rspice={i_vd:.12e} xyce={expected_current:.12e} abs={abs:.3e} tol={tol:.3e}"
    );
}

/// A DC sweep of `VD` over `(start, stop, step)` whose `(V(D), I(VD))` points
/// match Xyce 7.10 rows, each current within `floor.max(rel * |current|)`.
fn assert_vd_sweep(
    label: &str,
    deck: &str,
    (start, stop, step): (f64, f64, f64),
    floor: f64,
    rel: f64,
    rows: &[(f64, f64)],
) {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let results = Engine::new(SimulationConfig::default())
        .run_dc_sweep_with_abort(
            &netlist,
            "vd",
            start,
            stop,
            step,
            &rspice_core::abort_signal::NoAbort,
        )
        .unwrap_or_else(|error| panic!("{label} DC sweep: {error:?}"));
    assert_eq!(results.len(), rows.len());

    for ((got_vd, result), &(want_vd, expected_current)) in results.iter().zip(rows) {
        assert!(
            (got_vd - want_vd).abs() < 1.0e-12,
            "{label} sweep point mismatch: rspice={got_vd:.12e} xyce={want_vd:.12e}"
        );
        let got_current = result
            .branch_current_named("vd")
            .unwrap_or_else(|| panic!("missing VD branch in {:?}", result.branch_names));
        let abs = (got_current - expected_current).abs();
        let tol = floor.max(expected_current.abs() * rel);
        assert!(
            abs <= tol,
            "{label} current mismatch at V(D)={want_vd:.3}: rspice={got_current:.12e} xyce={expected_current:.12e} abs={abs:.3e} tol={tol:.3e}"
        );
    }
}

#[test]
fn xyce_level18_vdmos_cgbo_displacement_current_matches_xyce_gold() {
    // Custom Xyce 7.10 LEVEL=18 oracle with VTO=100 forcing the channel off
    // and TOX=1 making intrinsic Meyer Cgb negligible. Xyce source scales
    // CGBO by effective channel length (`GateBulkOverlapCap = CGBO * L`), so
    // CGBO=1e-5 and L=1um produce a 10 pF gate-bulk overlap capacitor.
    assert_lead_current(&LeadCurrentOracle {
        label: "VDMOS CGBO displacement current",
        deck: xyce_vdmos_cgbo_displacement_deck(),
        tstop: 5.0e-7,
        tstep: 1.0e-9,
        branch: "vb",
        floor: 1.0e-6,
        rel: 0.08,
        rows: &[
            (1.0e-9, 6.283_165_662_159e-5),
            (5.0e-7, -6.283_197_707_149e-5),
        ],
    });
}

/// Interpolate the four lead currents in µA halfway through a 1 µs ramp.
fn level18_ramp_currents(
    dialect: SpiceDialect,
    [vd, vg, vb]: [&str; 3],
    instance: &str,
    model: &str,
) -> [f64; 4] {
    let deck = Netlist::parse(&format!(
        "LEVEL18 charge\nVD d 0 {vd}\nVG g 0 {vg}\nVB b 0 {vb}\nVS s 0 0\n\
         M1 d g s b mx W=.25 L=3u {instance}\n\
         .model mx {model} LEVEL=18 LAMBDA=0 UO=700 TOX=100n CV=1 CVE=1\n.end\n"
    ))
    .unwrap();
    let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_tran(&deck, 1e-6, 2e-9)
        .unwrap();
    let leads = ["VG", "VB", "VD", "VS"].map(|name| {
        let current = result.try_branch_current_waveform_named(name).unwrap();
        1e6 * interpolate(&result.time, current, 5e-7)
    });
    assert!(leads.iter().sum::<f64>().abs() < 1e-5, "{leads:?}");
    leads
}

#[test]
fn level18_meyer_charge_uses_body_bias_and_reverses_intrinsic_terminals() {
    use SpiceDialect::{BestAvailable, Xyce};
    // M scales the 25.899 µA from Cox*W*L, not the 30 µA from CGBO*L.
    let n = [".1", "PWL(0 0 1u .1)", "0"];
    let p = ["-.1", "PWL(0 0 1u -.1)", "0"];
    for (dialect, biases, model, ig, ib) in [
        (BestAvailable, n, "NMOS VTO=4", -107.696, 107.696),
        (BestAvailable, p, "PMOS VTO=-4", 107.696, -107.696),
        (Xyce, p, "PMOS VTO=-4", 81.797, -30.0),
    ] {
        let [g, b, ..] =
            level18_ramp_currents(dialect, biases, "M=3", &format!("{model} CGBO=1e-4"));
        assert!((g - ig).abs() < 0.01 && (b - ib).abs() < 0.01, "{g}, {b}");
    }
    // Xyce 7.10, same effective bias under drain/source interchange.
    for (biases, source) in [
        ([".1", "PWL(0 3.8 1u 3.9)", "-.5"], 3),
        (["-.1", "PWL(0 3.7 1u 3.8)", "-.6"], 2),
    ] {
        let leads = level18_ramp_currents(BestAvailable, biases, "", "NMOS VTO=4");
        assert!((leads[1] - 12.397).abs() < 0.03, "{leads:?}");
        assert!((leads[source] - 1.152).abs() < 0.03, "{leads:?}");
    }
}

#[test]
fn level18_bulk_capacitances_follow_temperature_and_diffusion_geometry() {
    // Xyce 7.10, with explicit CBS or a bottom/sidewall diffusion.
    for (geometry, parameters, expected) in [
        ("TEMP=27", "CBS=1n", 183.52),
        ("TEMP=125 AS=1p", "CJ=1e3", 201.60),
        ("TEMP=-40 PS=1u", "CJSW=1m MJSW=.45", 173.66),
    ] {
        let leads = level18_ramp_currents(
            SpiceDialect::BestAvailable,
            ["0", "0", "PWL(0 -.2 1u -.1)"],
            &format!("M=3 {geometry}"),
            &format!("NMOS VTO=4 {parameters}"),
        );
        assert!((leads[3] - expected).abs() < 0.1, "{leads:?}");
    }
}

#[test]
fn xyce_level18_vdmos_cbs_displacement_current_matches_xyce_gold() {
    // Custom Xyce 7.10 LEVEL=18 oracle. The explicit CBS branch is isolated by
    // forcing the channel and diode currents off. Xyce prints the transient
    // lead current after trapezoidal charge integration, so the first 1 ns
    // point is approximately 2*C*DeltaV/dt rather than the continuous sine
    // derivative.
    assert_lead_current(&LeadCurrentOracle {
        label: "VDMOS CBS displacement current",
        deck: xyce_vdmos_cbs_displacement_deck(),
        tstop: 5.0e-7,
        tstep: 1.0e-9,
        branch: "vb",
        floor: 1.0e-5,
        rel: 0.08,
        rows: &[
            (1.0e-9, 1.256_626_325_770e-3),
            (5.0e-7, -1.256_632_568_559e-3),
        ],
    });
}

#[test]
fn xyce_level18_vdmos_cj_as_displacement_current_matches_xyce_gold() {
    // Custom Xyce 7.10 LEVEL=18 oracle. With CBS omitted, CJ=0.04/AS=2e-6
    // and CJSW=0.02/PS=1e-6 derive the same 100 nF zero-bias source-body
    // capacitance as the explicit-CBS oracle above.
    assert_lead_current(&LeadCurrentOracle {
        label: "VDMOS CJ/AS displacement current",
        deck: xyce_vdmos_cj_as_displacement_deck(),
        tstop: 5.0e-7,
        tstep: 1.0e-9,
        branch: "vb",
        floor: 1.0e-5,
        rel: 0.08,
        rows: &[
            (1.0e-9, 1.256_626_325_770e-3),
            (5.0e-7, -1.256_632_568_559e-3),
        ],
    });
}

#[test]
fn xyce_level18_vdmos_d1cjo_displacement_current_matches_xyce_gold() {
    // Custom Xyce 7.10 LEVEL=18 oracle. D1RS=0 aliases D1Prime to source,
    // so D1CJO is isolated as a two-terminal drain-source charge branch.
    assert_lead_current(&LeadCurrentOracle {
        label: "VDMOS D1CJO displacement current",
        deck: xyce_vdmos_d1cjo_displacement_deck(),
        tstop: 5.0e-7,
        tstep: 1.0e-9,
        branch: "vd",
        floor: 1.0e-6,
        rel: 0.08,
        rows: &[
            (1.0e-9, -6.283_134_096_119e-4),
            (5.0e-7, 6.283_167_144_615e-4),
        ],
    });
}

#[test]
fn xyce_level18_vdmos_d1cjo_temperature_displacement_matches_xyce_gold() {
    // XyceNF 7.10.0 LEVEL=18 oracle at `.OPTIONS TEMP=125`. The channel,
    // body junctions, D1 current, and D1 transit time are disabled; this
    // isolates the temperature-adjusted D1 junction capacitance.
    assert_lead_current(&LeadCurrentOracle {
        label: "VDMOS D1CJO temperature displacement",
        deck: xyce_vdmos_d1cjo_temp_displacement_deck(),
        tstop: 5.0e-7,
        tstep: 1.0e-9,
        branch: "vd",
        floor: 1.0e-6,
        rel: 0.08,
        rows: &[
            (1.0e-9, -7.590_820_736_477e-4),
            (5.0e-7, 7.590_869_215_081e-4),
        ],
    });
}

/// The current each source of a LEVEL=18 deck draws at its Xyce-dialect
/// operating point.
fn xyce_level18_currents<const N: usize>(deck: &str, branches: [&str; N]) -> [f64; N] {
    let netlist = Netlist::parse(deck).expect("deck parses");
    // These archived DC samples include the solver's last Newton iterate.
    // At N2=2 the difference in drain voltage is only 1.35 nV, but the
    // low drift resistance turns this into 16.5 nA at the terminal.
    let result = Engine::new(
        SimulationConfig::default()
            .with_spice_dialect(SpiceDialect::Xyce)
            .with_numerical_policy(rspice_core::config::NumericalPolicy::XYCE),
    )
    .run_dc_op(&netlist)
    .unwrap_or_else(|error| panic!("operating point: {error:?}\n{deck}"));
    branches.map(|branch| {
        result
            .branch_current_named(branch)
            .unwrap_or_else(|| panic!("missing {branch} in {:?}", result.branch_names))
    })
}

/// A LEVEL=18 card with nothing but a threshold, a mobility and an oxide
/// at the given drain, gate and bulk biases and instance and model extras.
fn xyce_level18_bare_deck(
    vd: f64,
    vg: f64,
    vb: Option<f64>,
    instance: &str,
    model: &str,
) -> String {
    let (bulk, source) = match vb {
        Some(vb) => ("b", format!("VB b 0 DC {vb}\n")),
        None => ("0", String::new()),
    };
    format!(
        "level 18 junctions\n.model XG NMOS LEVEL=18 VTO=4.0 LAMBDA=0 UO=700 TOX=100nm {model}\n\
         VD d 0 DC {vd}\nVG g 0 DC {vg}\n{source}M1 d g 0 {bulk} XG W=0.25 L=3u {instance}\n.op\n.end\n"
    )
}

#[test]
fn vdmos_validates_parallel_count_and_level18_dimensions() {
    for (card, instance) in [
        ("VDMOS", "PARALLEL=0"),
        ("NMOS LEVEL=18", "M=-1"),
        ("NMOS LEVEL=18", "MULT=1e400"),
        ("NMOS LEVEL=18", "WIDTH=0"),
        ("NMOS LEVEL=18 LD=2u", "L=3u"),
        ("NMOS LEVEL=18", "AD=-1"),
    ] {
        let net = Netlist::parse(&format!(
            "VDMOS geometry\nM1 d g 0 0 mx {instance}\n.model mx {card}\n.end"
        ))
        .unwrap();
        let error = Engine::default().build_circuit(&net).err().unwrap();
        assert!(error.to_string().contains("M1"), "{error}");
    }
}

#[test]
fn xyce_level18_channel_follows_substrate_and_temperature() {
    // XyceNF 7.10.0, DC VG 4.5 4.5 1. Only the channel and its thermal
    // inputs change, with the default series drift branch in every case.
    for (temp, bulk, card, expected) in [
        (-25, 0.0, "VTO=4", -1.016025013215),
        (127, 0.0, "VTO=4", -0.724366225097),
        (127, 0.0, "VTO=4 MDTEMP=1 KVT=.01", -1.986894688524),
        (127, 0.0, "VTO=4 MDTEMP=1 KVT=-.01", -0.001681963318),
        (27, 0.0, "VTO=4 GAMMAS0=.4 GAMMAL0=.2", -0.866396974180),
        (27, -0.5, "VTO=4 NSUB=4.6e16", -0.0141843177174),
        (27, -0.5, "NSUB=4.6e16 PHI=.6", -1.843572369495),
        (27, -0.5, "", -10.27059066299),
    ] {
        let deck = xyce_level18_bare_deck(10.0, 4.5, Some(bulk), &format!("TEMP={temp}"), "")
            .replace("VTO=4.0", card);
        let [actual] = xyce_level18_currents(&deck, ["vd"]);
        assert!(
            (actual / expected - 1.0).abs() < 1e-5,
            "{deck}: {actual} vs {expected}"
        );
    }
}

#[test]
fn xyce_level18_uses_drawn_length_and_parallel_width_for_body_effect() {
    let drain = |size: &str, model: &str| {
        let deck =
            xyce_level18_bare_deck(10.0, 4.5, Some(-0.5), "", model).replace("W=0.25 L=3u", size);
        xyce_level18_currents(&deck, ["vd"])[0]
    };
    // XyceNF 7.10.0 defaults W to 100 µm.
    assert!((drain("L=3u", "") + 2.685_352_798_119_362e-4).abs() < 1e-10);
    // L0=W0=100u. LGAMMAS*(1-L0/L) and WGAMMAS*(1-W0/(W*M)) cancel.
    let size = "W=40u L=200u M=2";
    let scaled = drain(size, "LD=10u LGAMMAS=.1 WGAMMAS=.2");
    assert!((scaled / drain(size, "LD=10u") - 1.0).abs() < 1e-8);
}

#[test]
fn xyce_level18_sheet_resistance_scales_only_the_external_series_arms() {
    let deck = |model| xyce_level18_bare_deck(10.0, 4.5, None, "M=2 NRD=2 NRS=4", model);
    let current = |text: &str| xyce_level18_currents(text, ["vd"])[0];
    let explicit = deck("").replace("M1 d g 0 0", "Rd d di .5\nRs si 0 1\nM1 di g si 0");
    let actual = current(&deck("RSH=.5"));
    assert!((actual / current(&explicit) - 1.0).abs() < 1e-6);
    let overrides = current(&deck("RSH=.5 RD=1 RS=2"));
    assert!((overrides / current(&deck("RD=1 RS=2")) - 1.0).abs() < 1e-8);
}

/// Xyce's RD and RS default to zero on a LEVEL=18 card: at VG=4.5 V and
/// VD=10 V the device draws Xyce 7.10's 0.88322517738 A, where the
/// constructor's 0.1 and 0.01 ohm left it at 0.84372 A.
#[test]
fn xyce_level18_series_resistances_default_to_zero_as_xyce_does() {
    let [current] = xyce_level18_currents(&xyce_level18_bare_deck(10.0, 4.5, None, "", ""), ["vd"]);
    let expected = -8.832_251_773_816_486e-1;
    assert!(
        (current / expected - 1.0).abs() < 1e-8,
        "{current:.12e} vs Xyce {expected:.12e}"
    );
}

#[test]
fn xyce_level18_uses_both_diffusion_areas_or_falls_back_to_is() {
    // XyceNF 7.10.0. The default 80 mΩ drift arm makes the drain
    // junction voltage slightly different from the source's.
    for (temp, areas, vd, vb) in [
        (27, "AD=1p AS=3p", 1.485349072722e-3, -5.961916222488e-3),
        (65, "AD=1p AS=3p", 2.87150087587e-2, -1.21929061150e-1),
        (27, "AD=1p AS=0", 7.46077307707e-6, -1.49217183267e-5),
    ] {
        let deck = xyce_level18_bare_deck(
            0.0,
            0.0,
            Some(0.5),
            &format!("M=3 TEMP={temp} {areas}"),
            "IS=1e-14 JS=2",
        );
        let [drain, bulk] = xyce_level18_currents(&deck, ["vd", "vb"]);
        assert!((drain / vd - 1.0).abs() < 1e-6, "{temp}: {drain} vs {vd}");
        assert!((bulk / vb - 1.0).abs() < 1e-6, "{temp}: {bulk} vs {vb}");
    }
}

/// Xyce loads a LEVEL=18 card's bulk-source and bulk-drain junctions
/// (IS=1e-14, linear at M*(IS*N2/Vt + GMIN) in reverse) and its D1 body
/// diode (D1IS=1e-14, GMIN across it, not scaled by M) on every card. The
/// values are Xyce 7.10's.
#[test]
fn xyce_level18_loads_its_bulk_junctions_and_body_diode_as_xyce_does() {
    let check = |deck: String, branch: &str, xyce: f64, tolerance: f64| {
        let [got] = xyce_level18_currents(&deck, [branch]);
        assert!(
            (got - xyce).abs() <= tolerance,
            "I({branch}) {got:.12e} vs Xyce {xyce:.12e}\n{deck}"
        );
    };
    let off = |vd, instance, model| xyce_level18_bare_deck(vd, 0.0, None, instance, model);
    // A drain below the source conducts through the bulk-drain junction and
    // D1 together; M scales the junction and not D1. The milliampere points
    // agree to within Newton's 1e-12 A ABSTOL.
    check(off(-0.8, "", ""), "vd", 4.344_318_562_953_419e-1, 1e-10);
    check(off(-0.7, "", ""), "vd", 1.125_229_984_440_544_5e-2, 1e-12);
    check(off(-0.6, "", ""), "vd", 2.375_512_732_481_249_4e-4, 1e-12);
    check(off(-0.8, "M=2", ""), "vd", 5.208_221_227_253_373e-1, 1e-10);
    check(off(-0.6, "M=2", ""), "vd", 3.562_179_348_575_622e-4, 1e-12);
    // N2 is the bulk junctions' emission coefficient.
    let n2 = "IS=1e-12 D1IS=1e-20 N2=2";
    check(off(-0.4, "", n2), "vd", 6.087_831_414_210_44e-1, 1e-10);
    check(off(-0.2, "", n2), "vd", 5.206_237_724_614_276e-6, 1e-12);
    // An off device leaks through the reverse bulk-drain junction and D1's
    // GMIN. The currents agree to the 5e-14 A that rounding on the 0.08 ohm
    // drift branch leaves at 10 V: with IS=D1IS=1e-20 and GMIN=1e-20 Xyce
    // draws -4.1e-18 A and RSpice -4.3e-14 A at every drain voltage.
    check(off(10.0, "", ""), "vd", -2.387_635_045_916_864_5e-11, 5e-14);
    check(
        off(10.0, "M=2", ""),
        "vd",
        -3.774_270_171_784_470_5e-11,
        5e-14,
    );
    // A biased bulk draws its junctions' currents through its own source.
    let biased = |vd, vg, vb| xyce_level18_bare_deck(vd, vg, Some(vb), "", "");
    check(
        biased(5.0, 0.0, -1.0),
        "vd",
        -1.332_981_214_629_903e-11,
        5e-14,
    );
    check(
        biased(5.0, 0.0, -1.0),
        "vb",
        9.706_445_080_437_045e-12,
        1e-20,
    );
    check(
        biased(5.0, 0.0, 0.55),
        "vd",
        -1.118_052_614_376_454_7e-11,
        5e-14,
    );
    check(
        biased(5.0, 0.0, 0.55),
        "vb",
        -1.718_856_828_894_541_4e-5,
        1e-17,
    );
    check(
        biased(10.0, 4.5, -1.0),
        "vd",
        -5.159_055_673_010_903e-1,
        1e-8,
    );
    check(
        biased(10.0, 4.5, -1.0),
        "vb",
        1.658_200_390_113_622e-11,
        1e-18,
    );
}

#[test]
fn xyce_level18_vdmos_d1is_dc_current_matches_xyce_gold() {
    // Custom Xyce 7.10 LEVEL=18 oracle. The channel and bulk diodes are off;
    // D1IS/D1N supply the drain-source diode current at V(D)=-0.5 V.
    assert_op_vd_current(
        "VDMOS D1IS DC current",
        xyce_vdmos_d1is_dc_deck(),
        2.486_981_754_870e-4,
        1.0e-7,
        0.02,
    );
}

#[test]
fn xyce_level18_vdmos_d1is_current_uses_external_drain_source_nodes_with_rd() {
    // Custom Xyce 7.10 LEVEL=18 oracle. With D1RS=0, D1Prime aliases the
    // source node and the D1 current is controlled by the external drain-source
    // voltage even when RD creates a separate channel drain node.
    assert_op_vd_current(
        "VDMOS D1IS external-node DC current",
        xyce_vdmos_d1is_external_rd_dc_deck(),
        2.486_981_754_870e-4,
        1.0e-7,
        0.02,
    );
}

#[test]
fn xyce_level18_vdmos_d1is_temperature_scaling_matches_xyce_gold() {
    // XyceNF 7.10.0 LEVEL=18 oracle at `.OPTIONS TEMP=75`. The channel,
    // body junctions, D1 capacitance, and D1 recombination are disabled; the
    // current increase comes from D1EG/D1XTI temperature scaling of D1IS.
    assert_op_vd_current(
        "VDMOS D1IS temperature DC current",
        xyce_vdmos_d1is_temp_dc_deck(),
        1.276_022_408_751e-5,
        1.0e-8,
        0.02,
    );
}

#[test]
fn xyce_level18_vdmos_d1tnom_is_ignored_like_xyce() {
    // XyceNF 7.10.0 parses D1TNOM but overwrites the D1 nominal temperature
    // with model/general TNOM during VDMOS temperature setup, so D1TNOM=500
    // gives the same result as the D1TNOM=300.15 oracle above.
    assert_op_vd_current(
        "VDMOS D1TNOM compatibility",
        xyce_vdmos_d1is_temp_ignores_d1tnom_dc_deck(),
        1.276_022_408_751e-5,
        1.0e-8,
        0.02,
    );
}

#[test]
fn xyce_level18_vdmos_d1tt_diffusion_charge_current_matches_xyce_gold() {
    // Custom Xyce 7.10 LEVEL=18 oracle with D1CJO=0. The current comes from
    // D1TT * d(D1 diode current)/dt plus the D1 diode's own F-vector current.
    assert_lead_current(&LeadCurrentOracle {
        label: "VDMOS D1TT diffusion-charge current",
        deck: xyce_vdmos_d1tt_displacement_deck(),
        tstop: 5.0e-7,
        tstep: 1.0e-9,
        branch: "vd",
        floor: 1.0e-9,
        rel: 0.08,
        rows: &[
            (1.0e-9, -2.431_417_443_665e-7),
            (5.0e-7, 2.429_284_656_863e-7),
        ],
    });
}

#[test]
fn xyce_level18_vdmos_d1rs_series_resistance_matches_xyce_gold() {
    // XyceNF 7.10.0, same deck with `.print dc I(VD)`: D1RS creates the
    // internal D1Prime node and the source-to-D1Prime series resistor.
    assert_op_vd_current(
        "VDMOS D1RS DC current",
        xyce_vdmos_d1rs_dc_deck(),
        2.934_812_120_323e-3,
        1.0e-7,
        0.01,
    );
}

#[test]
fn xyce_level18_vdmos_d1bv_breakdown_sweep_matches_xyce_gold() {
    // XyceNF 7.10.0 LEVEL=18 oracle with the channel, body junctions, and D1
    // capacitance disabled. Positive V(D) reverse-biases the NMOS D1 diode and
    // exercises the D1BV/D1IBV breakdown branch.
    assert_vd_sweep(
        "VDMOS D1BV",
        xyce_vdmos_d1bv_dc_deck(),
        (4.8, 5.2, 0.1),
        1.0e-8,
        0.01,
        &[
            (4.8, -4.382_590_423_942e-7),
            (4.9, -2.093_463_558_774e-5),
            (5.0, -9.999_998_284_057e-4),
            (5.1, -4.776_771_263_204e-2),
            (5.2, -2.281_754_761_633e0),
        ],
    );
}

#[test]
fn xyce_level18_vdmos_d1isr_recombination_sweep_matches_xyce_gold() {
    // XyceNF 7.10.0 LEVEL=18 oracle. D1IS is effectively zero, so these
    // currents are produced by the D1ISR/D1NR recombination branch.
    assert_vd_sweep(
        "VDMOS D1ISR",
        xyce_vdmos_d1isr_dc_deck(),
        (-0.1, -0.5, -0.1),
        1.0e-10,
        0.01,
        &[
            (-0.1, 5.609_795_121_782e-9),
            (-0.2, 4.184_665_157_401e-8),
            (-0.3, 2.755_209_847_088e-7),
            (-0.4, 1.767_890_920_031e-6),
            (-0.5, 1.116_161_891_449e-5),
        ],
    );
}

#[test]
fn xyce_level18_vdmos_d1isr_uses_temperature_adjusted_junction_potential() {
    // XyceNF 7.10.0 LEVEL=18 oracle at `.OPTIONS TEMP=125`. D1ISR itself is
    // not temperature-scaled; the change comes from Xyce's temperature-adjusted
    // D1 junction potential inside the recombination branch.
    assert_vd_sweep(
        "VDMOS D1ISR temperature",
        xyce_vdmos_d1isr_temp_vj_dc_deck(),
        (-0.2, -0.6, -0.1),
        1.0e-10,
        0.01,
        &[
            (-0.2, 1.190_738_301_889e-8),
            (-0.3, 3.496_394_285_535e-8),
            (-0.4, 9.409_914_786_095e-8),
            (-0.5, 8.502_072_926_059e-7),
            (-0.6, 4.883_260_151_444e-6),
        ],
    );
}

#[test]
fn xyce_level18_vdmos_d1ikf_high_injection_sweep_matches_xyce_gold() {
    // XyceNF 7.10.0 LEVEL=18 oracle. The channel, body junctions, and D1
    // recombination branch are disabled; D1IKF attenuates the forward D1 diode
    // current once it approaches the high-injection knee.
    assert_vd_sweep(
        "VDMOS D1IKF",
        xyce_vdmos_d1ikf_dc_deck(),
        (-0.3, -0.6, -0.1),
        1.0e-10,
        0.01,
        &[
            (-0.3, 1.084_040_785_745e-7),
            (-0.4, 4.222_063_023_553e-6),
            (-0.5, 4.889_629_084_493e-5),
            (-0.6, 3.445_250_854_548e-4),
        ],
    );
}

#[test]
fn xyce_level18_vdmos_rd_plus_drift_matches_xyce_gold_current() {
    let netlist = Netlist::parse(xyce_vdmos_rd_plus_drift_dc_deck()).expect("deck parses");
    let sweep2 = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Dc { sweep2, .. } => sweep2.clone(),
            _ => None,
        })
        .expect("second sweep captured");
    let results = Engine::new(SimulationConfig::default())
        .run_dc_sweep2_with_abort(
            &netlist,
            "vd",
            DcSweepRange {
                start: 10.0,
                stop: 10.0,
                step: 1.0,
            },
            Some(&sweep2),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("xyce VDMOS RD plus drift deck solves");
    assert_eq!(results.len(), 1);

    let current = results[0]
        .1
        .branch_current_named("vid")
        .unwrap_or_else(|| panic!("missing VID branch in {:?}", results[0].1.branch_names));
    let expected_current = 8.224_834_09;
    let abs = (current - expected_current).abs();
    let tol = 2.0e-7;
    assert!(
        abs <= tol,
        "VDMOS RD+drift DC current mismatch: rspice={current:.12e} xyce={expected_current:.12e} abs={abs:.3e} tol={tol:.3e}"
    );
}

#[test]
fn xyce_level18_mtb60p06v_pmos_dc_matches_xyce_gold_current() {
    let netlist = Netlist::parse(xyce_mtb60p06v_dc_deck()).expect("deck parses");
    let sweep2 = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Dc { sweep2, .. } => sweep2.clone(),
            _ => None,
        })
        .expect("second sweep captured");
    let results = Engine::new(SimulationConfig::default())
        .run_dc_sweep2_with_abort(
            &netlist,
            "vd",
            DcSweepRange {
                start: 0.0,
                stop: -5.0,
                step: -0.5,
            },
            Some(&sweep2),
            &rspice_core::abort_signal::NoAbort,
        )
        .expect("xyce MTB60P06V sweep solves");

    // Xyce 7.10 regression `VDMOS_DC/mtb60p06v.cir.prn`.
    let reference = [
        -1.538_846_75e-25,
        -1.224_691_37e-1,
        -1.253_887_55e-1,
        -1.282_433_03e-1,
        -1.310_970_84e-1,
        -1.339_501_10e-1,
        -1.368_023_84e-1,
        -1.396_539_04e-1,
        -1.425_046_73e-1,
        -1.453_546_89e-1,
        -1.482_039_54e-1,
        -1.373_249_06e-25,
        -6.343_194_77e-1,
        -6.698_572_90e-1,
        -6.852_069_24e-1,
        -7.003_324_13e-1,
        -7.154_463_50e-1,
        -7.305_509_36e-1,
        -7.456_462_05e-1,
        -7.607_321_67e-1,
        -7.758_088_34e-1,
        -7.908_762_16e-1,
        -1.229_865_71e-25,
        -1.344_187_67,
        -1.632_119_26,
        -1.684_026_70,
        -1.721_646_28,
        -1.758_540_00,
        -1.795_365_67,
        -1.832_154_78,
        -1.868_908_89,
        -1.905_628_14,
        -1.942_312_60,
        -1.114_755_12e-25,
        -1.941_928_41,
        -2.840_431_51,
        -3.054_842_83,
        -3.138_194_45,
        -3.206_651_94,
        -3.273_499_83,
        -3.340_109_63,
        -3.406_621_33,
        -3.473_049_32,
        -3.539_395_23,
    ];
    assert_eq!(results.len(), reference.len());

    let mut worst = (0usize, 0.0_f64, 0.0_f64, 0.0_f64, 0.0_f64);
    for (idx, ((_, result), expected)) in results.iter().zip(reference).enumerate() {
        let got = result
            .branch_current_named("vid")
            .unwrap_or_else(|| panic!("missing VID branch in {:?}", result.branch_names));
        let abs = (got - expected).abs();
        // This deck omits GAMMAS0 but supplies NSUB; Xyce derives GAMMAS0
        // from NSUB/TOX before evaluating the LEVEL=18 UCCM channel.
        let tolerance = 1.0e-4 * expected.abs().max(1.0);
        let rel = abs / expected.abs().max(1.0e-30);
        if abs / tolerance > worst.3 {
            worst = (idx, got, expected, abs / tolerance, rel);
        }
    }
    assert!(
        worst.3 <= 1.0,
        "Xyce MTB60P06V worst row {}: rspice={:.12e} xyce={:.12e} tol_ratio={:.3e} rel={:.3e}",
        worst.0,
        worst.1,
        worst.2,
        worst.3,
        worst.4
    );
}

#[test]
fn ngspice_vdmos_model_routes_to_same_native_device() {
    let deck = "* ngspice vdmos native\n\
                vd d 0 dc 12\n\
                vg g 0 dc 8\n\
                vs s 0 dc 0\n\
                m1 d g s irf130\n\
                .model irf130 vdmos nchan vto=3.5 kp=2 rd=0 rs=0.005 lambda=0\n\
                .op\n\
                .end\n";

    let report = run_report(deck);
    let m1 = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 op entry");
    assert_eq!(m1.device_kind, "VDMOS");
}

#[test]
fn ngspice_vdmosn_and_vdmosp_aliases_route_to_native_device() {
    for (model_type, drain_bias, gate_bias, expected_id_sign) in
        [("vdmosn", 12.0, 8.0, 1.0), ("vdmosp", -12.0, -8.0, -1.0)]
    {
        let deck = format!(
            "* ngspice {model_type} native alias\n\
             vd d 0 dc {drain_bias}\n\
             vg g 0 dc {gate_bias}\n\
             vs s 0 dc 0\n\
             m1 d g s dmod\n\
             .model dmod {model_type} vto=3.5 kp=2 rd=0 rs=0.005 lambda=0\n\
             .op\n\
             .end\n"
        );

        let report = run_report(&deck);
        let m1 = report
            .entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
            .unwrap_or_else(|| panic!("{model_type} m1 op entry"));
        assert_eq!(m1.device_kind, "VDMOS");

        let id = m1
            .params
            .iter()
            .find_map(|(name, value)| (*name == "id").then_some(*value))
            .unwrap_or_else(|| panic!("{model_type} id op value"));
        assert!(
            id.is_finite() && id * expected_id_sign > 0.0,
            "{model_type} should preserve native channel polarity, got id={id}"
        );
    }
}

#[test]
fn ngspice_vdmos_rejects_non_numeric_native_model_params() {
    let deck = "* ngspice vdmos non-numeric model param\n\
                vd d 0 dc 12\n\
                vg g 0 dc 8\n\
                vs s 0 dc 0\n\
                m1 d g s irf130\n\
                .model irf130 vdmos nchan vto=3.5 kp=\"2\" rd=0 rs=0.005 lambda=0\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("VDMOS non-numeric KP deck parses");

    let message = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("non-numeric VDMOS model param must fail closed before native defaults")
        .to_string();

    assert!(
        message.contains("VDMOS")
            && message.contains("KP")
            && message.contains("non-numeric")
            && message.contains("finite numeric literal"),
        "unexpected non-numeric VDMOS KP error: {message}"
    );
}

#[test]
fn ngspice_vdmos_accepts_ltspice_mfg_catalog_metadata() {
    let deck = "* exact LTspice-style VDMOS metadata compatibility\n\
                vd d 0 dc 10\n\
                vg g 0 dc 10\n\
                m1 d g 0 0 2n7002\n\
                .model 2N7002 VDMOS(Rg=3 Vto=1.6 Rd=0 Rs=.75 Rb=.14 Kp=.17 mtriode=1.25 Cgdmax=80p Cgdmin=12p Cgs=50p Cjo=50p Is=.04p mfg=Fairchild Vds=60 Ron=2 Qg=1.5n)\n\
                .op\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("LTspice VDMOS metadata deck parses");
    let (_result, report) = Engine::new(SimulationConfig::default())
        .run_dc_op_with_report(&netlist)
        .expect("bare MFG metadata must not block the electrical model");

    let m1 = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("m1 operating-point entry");
    let id = m1
        .params
        .iter()
        .find_map(|(name, value)| (*name == "id").then_some(*value))
        .expect("m1 drain current");
    assert!(
        (id - 3.120_85).abs() < 2.0e-4,
        "catalog metadata must not perturb LTspice/ngspice VDMOS behavior, got id={id}"
    );
}

fn portable_vdmos_model_card() -> &'static str {
    ".model dut VDMOS (NCHAN VTO=2 KP=0.2 RD=2.35 RS=0 RG=0 LAMBDA=0.02\n\
     + MTRIODE=1.4 SUBSHIFT=0.04 KSUBTHRES=0.1\n\
     + CGS=27.5p CGDMIN=2.795p CGDMAX=24.6p A=1.2\n\
     + IS=0.25n RB=0.15 N=1.5 TT=123n\n\
     + CJO=10.44p VJ=1.11 M=0.5 FC=0.5 TNOM=25)"
}

#[test]
fn ngspice_vdmos_standard_body_diode_parameters_use_external_terminals() {
    let deck = format!(
        "* portable VDMOS body-diode operating point\n\
         .options temp=25 tnom=25\n\
         ibody d 0 dc 0.3\n\
         vg g 0 dc 0\n\
         m1 d g 0 0 dut\n\
         {}\n\
         .op\n\
         .end\n",
        portable_vdmos_model_card()
    );

    let netlist = Netlist::parse(&deck).expect("body-diode deck parses");
    let (result, report) = Engine::new(SimulationConfig::default())
        .run_dc_op_with_report(&netlist)
        .expect("body-diode operating point converges");
    let drain = result.try_voltage_named("d").expect("drain voltage");
    assert!(
        (drain + 0.850_677).abs() < 3.0e-5,
        "portable VDMOS body diode should match ngspice at 0.3 A, got V(d)={drain}"
    );
    let m1 = report
        .entries
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case("m1"))
        .expect("M1 operating-point report");
    let diode_current = m1
        .params
        .iter()
        .find_map(|(name, value)| (*name == "idiode").then_some(*value))
        .expect("M1 body-diode current report");
    assert!(
        (diode_current - 0.3).abs() < 1.0e-4,
        "body-diode report must use the internal RB junction voltage, got {diode_current} A"
    );
    let power = m1
        .params
        .iter()
        .find_map(|(name, value)| (*name == "power").then_some(*value))
        .expect("M1 power report");
    assert!(
        (power - 0.255_196).abs() < 2.0e-5,
        "body-diode power must include the external diode branch, got {power} W"
    );
}

#[test]
fn ngspice_vdmos_standard_mtriode_channel_matches_reference_operating_points() {
    for (gate_voltage, drain_current, expected_drain) in
        [(10.0, 0.5, 1.402_885), (4.5, 0.075, 0.288_475)]
    {
        let deck = format!(
            "* portable VDMOS MTRIODE operating point\n\
             .options temp=25 tnom=25\n\
             ion 0 d dc {drain_current}\n\
             vg g 0 dc {gate_voltage}\n\
             m1 d g 0 0 dut\n\
             {}\n\
             .op\n\
             .end\n",
            portable_vdmos_model_card()
        );
        let drain = vdmos_dc_node_voltage(&deck, "d");
        assert!(
            (drain - expected_drain).abs() < 1.0e-6,
            "portable MTRIODE channel mismatch at VGS={gate_voltage} V, ID={drain_current} A: V(d)={drain}"
        );
    }
}

/// The drain current of a VDMOS card biased at `vov` over its 1 V threshold.
fn subthres_drain_current(card: &str, reading: &str, vov: f64, vds: f64) -> f64 {
    let deck = format!(
        "* VDMOS subthres\n\
         .options rspice_source={reading}\n\
         .model P VDMOS(Vto=1 {card})\n\
         Vd d 0 {vds}\n\
         Vg g 0 {gate}\n\
         M1 d g 0 0 P\n\
         .op\n\
         .end\n",
        gate = 1.0 + vov,
    );
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("deck runs");
    let drain = result
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("vd"))
        .expect("the drain source has a branch");
    -result.branch_currents[drain]
}

#[test]
fn ltspice_reads_vdmos_subthres_as_a_current_per_volt() {
    // Expected values: LTspice 26.1.1 batch.
    let close = |card: &str, vov: f64, vds: f64, expected: f64| {
        let id = subthres_drain_current(card, "ltspice", vov, vds);
        assert!(
            (id / expected - 1.0).abs() < 2.0e-3,
            "{card} at Vov {vov}, Vds {vds}: {id:e}, LTspice {expected:e}"
        );
    };
    let card = "Kp=.1 subthres=100u";
    close(card, 0.0, 5.0, 4.41786e-5);
    close(card, -0.1, 5.0, 7.89887e-7);
    close(card, 0.1, 5.0, 5.40536e-4);
    // Triode reads the same smoothed overdrive.
    close(card, 0.0, 0.01, 2.47249e-5);
    // Channel-length modulation enters the current the slope is solved at.
    close("Kp=.1 subthres=100u lambda=.1", 0.0, 1.0, 4.43413e-5);
    close("Kp=.1 subthres=100u lambda=.1", -0.1, 5.0, 8.76921e-7);
    // A slope the card gives directly wins, whichever is written first.
    close("Kp=.1 subthres=100u ksubthres=10m", 0.0, 5.0, 2.40237e-6);
    close("Kp=.1 ksubthres=10m subthres=100u", 0.0, 5.0, 2.40237e-6);
    // The slope holds at its two limits.
    let at_zero = |ratio: f64| {
        let card = format!("Kp=1 subthres={ratio}");
        (2.0 * subthres_drain_current(&card, "ltspice", 0.0, 50.0)).sqrt() / 2.0_f64.ln()
    };
    assert!((at_zero(1.0e-5) / 0.0272207 - 1.0).abs() < 1.0e-3);
    assert!((at_zero(1.0) / 0.668895 - 1.0).abs() < 1.0e-3);
    // Below 3.75e-6 of Kp the parameter does nothing at all.
    assert!(at_zero(3.0e-6) < 1.0e-3);
}

#[test]
fn qspice_reads_vdmos_subthres_as_the_slope_in_volts() {
    // QSPICE batch: 2.4023e-4 at Vov = 0 for Kp=.1 subthres=100m.
    let id = subthres_drain_current("Kp=.1 subthres=100m", "qspice", 0.0, 5.0);
    assert!((id / 2.4023e-4 - 1.0).abs() < 2.0e-3, "{id:e}");
    let unset = Netlist::parse("* default\nV1 a 0 1\nR1 a 0 1k\n.op\n.end\n").unwrap();
    assert!(!unset.options.vdmos_subthres_is_ltspice);
}

#[test]
fn a_vdmos_channel_over_temperature_matches_its_dialects_simulator() {
    // Unchanged ngspice 47 reference results for this same deck/model are
    // V(D)=0.601032997 V at 25 C and V(D)=0.9492869 V at 125 C. QSPICE 80
    // gives 0.601032980 V and 0.945946786 V: its threshold falls as the part
    // warms. The card intentionally relies on standard VDMOS's default
    // MU=-1.5.
    let model = r#".model 2N7000 VDMOS (NCHAN VTO=2.555 KP=0.65 RD=0 RS=0 RG=0 LAMBDA=0.005
+ MTRIODE=1.0105 THETA=0.6253 SUBSHIFT=0 KSUBTHRES=0.29069
+ CGS=16p CGDMIN=2.36p CGDMAX=37.71p A=0.336
+ IS=0.1p RB=0.137 N=1.09 TT=0
+ CJO=40.17p VJ=0.071 M=0.298 FC=0.5 TNOM=25)"#;
    for (dialect, temperature, expected_drain) in [
        (SpiceDialect::Ngspice, 25.0, 0.601_032_997),
        (SpiceDialect::Ngspice, 125.0, 0.949_286_9),
        (SpiceDialect::BestAvailable, 25.0, 0.601_032_980),
        (SpiceDialect::BestAvailable, 125.0, 0.945_946_786),
    ] {
        let deck = format!(
            "* standard VDMOS channel temperature oracle\n\
             .options temp={temperature} tnom=25\n\
             vg g 0 dc 10\n\
             itest 0 d dc 0.5\n\
             m1 d g 0 0 2N7000\n\
             {model}\n\
             .op\n\
             .end\n"
        );
        let drain = vdmos_op_node_voltage(&deck, "d", dialect);
        let relative_error = (drain - expected_drain).abs() / expected_drain;
        assert!(
            relative_error < 2.0e-5,
            "standard VDMOS temperature mismatch at {temperature} C in {dialect:?}: rspice={drain:.12e} expected={expected_drain:.12e} relative_error={relative_error:.3e}"
        );
    }
}

#[test]
fn ngspice_vdmos_standard_capacitance_parameters_match_table_points() {
    let ciss_crss_deck = format!(
        "* portable VDMOS Ciss/Crss at VDS=10 V\n\
         .options temp=25 tnom=25\n\
         vd d 0 dc 10 ac 0\n\
         vg g 0 dc 0 ac 1\n\
         m1 d g 0 0 dut\n\
         {}\n\
         .ac lin 1 1Meg 1Meg\n\
         .end\n",
        portable_vdmos_model_card()
    );
    let netlist = Netlist::parse(&ciss_crss_deck).expect("Ciss/Crss deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0e6])
        .expect("Ciss/Crss deck runs")
        .pop()
        .expect("one Ciss/Crss point");
    let omega = 2.0 * std::f64::consts::PI * 1.0e6;
    let ciss = ac_branch_current_named(&point, "vg").im.abs() / omega;
    let crss = ac_branch_current_named(&point, "vd").im.abs() / omega;

    let coss_deck = format!(
        "* portable VDMOS Coss at VDS=10 V\n\
         .options temp=25 tnom=25\n\
         vd d 0 dc 10 ac 1\n\
         vg g 0 dc 0 ac 0\n\
         m1 d g 0 0 dut\n\
         {}\n\
         .ac lin 1 1Meg 1Meg\n\
         .end\n",
        portable_vdmos_model_card()
    );
    let netlist = Netlist::parse(&coss_deck).expect("Coss deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0e6])
        .expect("Coss deck runs")
        .pop()
        .expect("one Coss point");
    let coss = ac_branch_current_named(&point, "vd").im.abs() / omega;

    for (name, got, expected) in [
        ("Ciss", ciss, 31.000_188e-12),
        ("Crss", crss, 3.500_188e-12),
        ("Coss", coss, 6.800_120e-12),
    ] {
        let relative_error = (got - expected).abs() / expected;
        assert!(
            relative_error < 2.0e-4,
            "{name} standard VDMOS mapping moved: got {got:.12e} F, expected {expected:.12e} F"
        );
    }
}

#[test]
fn pchannel_vdmos_ac_capacitances_use_polarity_normalized_biases() {
    // ngspice 47 reference for these unchanged decks at 25 C:
    // Ciss=15.353823 pF, Crss=3.353823 pF, Coss=10.407530 pF.
    // A physical VDS=-25 V must deplete Cgd exactly as VDS=+25 V does
    // for the polarity-dual N-channel card.
    let model = ".model DUT VDMOS (PCHAN VTO=-2.35 KP=0.0405 RD=2.45 RS=2.45 RG=0 \
                 LAMBDA=0.005 MTRIODE=1 KSUBTHRES=0.29 CGS=12p \
                 CGDMIN=1.5p CGDMAX=28p A=0.22 IS=0.3p RB=0.3 N=1.3 TT=0 \
                 CJO=41p VJ=0.071 M=0.3 FC=0.5 TNOM=25)";
    let gate_deck = format!(
        "* P-channel VDMOS AC polarity oracle\n\
         .options temp=25 tnom=25\n\
         vd d 0 dc -25 ac 0\n\
         vg g 0 dc 0 ac 1\n\
         m1 d g 0 0 dut\n\
         {model}\n\
         .ac lin 1 1Meg 1Meg\n\
         .end\n"
    );
    let netlist = Netlist::parse(&gate_deck).expect("P-channel Ciss/Crss deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0e6])
        .expect("P-channel Ciss/Crss deck runs")
        .pop()
        .expect("one P-channel Ciss/Crss point");
    let omega = 2.0 * std::f64::consts::PI * 1.0e6;
    let ciss = ac_branch_current_named(&point, "vg").im.abs() / omega;
    let crss = ac_branch_current_named(&point, "vd").im.abs() / omega;

    let drain_deck = format!(
        "* P-channel VDMOS Coss AC polarity oracle\n\
         .options temp=25 tnom=25\n\
         vd d 0 dc -25 ac 1\n\
         vg g 0 dc 0 ac 0\n\
         m1 d g 0 0 dut\n\
         {model}\n\
         .ac lin 1 1Meg 1Meg\n\
         .end\n"
    );
    let netlist = Netlist::parse(&drain_deck).expect("P-channel Coss deck parses");
    let point = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0e6])
        .expect("P-channel Coss deck runs")
        .pop()
        .expect("one P-channel Coss point");
    let coss = ac_branch_current_named(&point, "vd").im.abs() / omega;

    for (name, got, expected) in [
        ("Ciss", ciss, 15.353_823e-12),
        ("Crss", crss, 3.353_823e-12),
        ("Coss", coss, 10.407_530e-12),
    ] {
        let relative_error = (got - expected).abs() / expected;
        assert!(
            relative_error < 2.0e-4,
            "{name} P-channel VDMOS AC polarity mismatch: got {got:.12e} F, expected ngspice-47 {expected:.12e} F"
        );
    }
}

#[test]
fn vdmos_process_keys_preserve_explicit_gate_charge() {
    let engine = Engine::default();
    for keys in [
        "",
        "TOX=50n",
        "VMAX=4e4",
        "UO=230",
        "VSAT=4e4",
        "U0=230",
        "TOX=50n VMAX=4e4 UO=230",
    ] {
        let deck = |source| {
            Netlist::parse(&format!(
                "VDMOS gate charge\nV1 g 0 {source}\nV2 d 0 12\nM1 d g 0 0 vd\n\
             .model vd VDMOS(VTO=2 KP=.5 CGS=1n {keys})\n.end\n"
            ))
            .unwrap()
        };
        let ac = engine.run_ac(&deck("DC 0 AC 1"), &[1e6]).unwrap();
        let current = ac_branch_current_named(&ac[0], "V1");
        let expected = rspice_core::Complex64::new(0.0, -std::f64::consts::TAU * 1e-3);
        assert!((current - expected).norm() < 1e-10, "{keys}: {current}");

        // Integrate the interior of the 1 V/us ramp, away from its two
        // endpoint discontinuities. Half a volt on 1 nF transfers 0.5 nC.
        let tran = engine.run_tran(&deck("PWL(0 0 1u 1)"), 1e-6, 1e-8).unwrap();
        let current = tran.try_branch_current_waveform_named("V1").unwrap();
        let mut charge = 0.0;
        for interval in tran.time.windows(2) {
            let start = interval[0].max(0.25e-6);
            let end = interval[1].min(0.75e-6);
            if start < end {
                charge -= 0.5
                    * (end - start)
                    * (interpolate(&tran.time, current, start)
                        + interpolate(&tran.time, current, end));
            }
        }
        assert!((charge / 0.5e-9 - 1.0).abs() < 1e-3, "{keys}: {charge:e} C");
    }
}

#[test]
fn vdmos_participates_in_ac_small_signal_linearization() {
    let deck = "* vdmos ac small signal\n\
                vdd vdd 0 dc 12\n\
                vin g 0 dc 8 ac 1\n\
                rd vdd out 10\n\
                rs s 0 1m\n\
                m1 out g s 0 irf130 w=0.386 l=2.5u\n\
                .model irf130 nmos level=18 vto=3.5 rd=0 rs=0.005 lambda=0 kp=2\n\
                .op\n\
                .end\n";

    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let results = engine.run_ac(&netlist, &[1.0e3]).expect("ac runs");
    let out = ac_voltage_named(&results[0], "out");

    assert!(
        out.norm().is_finite() && out.norm() > 1.0e-3,
        "VDMOS common-source AC output should be driven by gm/caps, got {out}"
    );
}

#[test]
fn xyce_level18_vdmos_cbs_ac_current_matches_xyce_gold() {
    // Xyce 7.10 LEVEL=18 reference from the same deck with
    // `.PRINT AC FORMAT=NOINDEX IR(VB) II(VB)`. Unlike the transient path,
    // Xyce's AC linearization does not load the VDMOS CBS charge as a
    // small-signal capacitance; only the tiny diode conductance remains.
    let deck = xyce_vdmos_cbs_ac_deck();
    let netlist = Netlist::parse(&deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine
        .run_ac(&netlist, &[1.0e6])
        .expect("Xyce VDMOS CBS AC deck runs")
        .pop()
        .expect("one AC point");
    let current = ac_branch_current_named(&result, "vb");

    let expected = rspice_core::Complex64::new(-2.0e-12, 0.0);
    assert!(
        (current.re - expected.re).abs() < 1.0e-11,
        "VDMOS CBS AC real branch current mismatch: rspice={:.12e} xyce={:.12e}",
        current.re,
        expected.re
    );
    assert!(
        (current.im - expected.im).abs() < 1.0e-13,
        "VDMOS CBS AC imaginary branch current mismatch: rspice={:.12e} xyce={:.12e}",
        current.im,
        expected.im
    );
}

#[test]
fn xyce_level18_vdmos_ac_charge_branches_are_omitted_like_xyce() {
    // Xyce 7.10 LEVEL=18 references from isolated AC decks at 1 MHz with
    // `.PRINT AC FORMAT=NOINDEX IR(V*) II(V*)`. These charge parameters are
    // active in transient, but Xyce does not load them into its AC matrix.
    let cases = [
        (
            "CGSO",
            xyce_vdmos_ac_charge_branch_deck(
                "Cgso",
                "VD d 0 0",
                "VG g 0 0",
                "VS s 0 dc 0 ac 1",
                "VB b 0 0",
                "+ CGSO=1e-7\n+ CGDO=0\n+ CGBO=0\n+ CBD=0\n+ CBS=0\n+ CJ=0\n+ CJSW=0\n+ D1CJO=0",
                "VR(s) VI(s) IR(VS) II(VS) IM(VS) IP(VS)",
            ),
            "vs",
            -1.0e-12,
        ),
        (
            "CGDO",
            xyce_vdmos_ac_charge_branch_deck(
                "Cgdo",
                "VD d 0 dc 0 ac 1",
                "VG g 0 0",
                "VS s 0 0",
                "VB b 0 0",
                "+ CGSO=0\n+ CGDO=1e-7\n+ CGBO=0\n+ CBD=0\n+ CBS=0\n+ CJ=0\n+ CJSW=0\n+ D1CJO=0",
                "VR(d) VI(d) IR(VD) II(VD) IM(VD) IP(VD)",
            ),
            "vd",
            -2.000_177_80e-12,
        ),
        (
            "CGBO",
            xyce_vdmos_ac_charge_branch_deck(
                "Cgbo",
                "VD d 0 0",
                "VG g 0 dc 0 ac 1",
                "VS s 0 0",
                "VB b 0 0",
                "+ CGSO=0\n+ CGDO=0\n+ CGBO=1e-5\n+ CBD=0\n+ CBS=0\n+ CJ=0\n+ CJSW=0\n+ D1CJO=0",
                "VR(g) VI(g) IR(VG) II(VG) IM(VG) IP(VG)",
            ),
            "vg",
            0.0,
        ),
        (
            "CBD",
            xyce_vdmos_ac_charge_branch_deck(
                "Cbd",
                "VD d 0 0",
                "VG g 0 0",
                "VS s 0 0",
                "VB b 0 dc 0 ac 1",
                "+ CGSO=0\n+ CGDO=0\n+ CGBO=0\n+ CBD=1e-7\n+ CBS=0\n+ CJ=0\n+ CJSW=0\n+ D1CJO=0",
                "VR(b) VI(b) IR(VB) II(VB) IM(VB) IP(VB)",
            ),
            "vb",
            -2.0e-12,
        ),
        (
            "D1CJO",
            xyce_vdmos_ac_charge_branch_deck(
                "D1cjo",
                "VD d 0 dc 0 ac 1",
                "VG g 0 0",
                "VS s 0 0",
                "VB b 0 0",
                "+ CGSO=0\n+ CGDO=0\n+ CGBO=0\n+ CBD=0\n+ CBS=0\n+ CJ=0\n+ CJSW=0\n+ D1CJO=1e-7\n+ D1VJ=1\n+ D1M=0.5\n+ D1FC=0.5",
                "VR(d) VI(d) IR(VD) II(VD) IM(VD) IP(VD)",
            ),
            "vd",
            -2.000_177_80e-12,
        ),
    ];

    for (label, deck, branch, expected_real) in cases {
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_ac(&netlist, &[1.0e6])
            .unwrap_or_else(|err| panic!("{label} AC deck runs: {err}"))
            .pop()
            .expect("one AC point");
        let current = ac_branch_current_named(&result, branch);
        assert!(
            (current.re - expected_real).abs() < 1.0e-10,
            "{label} AC real branch current mismatch: rspice={:.12e} xyce={:.12e}",
            current.re,
            expected_real
        );
        assert!(
            current.im.abs() < 1.0e-13,
            "{label} AC imaginary branch current mismatch: rspice={:.12e} xyce=0",
            current.im
        );
    }
}

/// Cross-coupled VDMOS pair with two stable DC operating points. Which one the
/// solver reports is exactly what the `OFF` instance keyword is there to
/// decide: vdmosload.c:116 takes the `vgs = vds = 0` MODEINITJCT arm for a
/// marked instance in every compatibility mode.
fn vdmos_bistable_deck(off_instance: &str) -> String {
    let annotate = |instance: &str| {
        if instance == off_instance { " OFF" } else { "" }
    };
    format!(
        "* cross-coupled VDMOS bistable steered by the OFF keyword\n\
         vdd vdd 0 dc 5\n\
         r1 vdd d1 10k\n\
         r2 vdd d2 10k\n\
         m1 d1 d2 0 0 irf130 w=0.386 l=2.5u{}\n\
         m2 d2 d1 0 0 irf130 w=0.386 l=2.5u{}\n\
         .model irf130 nmos level=18\n\
         + CV=1 CVE=1 VTO=3.5 RD=0 RS=0.005 LAMBDA=0 M=3 SIGMA0=0\n\
         + UO=230 VMAX=4e4 DELTA=5 TOX=50nm\n\
         .op\n\
         .end\n",
        annotate("m1"),
        annotate("m2")
    )
}

fn vdmos_dc_node_voltage(deck: &str, node: &str) -> f64 {
    vdmos_op_node_voltage(deck, node, SpiceDialect::BestAvailable)
}

fn vdmos_op_node_voltage(deck: &str, node: &str, dialect: SpiceDialect) -> f64 {
    let netlist = Netlist::parse(deck).expect("VDMOS deck parses");
    let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_dc_op(&netlist)
        .expect("VDMOS operating point converges");
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("missing voltage for node {node}"))
}

/// The drain current of a VDMOS `card` at `celsius`.
fn vdmos_drain_current_at(
    card: &str,
    vgs: f64,
    vds: f64,
    celsius: f64,
    dialect: SpiceDialect,
) -> f64 {
    let deck = format!(
        "* threshold over temperature\n\
         VG g 0 {vgs}\nVD d s {vds}\nVS s 0 0\n\
         M1 d g 0 M\n.model M VDMOS({card})\n\
         H1 0 i VS 1\nRI i 0 1k\n\
         .options temp={celsius}\n.end\n"
    );
    vdmos_op_node_voltage(&deck, "i", dialect)
}

/// QSPICE 80 lowers a VDMOS's threshold as it warms by the drift of a
/// Berkeley MOS1, about -1 mV/K, less with a larger PHI, and adds a VTOTC
/// the card gives. LTspice 26.1.1 has the same drift on a card without
/// VTOTC. At 27 C, or at the card's TNOM, the threshold is VTO.
#[test]
fn a_vdmos_threshold_follows_temperature_as_in_qspice() {
    for (card, vgs, vds, qspice) in [
        (
            "VTO=2 KP=1",
            2.4,
            10.0,
            [8.191237498e-2, 8.000000003e-2, 8.211789401e-2],
        ),
        (
            "VTO=2 KP=1 PHI=0.8",
            2.4,
            10.0,
            [9.319580423e-2, 8.000000003e-2, 6.978339151e-2],
        ),
        (
            "VTO=2 KP=1 VTOTC=-2m",
            2.8,
            10.0,
            [2.637095885e-1, 3.200000000e-1, 4.091186339e-1],
        ),
        (
            "PCHAN VTO=-2 KP=1",
            -2.4,
            -10.0,
            [-7.405879876e-2, -8.000000003e-2, -9.417716131e-2],
        ),
        (
            "PCHAN VTO=-2 KP=1 VTOTC=-2m",
            -2.8,
            -10.0,
            [-5.307022514e-1, -3.2e-1, -1.529196088e-1],
        ),
        (
            "VTO=2 KP=1 TNOM=50",
            2.4,
            10.0,
            [8.318707524e-2, 8.024438594e-2, 8.125558060e-2],
        ),
    ] {
        for (celsius, qspice) in [-40.0, 27.0, 150.0].into_iter().zip(qspice) {
            let current =
                vdmos_drain_current_at(card, vgs, vds, celsius, SpiceDialect::BestAvailable);
            assert!(
                (current / qspice - 1.0).abs() < 1.0e-6,
                "{card} at {celsius} C: {current:e} A, QSPICE {qspice:e} A"
            );
        }
    }
}

/// TCVTH is ngspice's name for the coefficient, and a card that gives it
/// means the whole drift. An ngspice card without one has none.
#[test]
fn a_vdmos_card_written_for_ngspice_keeps_its_own_threshold_drift() {
    for (card, dialect, threshold) in [
        ("VTO=2 KP=1 TCVTH=-2m", SpiceDialect::BestAvailable, 1.8),
        ("VTO=2 KP=1 TCVTH=-2m", SpiceDialect::Ngspice, 1.8),
        ("VTO=2 KP=1 VTOTC=-2m", SpiceDialect::Ngspice, 1.8),
    ] {
        // With KP held by MU=0 and no subthreshold slope the saturated
        // current is KP/2 times the overdrive squared.
        let card = format!("{card} MU=0 KSUBTHRES=1u");
        let current = vdmos_drain_current_at(&card, 2.8, 10.0, 127.0, dialect);
        let expected = 0.5 * (2.8_f64 - threshold).powi(2);
        assert!(
            (current / expected - 1.0).abs() < 1.0e-6,
            "{card} {dialect:?}: {current:e} A, expected {expected:e} A"
        );
    }
}

#[test]
fn vdmos_off_keyword_selects_the_bistable_operating_point_branch() {
    // Unmarked, both drains settle on the symmetric root. Marking either
    // instance cuts it off on the first load and pulls its own drain to the
    // rail while the other device turns hard on. A simulator that drops the
    // keyword returns the symmetric root all three times, so the mirrored pair
    // is the whole content of the test.
    let symmetric = vdmos_dc_node_voltage(&vdmos_bistable_deck(""), "d1");
    assert!(
        (symmetric - 3.404_501_2).abs() < 1.0e-5,
        "unmarked symmetric root moved: {symmetric}"
    );

    let m1_off_d1 = vdmos_dc_node_voltage(&vdmos_bistable_deck("m1"), "d1");
    let m1_off_d2 = vdmos_dc_node_voltage(&vdmos_bistable_deck("m1"), "d2");
    let m2_off_d1 = vdmos_dc_node_voltage(&vdmos_bistable_deck("m2"), "d1");
    let m2_off_d2 = vdmos_dc_node_voltage(&vdmos_bistable_deck("m2"), "d2");

    for (label, got, expected) in [
        ("m1 OFF d1", m1_off_d1, 5.0),
        ("m1 OFF d2", m1_off_d2, 1.830_852e-4),
        ("m2 OFF d1", m2_off_d1, 1.830_852e-4),
        ("m2 OFF d2", m2_off_d2, 5.0),
    ] {
        assert!(
            (got - expected).abs() < 1.0e-6,
            "{label}: got {got} expected {expected}"
        );
    }

    // Opposite branches, not merely two values near a reference: a regression
    // back to the symmetric root would otherwise have to be caught by tolerance
    // alone.
    assert!(
        m1_off_d1 - m1_off_d2 > 4.0 && m2_off_d2 - m2_off_d1 > 4.0,
        "each marking must cut its own device off: m1 OFF ({m1_off_d1}, {m1_off_d2}), \
         m2 OFF ({m2_off_d1}, {m2_off_d2})"
    );
}

/// ngspice-46 `.noise` of a VDMOS stage (`vdmos/vdmosnoi.c`): RD and RS
/// thermal noise, 2/3·|gm| channel noise and KF·|Id|^AF/(f·Cox²) flicker with
/// ngspice's fixed 100 nm oxide, in V/√Hz from `print onoise_*`
/// (`numdgt=15`). Columns: frequency, total, `_id`, `_rd`, `_rs`, `_1overf`.
const VDMOS_NOISE_NGSPICE46: [[f64; 6]; 6] = [
    [
        1.0,
        7.103_700_174_124_755e-10,
        1.074_067_795_626_642e-10,
        8.785_826_872_897_895e-11,
        7.748_968_447_472_617e-11,
        6.908_999_007_201_626e-10,
    ],
    [
        1.0e1,
        2.738_925_995_805_082e-10,
        1.074_067_795_626_528e-10,
        8.785_826_872_897_639e-11,
        7.748_968_447_471_795e-11,
        2.184_817_321_459_69e-10,
    ],
    [
        1.0e2,
        1.790_427_757_578_041e-10,
        1.074_067_795_615_227e-10,
        8.785_826_872_872_104e-11,
        7.748_968_447_390_142e-11,
        6.908_999_007_128_198e-11,
    ],
    [
        1.0e3,
        1.666_140_193_656_918e-10,
        1.074_067_794_485_034e-10,
        8.785_826_870_319_114e-11,
        7.748_968_439_224_383e-11,
        2.184_817_319_137_717e-11,
    ],
    [
        1.0e4,
        1.653_197_461_667_787e-10,
        1.074_067_681_465_768e-10,
        8.785_826_615_020_054e-11,
        7.748_967_622_648_494e-11,
        6.908_998_272_855_646e-12,
    ],
    [
        1.0e5,
        1.651_883_814_400_208e-10,
        1.074_056_379_719_226e-10,
        8.785_801_085_618_048e-11,
        7.748_885_966_360_166e-11,
        2.184_794_099_767_246e-12,
    ],
];

#[test]
fn vdmos_thermal_sources_use_the_instance_temperature() {
    let run = |temperature, instance: &str, extra: &str| {
        let net = Netlist::parse(&format!(
            "VDMOS thermal sources\nVDD vdd 0 12\nVIN g 0 DC 3 AC 1\nRL vdd d 100 noiseless\n\
             M1 d g 0 0 vd {instance}\n.model vd VDMOS(VTO=2 KP=.5 RG=1k LAMBDA=.01 {extra})\n.end\n"
        )).unwrap();
        let engine = Engine::new(SimulationConfig {
            temperature,
            ..Default::default()
        });
        engine
            .run_noise_named_with_input_source_and_abort(
                &net,
                "d",
                None,
                "VIN",
                &[1e3],
                temperature,
                &NoAbort,
            )
            .unwrap()
            .remove(0)
    };
    for ambient in [300.15, 400.15] {
        let asd = run(ambient, "TEMP=127", "").input_referred_density.sqrt();
        assert!(
            (asd / 4.71311e-9 - 1.0).abs() < 1e-3,
            "{ambient} K: {asd:e}"
        );
    }
    // A finite CJO lets body-series resistance noise couple to the output.
    let all = "RD=1 RS=1 RB=1 CJO=1u";
    let hot = run(400.15, "", all);
    for (ambient, instance) in [
        (300.15, "TEMP=127"),
        (300.15, "DTEMP=100"),
        (400.15, "TEMP=127"),
    ] {
        let point = run(ambient, instance, all);
        for name in ["RD", "RS", "RG", "RB", "ID"] {
            let density = |point: &rspice_core::analysis::NoiseResult| {
                point
                    .contributions
                    .iter()
                    .find(|c| c.identity.mechanism.as_deref() == Some(name))
                    .unwrap_or_else(|| panic!("missing {name}"))
                    .output_contribution
            };
            let expected = density(&hot);
            let actual = density(&point);
            assert!(
                expected > 0.0 && (actual / expected - 1.0).abs() < 1e-8,
                "{name} {instance}: {actual:e} vs {expected:e}"
            );
        }
    }
}

#[test]
fn vdmos_flicker_uses_each_parallel_channels_current_except_in_ngspice() {
    let flicker = |spice_dialect, devices| {
        let net = Netlist::parse(&format!(
            "VDMOS flicker\nVg g 0 2.7\nV1 a 0 5 AC 1\nRo d a 10\n{devices}\n\
             .model mx VDMOS(VTO=2 KP=.5 RD=.5 RS=.2 LAMBDA=.01 KF=1e-18 AF=2)\n.end"
        ))
        .unwrap();
        Engine::new(SimulationConfig {
            spice_dialect,
            ..Default::default()
        })
        .run_noise_named_with_input_source_and_abort(
            &net,
            "d",
            None,
            "V1",
            &[1.0],
            300.15,
            &NoAbort,
        )
        .unwrap()[0]
            .contributions
            .iter()
            .filter(|c| c.identity.mechanism.as_deref() == Some("FN"))
            .map(|c| c.output_contribution)
            .sum::<f64>()
    };
    for (dialect, factor) in [
        (SpiceDialect::BestAvailable, 1.0),
        // vdmosnoi.c uses total Id, giving M^(AF-1) times the PSD.
        (SpiceDialect::Ngspice, 3.0),
    ] {
        let combined = flicker(dialect, "M1 d g 0 0 mx M=3");
        let separate = flicker(dialect, "M1 d g 0 0 mx\nM2 d g 0 0 mx\nM3 d g 0 0 mx");
        assert!(
            (combined / separate - factor).abs() < 1e-6,
            "{dialect:?}: {combined}/{separate}"
        );
    }
}

#[test]
fn ngspice_vdmos_noise_matches_the_ngspice46_oracle() {
    let deck = "* vdmos noise\n\
                vdd vdd 0 dc 12\n\
                vin g 0 dc 3 ac 1\n\
                rl vdd d 100\n\
                m1 d g 0 0 vd\n\
                .model vd vdmos (vto=2 kp=0.5 rd=0.5 rs=0.2 lambda=0.01 kf=1e-25 af=1.2)\n\
                .end\n";
    assert_vdmos_noise_matches_ngspice46(deck, &VDMOS_NOISE_NGSPICE46);
}

/// ngspice-46 `.noise` of VDMOS stages with quasi-saturation (`RQ` and
/// `VQ`): the drain resistance is `RD + RQ·Vds/(Vds + |VQ|)` at the bias
/// (`vdmosload.c`), 2.0214 Ω here where the card's `RD` is 0.5 Ω, and RD's
/// thermal noise is that resistance's (`vdmosnoi.c` reads the conductance
/// the last load left). Columns as [`VDMOS_NOISE_NGSPICE46`].
const VDMOS_QUASI_SATURATION_NOISE_NGSPICE46: [[f64; 6]; 6] = [
    [
        1.0,
        3.587_853_878_063_638e-9,
        6.688_644_215_221_191e-10,
        3.656_689_434_096_881e-12,
        2.648_401_119_159_41e-10,
        3.492_271_181_267_578e-9,
    ],
    [
        1.0e1,
        1.377_074_161_828_399e-9,
        6.688_644_215_221_083e-10,
        3.656_689_434_133_271e-12,
        2.648_401_119_159_368e-10,
        1.104_353_113_977_212e-9,
    ],
    [
        1.0e2,
        8.936_985_100_450_032e-10,
        6.688_644_215_209_735e-10,
        3.656_689_437_784_862e-12,
        2.648_401_119_154_833e-10,
        3.492_271_181_261_596e-10,
    ],
    [
        1.0e3,
        8.300_201_230_058_844e-10,
        6.688_644_214_075_583e-10,
        3.656_689_802_942_797e-12,
        2.648_401_118_701_703e-10,
        1.104_353_113_788_08e-10,
    ],
    [
        1.0e4,
        8.233_814_545_489_42e-10,
        6.688_644_100_659_711e-10,
        3.656_726_318_552_719e-12,
        2.648_401_073_388_382e-10,
        3.492_271_121_452_8e-11,
    ],
    [
        1.0e5,
        8.227_132_654_974_21e-10,
        6.688_632_759_101_252e-10,
        3.660_376_027_449_451e-12,
        2.648_396_542_067_789e-10,
        1.104_351_222_472_565e-11,
    ],
];

/// The p-channel twin: `RD = 0.3`, `RQ = 3`, `VQ = 2`, a drift resistance of
/// 2.6594 Ω at the bias.
const PVDMOS_QUASI_SATURATION_NOISE_NGSPICE46: [[f64; 6]; 6] = [
    [
        1.0,
        1.983_185_772_595_544e-8,
        9.968_992_850_299_948e-10,
        1.497_294_519_199_747e-11,
        2.836_022_789_976_225e-10,
        1.979_933_524_660_165e-8,
    ],
    [
        1.0e1,
        6.363_196_702_597_099e-9,
        9.968_992_850_299_267e-10,
        1.497_294_519_206_104e-11,
        2.836_022_789_976_032e-10,
        6.261_099_553_650_852e-9,
    ],
    [
        1.0e2,
        2.282_332_451_072_354e-9,
        9.968_992_850_231_627e-10,
        1.497_294_519_841_855e-11,
        2.836_022_789_956_779e-10,
        1.979_933_524_646_596e-9,
    ],
    [
        1.0e3,
        1.296_502_344_441_361e-9,
        9.968_992_843_467_262e-10,
        1.497_294_583_416_456e-11,
        2.836_022_788_031_335e-10,
        6.261_099_549_359_958e-10,
    ],
    [
        1.0e4,
        1.152_434_745_690_102e-9,
        9.968_992_167_031_412e-10,
        1.497_300_940_861_361e-11,
        2.836_022_595_487_274e-10,
        1.979_933_388_956_759e-10,
    ],
    [
        1.0e5,
        1.137_016_842_252_041e-9,
        9.968_924_524_139_556e-10,
        1.497_936_540_383_99e-11,
        2.836_003_341_278_405e-10,
        6.261_056_640_901_84e-11,
    ],
];

#[test]
fn ngspice_vdmos_quasi_saturation_requires_rd_and_freezes_it_in_ac() {
    let engine = Engine::new(SimulationConfig {
        spice_dialect: SpiceDialect::Ngspice,
        ..Default::default()
    });
    for (rd, current, ac_slope, dc_slope) in [
        ("", 2.5, 2.0, 2.0),
        ("RD=0", 2.5, 2.0, 2.0),
        // ngspice-46 freezes rd = RD + 2*Vd/(Vd+1) at the bias in AC.
        // A DC perturbation also sees drd/dVd = 0.5 ohm/V here.
        ("RD=1n", 0.741657386, 0.732739, 0.461018),
    ] {
        let deck = |v: f64| {
            Netlist::parse(&format!(
                "VDMOS quasi-saturation\nV1 d 0 DC {v} AC 1\nV2 g 0 4\nM1 d g 0 0 vd\n\
                 .model vd VDMOS(VTO=1 KP=1 RQ=2 VQ=1 {rd})\n.end\n"
            ))
            .unwrap()
        };
        let id = |v| {
            -engine
                .run_dc_op(&deck(v))
                .unwrap()
                .branch_current_named("V1")
                .unwrap()
        };
        let h = 1e-4;
        let slope = (id(1.0 + h) - id(1.0 - h)) / (2.0 * h);
        let ac = engine.run_ac(&deck(1.0), &[1.0]).unwrap();
        let admittance = -ac_branch_current_named(&ac[0], "V1").re;
        assert!((id(1.0) - current).abs() < 1e-5, "{rd}");
        assert!((slope - dc_slope).abs() < 1e-4, "{rd}: {slope}");
        assert!((admittance - ac_slope).abs() < 1e-5, "{rd}: {admittance}");
    }
}

/// The drift resistance grows with the drain voltage, and outside ngspice's
/// dialect the small-signal conductance follows: it is the slope of the DC
/// curve.
#[test]
fn vdmos_small_signal_conductance_is_the_slope_of_its_quasi_saturated_curve() {
    let engine = Engine::default();
    for (channel, sign) in [("", 1.0), ("PCHAN", -1.0)] {
        for (drain, resistances) in [
            (0.6, "RD=0.3 RS=0.2 RQ=6 VQ=80"),
            (1.0, "RD=1n RQ=2 VQ=1"),
            (5.0, "RD=0.3 RS=0.2 RQ=2 VQ=3 LAMBDA=2m"),
            // In reverse the resistance is RD alone.
            (-0.5, "RD=0.3 RS=0.2 RQ=2 VQ=3"),
        ] {
            let deck = |v: f64| {
                Netlist::parse(&format!(
                    "VDMOS output conductance\nV1 d 0 DC {} AC 1\nV2 g 0 {}\nM1 d g 0 0 vd\n\
                     .model vd VDMOS({channel} VTO={sign} KP=1 {resistances})\n.end\n",
                    sign * v,
                    sign * 4.0
                ))
                .unwrap()
            };
            let current = |v| {
                -sign
                    * engine
                        .run_dc_op(&deck(v))
                        .unwrap()
                        .branch_current_named("V1")
                        .unwrap()
            };
            let h = 1e-3;
            let slope = (current(drain + h) - current(drain - h)) / (2.0 * h);
            let ac = engine.run_ac(&deck(drain), &[1.0]).unwrap();
            let conductance = -ac_branch_current_named(&ac[0], "V1").re;
            assert!(
                (conductance - slope).abs() <= 1e-4 * slope.abs(),
                "{channel} {resistances} at {drain} V: {conductance} S, slope {slope} S"
            );
        }
    }
}

#[test]
fn ngspice_vdmos_quasi_saturation_noise_matches_the_ngspice46_oracle() {
    assert_vdmos_noise_matches_ngspice46(
        "* vdmos noise with quasi-saturation\n\
         vdd vdd 0 dc 12\n\
         vin g 0 dc 3 ac 1\n\
         rl vdd d 10\n\
         m1 d g 0 0 vd\n\
         .model vd vdmos (vto=2 kp=0.5 rd=0.5 rs=0.2 rq=2 vq=3 lambda=0.01 kf=1e-25 af=1.2)\n\
         .end\n",
        &VDMOS_QUASI_SATURATION_NOISE_NGSPICE46,
    );
    assert_vdmos_noise_matches_ngspice46(
        "* p-channel vdmos noise with quasi-saturation\n\
         vdd vdd 0 dc -12\n\
         vin g 0 dc -3.2 ac 1\n\
         rl vdd d 15\n\
         m1 d g 0 0 vp\n\
         .model vp vdmos (pchan vto=-2 kp=0.4 rd=0.3 rs=0.1 rq=3 vq=2 lambda=0.02 kf=1e-24 af=1.1)\n\
         .end\n",
        &PVDMOS_QUASI_SATURATION_NOISE_NGSPICE46,
    );
}

/// `M` parallel VDMOS put their series resistances in parallel: ngspice-46
/// divides `RD`, `RS` (and `RQ`, `RG`, `RB`) by `M`, and gives this stage
/// `V(d) = 7.156254698254892` with `RD/M = 0.25`, `RS/M = 0.1`.
#[test]
fn ngspice_vdmos_multiplicity_divides_its_series_resistances() {
    let deck = "* vdmos m=2 series resistance scaling\n\
                vdd vdd 0 dc 12\n\
                vin g 0 dc 3\n\
                rl vdd d 10\n\
                m1 d g 0 0 vd m=2\n\
                .model vd vdmos (vto=2 kp=0.5 rd=0.5 rs=0.2 lambda=0.01)\n\
                .end\n";
    let netlist = Netlist::parse(deck).expect("VDMOS M deck parses");
    let op = Engine::new(SimulationConfig {
        spice_dialect: rspice_core::engine::SpiceDialect::Ngspice,
        ..Default::default()
    })
    .run_dc_op(&netlist)
    .expect("VDMOS M operating point solves");
    let index = op
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("d"))
        .expect("drain node");
    let expected = 7.156_254_698_254_892;
    let relative = (op.node_voltages[index] - expected).abs() / expected;
    assert!(
        relative <= 1.0e-9,
        "V(d) {:.15e} against ngspice-46 {expected:.15e}",
        op.node_voltages[index]
    );
}

fn assert_vdmos_noise_matches_ngspice46(deck: &str, table: &[[f64; 6]; 6]) {
    let netlist = Netlist::parse(deck).expect("VDMOS noise deck parses");
    let frequencies: Vec<f64> = table.iter().map(|row| row[0]).collect();
    let results = Engine::new(SimulationConfig {
        spice_dialect: rspice_core::engine::SpiceDialect::Ngspice,
        ..Default::default()
    })
    .run_noise_named_with_input_source_and_abort(
        &netlist,
        "d",
        None,
        "vin",
        &frequencies,
        300.15,
        &NoAbort,
    )
    .expect("VDMOS noise analysis runs");
    assert_eq!(results.len(), table.len());
    for (result, row) in results.iter().zip(table) {
        let frequency = row[0];
        let mechanism = |name: &str| {
            result
                .contributions
                .iter()
                .find(|contribution| {
                    contribution.identity.device.eq_ignore_ascii_case("m1")
                        && contribution.identity.mechanism.as_deref() == Some(name)
                })
                .unwrap_or_else(|| panic!("m1 exports {name} at {frequency} Hz"))
                .output_contribution
        };
        for (label, actual, reference) in [
            ("total", result.output_noise_density, row[1]),
            ("ID", mechanism("ID"), row[2]),
            ("RD", mechanism("RD"), row[3]),
            ("RS", mechanism("RS"), row[4]),
            ("FN", mechanism("FN"), row[5]),
        ] {
            let expected = reference * reference;
            let relative = (actual - expected).abs() / expected;
            assert!(
                relative <= 1.0e-4,
                "{label} at {frequency} Hz: RSpice {actual:.9e} V^2/Hz against ngspice-46 \
                 {expected:.9e} (rel {relative:.3e})"
            );
        }
    }
}

/// QSPICE and LTspice 26.1.1 batch: a positive VTO on a P-channel card is a
/// depletion device, so a complementary follower biased by the two cards is
/// symmetric about zero and conducts at zero gate voltage.
#[test]
fn a_p_channel_card_keeps_the_sign_of_its_threshold() {
    let follower = |gate: f64| {
        let deck = format!(
            "depletion follower pair\nVP vp 0 15\nVN vn 0 -15\nVG g 0 {gate}\n\
             M1 vp g out out N\nM2 vn g out out P\nRL out 0 1k\n\
             .model N VDMOS(Vto=-300m Kp=50m)\n\
             .model P VDMOS(Vto=300m Kp=50m pchan)\n.op\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("follower deck parses");
        Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .expect("follower converges")
            .try_voltage_named("out")
            .unwrap()
    };
    for (gate, expected) in [(1.5, 1.451613), (3.0, 2.903226)] {
        let above = follower(gate);
        let below = follower(-gate);
        assert!(
            (above + below).abs() < 1e-6,
            "follower is not symmetric at {gate} V: {above} and {below}"
        );
        assert!(
            (above - expected).abs() < 0.05 * expected,
            "V(out) at {gate} V: {above} against {expected}"
        );
    }
}

/// QSPICE and LTspice 26.1.1 batch: a card naming nothing is a square-law
/// device at zero threshold, unit `Kp`, with no capacitance at the gate.
#[test]
fn a_bare_card_takes_the_defaults_qspice_and_ltspice_agree_on() {
    let deck = "bare card\nVD d 0 1\nVG g 0 5 AC 1\nM1 d g 0 0 NN\n.model NN VDMOS\n.op\n.end\n";
    let netlist = Netlist::parse(deck).expect("bare card parses");
    let engine = Engine::new(SimulationConfig::default());
    let result = engine.run_dc_op(&netlist).expect("bare card runs");
    let drain = result.branch_current_named("VD").expect("drain source");
    assert!((drain + 4.5).abs() < 1e-6, "triode current {drain}");
    let results = engine.run_ac(&netlist, &[1.0e6]).expect("bare card AC");
    let gate = ac_branch_current_named(&results[0], "VG");
    assert!(gate.norm() < 1e-12, "bare-card gate current {gate}");
}

/// QSPICE and LTspice 26.1.1 batch: `Cjo` grades with a 1 V junction potential
/// by default; 500 pF of a 1 nF junction at 3 V is 3.141593 mA at 1 MHz.
#[test]
fn a_body_diode_capacitance_grades_at_one_volt_by_default() {
    let deck = "graded body diode\nVD d 0 3 AC 1\nVG g 0 0\nM1 d g 0 0 NN\n\
                .model NN VDMOS(Vto=3 Kp=1 Cjo=1n)\n.op\n.end\n";
    let netlist = Netlist::parse(deck).expect("graded card parses");
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1.0e6])
        .expect("graded card AC");
    let drain = ac_branch_current_named(&results[0], "VD");
    assert!(
        (drain.im.abs() - 3.141593e-3).abs() < 1e-8,
        "body-diode current {drain}"
    );
}

/// QSPICE and LTspice 26.1.1 batch: `Rds` shunts drain to source, `m` parallel
/// devices shunt `m` times as hard, and the shunt carries no noise of its own.
#[test]
fn a_drain_source_shunt_conducts_with_the_device_off() {
    let deck = "shunted\nVD d 0 5\nVG g 0 0\nM1 d g 0 0 NN m=2\n\
                .model NN VDMOS(Vto=3 Rds=1k)\n.op\n.end\n";
    let netlist = Netlist::parse(deck).expect("shunted card parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("shunted card runs");
    let drain = result.branch_current_named("VD").expect("drain source");
    assert!((drain + 1.0e-2).abs() < 1e-9, "shunt current {drain}");
}

/// QSPICE batch, channel off, source lifted to 5 V and the gate tied to it:
/// the drain current is 2.02 GMIN plus 1e-12 times the larger of 1/RD and
/// 1/RS, times the 5 V across drain and source. Its AC analysis (1 V on the
/// drain at 1 kHz) carries the leak alone, GMIN being large-signal only: 1e-12
/// times GMIN with neither resistance. LTspice 26.1.1 and ngspice-46 load no
/// such leak, and the other dialects keep their own GMIN.
#[test]
fn a_qspice_dialect_vdmos_leaks_beside_its_series_resistances() {
    let leak_deck = |resistances: &str| {
        let deck = format!(
            "leak\nVS s 0 5\nVG g s 0\nVD d 0 DC 10 AC 1\nM1 d g s XF\n\
             .model XF VDMOS(Vto=3.2 Kp=8 Is=0 Cjo=0 {resistances})\n.op\n.end\n"
        );
        Netlist::parse(&deck).expect("leak deck parses")
    };
    let drain_current = |dialect: SpiceDialect, resistances: &str| {
        Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&leak_deck(resistances))
            .expect("leak deck runs")
            .branch_current_named("VD")
            .expect("drain source")
    };
    let ac_drain_current = |resistances: &str| {
        let point = Engine::new(SimulationConfig::default())
            .run_ac(&leak_deck(resistances), &[1.0e3])
            .expect("leak deck AC runs")
            .pop()
            .expect("one AC point");
        ac_branch_current_named(&point, "VD")
    };
    for (resistances, qspice, tolerance) in [
        ("Rd=0 Rs=0", -1.0e-24, 1e-30),
        ("Rd=0 Rs=25m", -3.999999999996e-11, 1e-13),
        ("Rd=10m Rs=25m", -1.000159954855917e-10, 1e-13),
    ] {
        let current = ac_drain_current(resistances);
        assert!(
            (current.re - qspice).abs() < tolerance && current.im.abs() < 1e-15,
            "{resistances} AC: {current} against QSPICE {qspice}"
        );
    }
    for (resistances, qspice) in [
        ("Rd=0 Rs=0", -1.0100000000005e-11),
        ("Rd=0 Rs=25m", -2.100999999997899e-10),
        ("Rd=40m Rs=0", -1.350599632132798e-10),
        ("Rd=40m Rs=25m", -2.100932761095464e-10),
        ("Rd=10m Rs=25m", -5.097717803437263e-10),
        ("Rd=1 Rs=0.5", -2.010125399465323e-11),
    ] {
        let current = drain_current(SpiceDialect::BestAvailable, resistances);
        assert!(
            (current - qspice).abs() < 1e-12,
            "{resistances}: {current} against QSPICE {qspice}"
        );
    }
    let ngspice = drain_current(SpiceDialect::Ngspice, "Rd=40m Rs=25m");
    assert!(ngspice.abs() < 1e-11, "ngspice dialect leak {ngspice}");
}

/// A card with its channel off, one terminal at 1 V and the other two held at
/// 0 V, at .options gmin=1e-9: the current into each held terminal, in GMIN,
/// is the GMIN conductance between them. QSPICE: 2 from drain to source, 3
/// with a body diode (IS or CJO above zero: IS=0 with CJO=1f reads 3), and
/// 0.02 from the gate to each of the drain and the source, in its operating
/// point and transient alike. ngspice-46: 1 from drain to source, diode or none, and none
/// at the gate. Xyce loads none.
#[test]
fn a_vdmos_card_loads_the_gmin_its_dialects_simulator_loads() {
    let gmin = 1.0e-9;
    let held = |dialect: SpiceDialect, model: &str, drive: &str| {
        let (vg, vd) = if drive == "gate" { (1, 0) } else { (0, 1) };
        let deck = format!(
            "vdmos gmin\nVG g 0 {vg}\nVD d 0 {vd}\nVS s 0 0\nM1 d g s n\n\
             .model n vdmos(vto=10 kp=1e-30 {model})\n.options gmin=1e-9\n.op\n.end\n"
        );
        let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_dc_op(&Netlist::parse(&deck).expect("probe deck parses"))
            .expect("probe deck runs");
        let current = |source: &str| {
            result
                .branch_current_named(source)
                .unwrap_or_else(|| panic!("{source} current"))
                .abs()
                / gmin
        };
        let other = if drive == "gate" { "VD" } else { "VG" };
        (current(other), current("VS"))
    };
    for (dialect, model, drive, expected) in [
        (SpiceDialect::BestAvailable, "is=0", "drain", (0.02, 2.0)),
        (
            SpiceDialect::BestAvailable,
            "is=0 cjo=1f",
            "drain",
            (0.02, 3.0),
        ),
        (SpiceDialect::BestAvailable, "", "drain", (0.02, 3.0)),
        (SpiceDialect::BestAvailable, "", "gate", (0.02, 0.02)),
        (SpiceDialect::Ngspice, "is=0", "drain", (0.0, 1.0)),
        (SpiceDialect::Ngspice, "", "gate", (0.0, 0.0)),
        (SpiceDialect::Xyce, "is=0", "drain", (0.0, 0.0)),
        (SpiceDialect::Xyce, "", "gate", (0.0, 0.0)),
    ] {
        let (other, source) = held(dialect, model, drive);
        assert!(
            (other - expected.0).abs() < 1.0e-4 && (source - expected.1).abs() < 1.0e-4,
            "{dialect:?} {model:?} {drive}: {other} and {source} GMIN, expected {expected:?}"
        );
    }
}

/// QSPICE batch: `subthres` spells `Ksubthres`, which softens the square
/// law below threshold.
#[test]
fn subthres_spells_the_subthreshold_slope() {
    let current = |spelling: &str| {
        let deck = format!(
            "slope\nVD d 0 5\nVG g 0 1\nM1 d g 0 0 NN\n\
             .model NN VDMOS(Kp=1 Vto=1 {spelling}=.1)\n.op\n.end\n"
        );
        Engine::new(SimulationConfig::default())
            .run_dc_op(&Netlist::parse(&deck).expect("slope card parses"))
            .expect("slope card runs")
            .branch_current_named("VD")
            .expect("drain source")
    };
    assert!((current("Ksubthres") + 0.002402265).abs() < 1e-8);
    assert_eq!(current("subthres"), current("Ksubthres"));
}

/// Xyce's `DEVICE VOLTLIM=0` drops the VDMOS fetlim/limvds/pnjlim pinning
/// (N_DEV_VDMOS.C:2836). That changes the Newton path and nothing else: a
/// switched-on power stage, Xyce LEVEL=18 or ngspice VDMOS card, solves to
/// the operating point the limited solve reaches.
#[test]
fn vdmos_solves_with_voltage_limiting_disabled() {
    for model in [
        "nmos level=18 vto=3.5 kp=2 rd=0 rs=0.005 lambda=0",
        "vdmos nchan vto=3.5 kp=2 rd=0 rs=0.005 lambda=0 is=1e-14",
    ] {
        let deck = format!(
            "VDMOS stage with and without voltage limiting\n\
             m1 d g 0 0 pwr\n\
             rd vdd d 10\n\
             vdd vdd 0 24\n\
             vg g 0 5\n\
             .model pwr {model}\n\
             .op\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("VDMOS deck parses");
        let output = |device_voltage_limiting: bool| {
            Engine::new(SimulationConfig {
                device_voltage_limiting,
                ..SimulationConfig::default()
            })
            .run_dc_op(&netlist)
            .unwrap_or_else(|err| {
                panic!("{model} with VOLTLIM={device_voltage_limiting} should run: {err}")
            })
            .try_voltage_named("d")
            .expect("V(d)")
        };
        let (limited, unlimited) = (output(true), output(false));
        assert!(
            (limited - unlimited).abs() <= 1.0e-6,
            "{model}: V(d) {limited} limited, {unlimited} unlimited"
        );
    }
}

/// The gate-charge and switching benches' N-channel card at gate resistance `rg`.
fn rg_bench_model(rg: &str) -> String {
    format!(
        ".model XFET530 VDMOS(Rg={rg} Vto=3.2 Rd=40m Rs=25m Rb=50m Kp=8 Lambda=0.01 \
         Cgdmax=1.1n Cgdmin=50p Cgs=700p Cjo=450p Is=10p Vds=100 Qg=26n)"
    )
}

/// Where `values` first crosses `level` at or after `after`, interpolated.
fn first_crossing(time: &[f64], values: &[f64], level: f64, after: f64) -> f64 {
    (1..values.len())
        .filter(|&k| time[k] >= after)
        .find(|&k| {
            (values[k - 1] - level) * (values[k] - level) <= 0.0 && values[k] != values[k - 1]
        })
        .map(|k| {
            time[k - 1]
                + (time[k] - time[k - 1]) * (level - values[k - 1]) / (values[k] - values[k - 1])
        })
        .unwrap_or_else(|| panic!("the waveform crosses {level} after {after:e}"))
}

#[test]
fn rg_drops_the_gate_drive_between_the_terminal_and_the_internal_gate() {
    // The gate-charge bench: 1 mA into the gate, which RG = 3 Ω carries to
    // the internal gate. QSPICE (RELTOL=1e-5) at 2 µs: V(g) = 2.60629 V,
    // V(g) - V(m1#gate) = 3.0000 mV; the same card with RG = 0 reads
    // 2.60329 V. ngspice-46: 2.60621 V and 2.60321 V. The 80 µV between
    // the two oracles is there at RG = 0 too; the 3 mV is RG's.
    for (rg, terminal) in [("3", 2.60629), ("0", 2.60329)] {
        let deck = format!(
            "Gate charge n\n{}\n\
             IG 0 g PULSE(0 1m 0 52n 52n 520u 1.04m)\n\
             VDD vdd 0 DC 50\nRL vdd d 50\n\
             DCL g gcl DCLAMP\nVCL gcl 0 DC 10\n.model DCLAMP D(IS=1e-14)\n\
             .ic V(g)=0\nM1 d g 0 XFET530\n.options reltol=1e-5\n.tran 26n 4u\n.end\n",
            rg_bench_model(rg)
        );
        let netlist = Netlist::parse(&deck).expect("gate-charge deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 4e-6, 26e-9)
            .expect("gate-charge transient solves");
        let gate = result.try_voltage_waveform_named("g").expect("V(g)");
        let at_2us = interpolate(&result.time, gate, 2e-6);
        assert!(
            (at_2us - terminal).abs() <= 1.5e-4,
            "RG={rg}: V(g) at 2 us within 150 uV of QSPICE's {terminal} V, got {at_2us}"
        );
        let internal = result.try_voltage_waveform_named("M1.__gint");
        if rg == "0" {
            assert!(internal.is_none(), "RG=0 adds no internal gate");
        } else {
            let drop = at_2us - interpolate(&result.time, internal.expect("V(M1.__gint)"), 2e-6);
            assert!(
                (drop - 3.0e-3).abs() <= 1e-7,
                "RG=3 drops RG times 1 mA, QSPICE's 3.0000 mV, got {drop:e}"
            );
        }
    }
}

/// Turning this switch off, the discharged gate pulls the internal drain
/// below the internal source while the drain terminal stands 40 mV above the
/// source. ngspice-46 switches the `RQ` part of the drift resistance on in one
/// step as the channel turns forward again, and stops there with "Timestep too
/// small; time = 1.99426e-09; trouble with node m1#drain".
#[test]
fn a_switch_with_quasi_saturation_turns_off_while_its_channel_reverses() {
    for (gate_resistance, quasi_saturation) in [
        (35, "RQ=5 VQ=1"),
        (10, "RQ=5 VQ=1"),
        (35, "RQ=1 VQ=1"),
        (35, "RQ=20 VQ=1"),
    ] {
        let deck = format!(
            "Switch-off\n\
             VDD vdd 0 30\nRL vdd d 150\n\
             VIN in 0 PULSE(10 0 1n 1n 1n 1u 2u)\nRG in g {gate_resistance}\n\
             M1 d g 0 sw\n\
             .model sw VDMOS(VTO=2 KP=0.3 RD=0.3 RS=0.3 CGS=20p CGDMAX=100p\n\
             + CGDMIN=3p A=1.6 CJO=25p IS=1p {quasi_saturation})\n\
             .tran 0.1n 40n\n.end\n"
        );
        let netlist = Netlist::parse(&deck).expect("switch-off deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 40e-9, 0.1e-9)
            .unwrap_or_else(|error| panic!("{quasi_saturation}, RG={gate_resistance}: {error}"));
        let waveform = |name: &str| result.try_voltage_waveform_named(name).expect(name);
        let (drain, channel_drain, channel_source) =
            (waveform("d"), waveform("M1.__dint"), waveform("M1.__sint"));
        assert!(
            (0..drain.len()).any(|k| drain[k] > 0.0 && channel_drain[k] < channel_source[k]),
            "{quasi_saturation}, RG={gate_resistance}: the channel reverses under a positive drain"
        );
        let end = *drain.last().expect("a last row");
        assert!(
            (end - 30.0).abs() < 1e-3,
            "{quasi_saturation}, RG={gate_resistance}: the switch is off at 40 ns, V(d) = {end}"
        );
    }
}

#[test]
fn rg_sets_a_vdmos_switching_time_as_qspice_does() {
    // 0 -> 10 V in 5 ns at 100 ns, through RX into the gate; the drain at
    // 50 V through 50 Ω. QSPICE (RELTOL=1e-5): peak gate current, delay
    // from the edge to the drain's 90 %, drain fall 90-10 % and, after the
    // 3.1 us turn-off edge, drain rise 10-90 %.
    //   RG=100 RX=1:  95.731 mA, 38.94 ns, 57.04 ns, 104.96 ns
    //   RG=10  RX=10: 423.602 mA, 10.20 ns, 11.48 ns, 24.93 ns
    // ngspice-46: 95.733 mA, 38.65, 57.22, 106.04 ns; 423.584 mA, 10.17,
    // 11.55, 24.84 ns. Without RG the bench switches in 2.92/1.46/16.67 ns.
    for (rg, rx, peak, delay, fall, rise) in [
        ("100", 1.0, 95.731e-3, 38.94e-9, 57.04e-9, 104.96e-9),
        ("10", 10.0, 423.602e-3, 10.20e-9, 11.48e-9, 24.93e-9),
    ] {
        let deck = format!(
            "Rg switching\n{}\n\
             VG drv 0 PULSE(0 10 100n 5n 5n 3u 6u)\nRX drv g {rx}\n\
             VDD vdd 0 DC 50\nRL vdd d 50\nM1 d g 0 XFET530\n\
             .options reltol=1e-5\n.tran 1n 4u\n.end\n",
            rg_bench_model(rg)
        );
        let netlist = Netlist::parse(&deck).expect("switching deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 4e-6, 1e-9)
            .expect("switching transient solves");
        let drive = result.try_voltage_waveform_named("drv").expect("V(drv)");
        let gate = result.try_voltage_waveform_named("g").expect("V(g)");
        let drain = result.try_voltage_waveform_named("d").expect("V(d)");
        let got_peak = drive
            .iter()
            .zip(gate)
            .map(|(drive, gate)| (drive - gate) / rx)
            .fold(f64::MIN, f64::max);
        let t90 = first_crossing(&result.time, drain, 45.0, 100e-9);
        let t10 = first_crossing(&result.time, drain, 5.0, 100e-9);
        let r10 = first_crossing(&result.time, drain, 5.0, 3.1e-6);
        let r90 = first_crossing(&result.time, drain, 45.0, 3.1e-6);
        for (label, got, expected, tolerance) in [
            ("peak gate current", got_peak, peak, 1e-3),
            ("turn-on delay", t90 - 100e-9, delay, 0.02),
            ("drain fall", t10 - t90, fall, 0.02),
            ("drain rise", r90 - r10, rise, 0.02),
        ] {
            assert!(
                (got / expected - 1.0).abs() <= tolerance,
                "RG={rg} RX={rx}: {label} {got:e} against QSPICE's {expected:e}"
            );
        }
    }
}

#[test]
fn rg_is_the_real_part_of_a_vdmos_gate_input_impedance() {
    // Z = 1/I(VG) with the drain on an ideal 25 V supply, at 1 MHz.
    // QSPICE and ngspice-46 agree to every printed digit (LTspice 26.1.1
    // too at RG=3, VG=2):
    //   RG=3, VG=2 (off): 3.021094 - 207.3013j Ω; VG=5 (on): 3.01917 - 260.42j Ω
    //   RG=0, VG=2: 0.021094 - 207.3013j Ω (RS and RD's share).
    for (rg, vg, real, imag) in [
        ("3", "2", 3.021094, -207.3013),
        ("3", "5", 3.01917, -260.42),
        ("0", "2", 0.021094, -207.3013),
    ] {
        let deck = format!(
            "Gate impedance\n{}\nVG g 0 DC {vg} AC 1\nVDD d 0 DC 25\nM1 d g 0 XFET530\n\
             .ac lin 1 1meg 1meg\n.end\n",
            rg_bench_model(rg)
        );
        let netlist = Netlist::parse(&deck).expect("gate impedance deck parses");
        let point = Engine::new(SimulationConfig::default())
            .run_ac(&netlist, &[1.0e6])
            .expect("gate impedance AC runs")
            .pop()
            .expect("one AC point");
        let z = -1.0 / ac_branch_current_named(&point, "vg");
        assert!(
            (z.re - real).abs() <= 2e-5 && (z.im / imag - 1.0).abs() <= 2e-5,
            "RG={rg} VG={vg}: Z = {z} against QSPICE's {real}{imag:+}j"
        );
    }
}

#[test]
fn rg_adds_its_thermal_noise_as_qspice_and_ltspice_do() {
    // A common-source stage biased just above threshold, RG = 100 Ω. QSPICE
    // at 1 kHz: V(onoise) = 1.02191e-7 V/√Hz, of which RG gives 1.01767e-7
    // (LTspice 26.1.1's v(M1.rg): 1.0177e-7). The RG = 0 card reads
    // 9.30196e-9 V/√Hz in QSPICE. ngspice's vdmosnoi.c has no RG source.
    for (rg, total, from_rg) in [
        ("100", 1.02191e-7, Some(1.01767e-7)),
        ("0", 9.30196e-9, None),
    ] {
        let deck = format!(
            "Rg noise\n{}\nVG g 0 DC 3.3 AC 1\nVDD vdd 0 DC 10\nRL vdd d 100\n\
             M1 d g 0 XFET530\n.noise V(d) VG lin 1 1k 1k\n.end\n",
            rg_bench_model(rg)
        );
        let netlist = Netlist::parse(&deck).expect("noise deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let output = engine
            .build_circuit(&netlist)
            .expect("noise circuit builds")
            .get_node_by_name("d")
            .expect("output node d");
        let point = engine
            .run_noise_with_input_source(&netlist, output, None, "VG", &[1.0e3], 300.15)
            .expect("noise runs")
            .remove(0);
        let got = point.output_noise_density.sqrt();
        assert!(
            (got / total - 1.0).abs() <= 2e-3,
            "RG={rg}: output noise {got:e} V/rtHz against QSPICE's {total:e}"
        );
        let rg_part = point
            .contributions
            .iter()
            .find(|c| {
                c.identity.device.eq_ignore_ascii_case("m1")
                    && c.identity.mechanism.as_deref() == Some("RG")
            })
            .map(|c| c.output_contribution.sqrt());
        match from_rg {
            Some(expected) => {
                let got = rg_part.expect("an RG contribution");
                assert!(
                    (got / expected - 1.0).abs() <= 2e-3,
                    "RG noise {got:e} V/rtHz against QSPICE's {expected:e}"
                );
            }
            None => assert!(rg_part.is_none(), "no RG, no RG noise"),
        }
    }
}

/// Xyce 7.10 divides a LEVEL=18 card's RD and RS branches by the instance M
/// (`drainCond = numberParallel/RD`, `sourceCond = numberParallel/RS`) and
/// widens the channel by M, while its UCCM current law keeps the card's
/// per-device RS and RD and the drift resistance stays per device, so M=2
/// is not twice M=1. I(VID) at VG = ±8 V with RD = 1 Ω and RS = 0.5 Ω.
#[test]
fn xyce_level18_multiplicity_divides_rd_and_rs() {
    for (channel, m, vd, expected) in [
        ("n", "1", 2.5, 7.674_764_55e-1),
        ("n", "1", 5.0, 1.448_548_37),
        ("n", "2", 2.5, 1.028_307_07),
        ("n", "2", 5.0, 1.946_063_84),
        ("n", "3", 5.0, 2.197_868_70),
        ("p", "1", -5.0, -1.304_312_97),
        ("p", "2", -2.5, -9.844_591_19e-1),
        ("p", "2", -5.0, -1.810_688_12),
    ] {
        let (vg, model) = if channel == "n" {
            (
                8.0,
                "NMOS LEVEL=18 VTO=4.0 RD=1 RS=0.5 LAMBDA=0 UO=700 TOX=100nm",
            )
        } else {
            (
                -8.0,
                "PMOS LEVEL=18 VTO=-4.0 RD=1 RS=0.5 LAMBDA=0 UO=300 TOX=100nm",
            )
        };
        let deck = format!(
            "LEVEL=18 M\nVD 1 0 DC {vd}\nVG 3 0 DC {vg}\nVID 1 2 DC 0\n\
             M1 2 3 0 0 XF W=0.25 L=3u M={m}\n.MODEL XF {model}\n.op\n.end\n"
        );
        let got = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
            .run_dc_op(&Netlist::parse(&deck).expect("LEVEL=18 deck parses"))
            .expect("LEVEL=18 deck runs")
            .branch_current_named("vid")
            .expect("VID current");
        assert!(
            (got / expected - 1.0).abs() <= 1.0e-6,
            "{channel} M={m} VD={vd}: I(VID) {got:.9e} A against Xyce's {expected:.9e}"
        );
    }
}

/// QSPICE's AC leaves out every VDMOS GMIN conductance its operating point
/// and transient load; ngspice-46's AC keeps the body diode's. With
/// `.options gmin=1e-9`, at 1 Hz: the real gate admittance of an off device
/// with its gate at 2 V reads 2.343664e-18 S in QSPICE and ngspice-46 (the
/// operating point carries 8e-11 A of GMIN current in QSPICE), and the real
/// drain admittance of one with its drain at 10 V reads 1.000007e-9 S in
/// ngspice-46 and 4.000000331e-11 S in QSPICE, the same at gmin=1e-12: a
/// conductance of its own, not GMIN (its operating point carries 3.02e-8 A).
#[test]
fn ac_keeps_the_vdmos_gmin_only_where_its_dialects_simulator_does() {
    let deck = "AC GMIN\n\
                .model XF VDMOS(Vto=3.2 Rd=40m Rs=25m Kp=8 Cgdmax=1.1n Cgdmin=50p \
                Cgs=700p Cjo=450p Is=10p)\n\
                VG1 g1 0 DC 2 AC 1\nVD1 d1 0 DC 0\nM1 d1 g1 0 XF\n\
                VG2 g2 0 DC 0\nVD2 d2 0 DC 10 AC 1\nM2 d2 g2 0 XF\n\
                .options gmin=1e-9\n.ac lin 1 1 1\n.end\n";
    for (dialect, gmin) in [
        (SpiceDialect::BestAvailable, "1e-9"),
        (SpiceDialect::BestAvailable, "1e-12"),
        (SpiceDialect::Ngspice, "1e-9"),
    ] {
        let netlist = Netlist::parse(&deck.replace("gmin=1e-9", &format!("gmin={gmin}")))
            .expect("AC GMIN deck parses");
        let point = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
            .run_ac(&netlist, &[1.0])
            .expect("AC GMIN deck runs")
            .pop()
            .expect("one AC point");
        let gate = -ac_branch_current_named(&point, "vg1").re;
        let drain = -ac_branch_current_named(&point, "vd2").re;
        assert!(
            (gate / 2.343_664e-18 - 1.0).abs() <= 1e-3,
            "{dialect:?} at GMIN={gmin}: real gate admittance {gate:e} S against 2.343664e-18 S"
        );
        // The QSPICE leakage is 1e-12 times the larger lead
        // conductance. QSPICE64 rounds this to 4.000000331e-11 S,
        // QSPICE80 to 3.999999984e-11 S. Check the leakage itself.
        let drain_matches = match dialect {
            SpiceDialect::Ngspice => (drain / 1.000_007_188e-9 - 1.0).abs() <= 1e-5,
            _ => (drain / (1e-12 / 0.025) - 1.0).abs() <= 1e-9,
        };
        assert!(
            drain_matches,
            "{dialect:?} at GMIN={gmin}: real drain admittance {drain:e} S"
        );
    }
}

/// Down to 1 kHz the real part of a VDMOS gate input impedance is RG plus RS
/// and RD's share, with no GMIN beside the gate capacitances: QSPICE and
/// ngspice-46 read 0.02109407 Ω at RG = 0 (VG = 2 V, off, and 5 V, on:
/// 0.01917033 Ω) and 3.021094 Ω at RG = 3, drain on an ideal 25 V supply.
#[test]
fn a_vdmos_gate_input_impedance_carries_no_gmin_at_1khz() {
    for (rg, vg, real) in [
        ("0", "2", 0.021_094_07),
        ("0", "5", 0.019_170_33),
        ("3", "2", 3.021_094),
    ] {
        let deck = format!(
            "Gate impedance\n{}\nVG g 0 DC {vg} AC 1\nVDD d 0 DC 25\nM1 d g 0 XFET530\n\
             .ac lin 1 1k 1k\n.end\n",
            rg_bench_model(rg)
        );
        let netlist = Netlist::parse(&deck).expect("gate impedance deck parses");
        let point = Engine::new(SimulationConfig::default())
            .run_ac(&netlist, &[1.0e3])
            .expect("gate impedance AC runs")
            .pop()
            .expect("one AC point");
        let z = -1.0 / ac_branch_current_named(&point, "vg");
        assert!(
            (z.re - real).abs() <= 1e-6,
            "RG={rg} VG={vg}: Re(Z) {} ohm at 1 kHz against QSPICE's {real}",
            z.re
        );
    }
}

/// The output noise density at `d` and each `M1` mechanism's share
/// (V/√Hz) at `frequency`.
fn vdmos_noise_at(
    deck: &str,
    dialect: SpiceDialect,
    frequency: f64,
) -> (f64, std::collections::HashMap<String, f64>) {
    let netlist = Netlist::parse(deck).expect("noise deck parses");
    let result = Engine::new(SimulationConfig::default().with_spice_dialect(dialect))
        .run_noise_named_with_input_source_and_abort(
            &netlist,
            "d",
            None,
            "vg",
            &[frequency],
            300.15,
            &NoAbort,
        )
        .expect("noise deck runs")
        .remove(0);
    let parts = result
        .contributions
        .iter()
        .filter(|c| c.identity.device.eq_ignore_ascii_case("m1"))
        .filter_map(|c| {
            c.identity
                .mechanism
                .clone()
                .map(|m| (m, c.output_contribution.sqrt()))
        })
        .collect();
    (result.output_noise_density.sqrt(), parts)
}

/// LTspice 26.1.1 and QSPICE64 both load RDS in AC but assign it no
/// independent noise. A physical resistor on the same pins does add 4kTR.
#[test]
fn vdmos_rds_is_a_noiseless_leakage_path() {
    for (model, shunt, expected) in [("RDS=1k", "", 0.), ("", "R1 d 0 1k", 4.07137435e-9)] {
        let deck = format!(
            "off state\nVg g 0 DC 0 AC 1\nG1 0 d g 0 1\nM1 d 0 0 mm\n\
             .model mm VDMOS(VTO=3 {model})\n{shunt}\n.end"
        );
        let circuit = Netlist::parse(&deck).unwrap();
        let result = Engine::default().run_ac(&circuit, &[100.]).unwrap();
        let i = result[0]
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("d"))
            .unwrap();
        assert!((result[0].voltages[i].re - 1000.).abs() < 1e-3);
        let (noise, _) = vdmos_noise_at(&deck, SpiceDialect::BestAvailable, 100.);
        assert!((noise - expected).abs() < 1e-14, "{deck}: {noise}");
    }
}

/// A VDMOS body diode's RB is thermal noise in QSPICE and LTspice 26.1.1
/// (QSPICE's `rs` entry for M1's diode, LTspice's `v(M1.rb)`), and QSPICE
/// adds the junction's shot noise (its `id` entry); ngspice-46's
/// `vdmosnoi.c` has neither.
/// Common-source stage of the RG benches at RG = 0, 100 MHz: QSPICE
/// 4.105018e-10 V/√Hz (LTspice 4.10502e-10), RB's share 1.320022e-11
/// (RSpice read 4.102895e-10 without it). An off device with 1 mA pulled out of its drain
/// through the body diode, 1 kHz: QSPICE 4.638946e-10, shot 4.630005e-10,
/// RB 2.878895e-11; P-channel 4.640732e-10 (RB = 60 mΩ: 3.153671e-11);
/// at M=2 4.634477e-10 with RB/2 giving 2.035686e-11. The body diode takes
/// QSPICE's CODATA 2018 kT/q; with the SPICE3 constants it read 2.9e-5 low
/// (forward drop at 1 mA 0.476485920 V against QSPICE's 0.476499540 V).
#[test]
fn a_vdmos_body_diode_adds_its_rb_and_shot_noise_as_qspice_does() {
    let stage = format!(
        "body diode noise\n{}\nVG g 0 DC 3.3 AC 1\nVDD vdd 0 DC 10\nRL vdd d 100\n\
         M1 d g 0 XFET530\n.end\n",
        rg_bench_model("0")
    );
    let n_card = ".model XF VDMOS(Vto=3.2 Rd=40m Rs=25m Rb=50m Kp=8 Lambda=0.01 Cgdmax=1.1n \
                  Cgdmin=50p Cgs=700p Cjo=450p Is=10p)";
    let p_card = ".model XP VDMOS(PCHAN Vto=-3.5 Rd=0.1 Rs=40m Rb=60m Kp=6 Lambda=0.01 \
                  Cgdmax=1.3n Cgdmin=80p Cgs=900p Cjo=600p Is=10p)";
    let forward_n = |m: &str| {
        format!("forward\n{n_card}\nVG g 0 DC 0 AC 1\nI1 d 0 DC 1m\nM1 d g 0 0 XF M={m}\n.end\n")
    };
    let forward_p =
        format!("forward\n{p_card}\nVG g 0 DC 0 AC 1\nI1 0 d DC 1m\nM1 d g 0 0 XP\n.end\n");
    for (label, deck, frequency, total, shot, rb) in [
        (
            "stage",
            stage.clone(),
            1.0e8,
            4.105_018e-10,
            None,
            1.320_022e-11,
        ),
        (
            "forward N",
            forward_n("1"),
            1.0e3,
            4.638_946e-10,
            Some(4.630_005e-10),
            2.878_895e-11,
        ),
        (
            "forward P",
            forward_p,
            1.0e3,
            4.640_732e-10,
            Some(4.630_004e-10),
            3.153_671e-11,
        ),
        (
            "forward N M=2",
            forward_n("2"),
            1.0e3,
            4.634_477e-10,
            Some(4.630_004e-10),
            2.035_686e-11,
        ),
    ] {
        let (got, parts) = vdmos_noise_at(&deck, SpiceDialect::BestAvailable, frequency);
        let tolerance = 2e-6;
        assert!(
            (got / total - 1.0).abs() <= tolerance,
            "{label}: output noise {got:e} V/rtHz against QSPICE's {total:e}"
        );
        let got_rb = parts.get("RB").copied().unwrap_or(0.0);
        assert!(
            (got_rb / rb - 1.0).abs() <= 1e-5,
            "{label}: RB noise {got_rb:e} V/rtHz against QSPICE's {rb:e}"
        );
        if let Some(shot) = shot {
            let got_shot = parts.get("D1").copied().unwrap_or(0.0);
            assert!(
                (got_shot / shot - 1.0).abs() <= 2e-6,
                "{label}: body diode shot noise {got_shot:e} V/rtHz against QSPICE's {shot:e}"
            );
        }
    }
    // ngspice's VDMOS has no junction shot noise; RB is a resistor, noisy in
    // every dialect.
    let (_, parts) = vdmos_noise_at(&forward_n("1"), SpiceDialect::Ngspice, 1.0e3);
    assert!(
        !parts.contains_key("D1"),
        "no body diode shot noise in ngspice"
    );
    assert!(parts.contains_key("RB"), "RB noise in ngspice too");
}

/// A forward body diode is one point, whatever breakdown its card gives: the
/// drop is `N*Vt*ln(1 + I/Is) + I*RB`, as QSPICE and ngspice-46 read it
/// (0.6109 V at 1 mA). With RS and RB both set the search passes through the
/// far side of breakdown, where each step is one thermal voltage: within
/// RELTOL of 60 V, and it used to stop there, at -60.3 V with 76 times the
/// source's current in the diode.
#[test]
fn a_forward_body_diode_never_settles_beyond_its_breakdown() {
    const IS: f64 = 2.071e-12;
    const N: f64 = 1.181;
    const RB: f64 = 0.12;
    // kT/q at 27 C, the card's own TNOM. The two sets of constants in use
    // differ by 2.9e-5 of it, 0.02 mV of these drops.
    const VT: f64 = 0.025865;
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
        for (kind, source, vto) in [("", "I1 0 s", "2.4"), ("PCHAN ", "I1 s 0", "-2.4")] {
            for bv in [20.0, 60.0, 100.0, 600.0] {
                for current in [1e-6, 1e-4, 1e-3, 1e-2] {
                    let deck = format!(
                        "forward body diode\n{source} {current:e}\nM1 0 s s M\n\
                         .model M VDMOS({kind}VTO={vto} KP=0.48 IS={IS:e} N={N} BV={bv} \
                         IBV=1e-5 RS=0.97 RB={RB})\n.op\n.end\n"
                    );
                    let got = vdmos_op_node_voltage(&deck, "s", dialect).abs();
                    let expected = N * VT * (1.0 + current / IS).ln() + current * RB;
                    assert!(
                        (got - expected).abs() < 1e-4,
                        "{dialect:?} {kind}BV={bv} at {current:e} A: {got} V, not {expected}"
                    );
                }
            }
        }
    }
}

/// The same card in breakdown stands at `BV + IBV*RB` when `IBV` flows, by the
/// definition of `IBV`, however large `BV` is.
#[test]
fn a_body_diode_carrying_ibv_stands_at_its_breakdown_voltage() {
    for bv in [20.0, 60.0, 600.0] {
        let deck = format!(
            "body diode in breakdown\nI1 0 d 1m\nM1 d 0 0 M\n\
             .model M VDMOS(VTO=2.4 KP=0.48 IS=2.071e-12 N=1 BV={bv} IBV=1m RS=0.97 RB=0.12)\n\
             .op\n.end\n"
        );
        let got = vdmos_op_node_voltage(&deck, "d", SpiceDialect::BestAvailable);
        let expected = bv + 1e-3 * 0.12;
        assert!(
            (got - expected).abs() < 1e-4,
            "BV={bv}: {got} V, not {expected}"
        );
    }
}

/// The source voltage of a VDMOS `card` with its channel off, `current`
/// flowing into its source: forward through the body diode, or back through
/// its breakdown.
fn vdmos_body_diode_voltage(
    card: &str,
    instance: &str,
    celsius: f64,
    current: f64,
    dialect: SpiceDialect,
) -> f64 {
    let deck = format!(
        "* body diode\nI1 0 s {current}\nM1 0 s s s M {instance}\n\
         .model M VDMOS(IS=1e-12 {card})\n\
         .options temp={celsius} reltol=1e-6\n.op\n.end\n"
    );
    vdmos_op_node_voltage(&deck, "s", dialect)
}

/// QSPICE 80 and LTspice 26.1.1 let IBV flow at BV and take NBV, 1 when not
/// given, for the slope around it. The forward emission coefficient N does
/// not enter: with N=2 this part stood at 60.66 V instead of 60.06 V.
#[test]
fn a_vdmos_body_diode_breaks_down_as_in_qspice() {
    for (card, instance, celsius, current, qspice) in [
        ("VTO=4 BV=60 IBV=1m", "", 27.0, -1e-4, -59.940443760),
        ("VTO=4 BV=60 IBV=1m", "", 27.0, -1e-3, -59.999999995),
        ("VTO=4 BV=60 IBV=1m", "", 27.0, -1e-2, -60.059556192),
        ("VTO=4 BV=60 IBV=1m N=2", "", 27.0, -1e-2, -60.059556192),
        ("VTO=4 BV=60 IBV=1m NBV=3", "", 27.0, -1e-2, -60.178668576),
        ("VTO=4 BV=60", "", 27.0, -1e-2, -60.476449540),
        ("VTO=4 BV=60 IBV=1m", "M=2", 27.0, -1e-2, -60.041627991),
        ("VTO=4 BV=60 IBV=1m NBV=3", "", 127.0, -1e-2, -60.238193891),
        (
            "PCHAN VTO=-4 BV=60 IBV=1m NBV=3",
            "",
            27.0,
            1e-2,
            60.178668576,
        ),
        ("VTO=4 BV=2 IBV=1m", "", 27.0, -1e-6, -1.821331254),
    ] {
        let voltage = vdmos_body_diode_voltage(
            card,
            instance,
            celsius,
            current,
            SpiceDialect::BestAvailable,
        );
        assert!(
            (voltage - qspice).abs() < 1.0e-6,
            "{card} {instance} at {celsius} C and {current:e} A: {voltage:.9} V, QSPICE {qspice:.9} V"
        );
    }
}

/// ngspice 46 at reltol=1e-6: the same slope from NBV, and none from N.
#[test]
fn an_ngspice_vdmos_body_diode_breaks_down_with_its_own_emission_coefficient() {
    for (card, current, ngspice) in [
        ("VTO=4 BV=60 IBV=1m", -1e-4, -59.94044394),
        ("VTO=4 BV=60 IBV=1m", -1e-2, -60.05955623),
        ("VTO=4 BV=60 IBV=1m NBV=3", -1e-3, -60.00000017),
        ("VTO=4 BV=60 IBV=1m N=2", -1e-3, -60.00000006),
    ] {
        let voltage = vdmos_body_diode_voltage(card, "", 27.0, current, SpiceDialect::Ngspice);
        assert!(
            (voltage - ngspice).abs() < 1.0e-6,
            "{card} at {current:e} A: {voltage:.9} V, ngspice {ngspice:.9} V"
        );
    }
}

/// `RB` follows `1 + TRB1*(T-TNOM) + TRB2*(T-TNOM)^2` in QSPICE, LTspice and
/// ngspice; both coefficients were ignored without a word.
#[test]
fn a_vdmos_body_diode_resistance_follows_temperature() {
    for (card, instance, celsius, current, qspice) in [
        ("VTO=4 RB=0.1 TRB1=4m", "", 127.0, 1.0, 0.693218081),
        (
            "VTO=4 RB=0.1 TRB1=4m TRB2=2e-5",
            "",
            127.0,
            1.0,
            0.713218081,
        ),
        (
            "VTO=4 RB=0.1 TRB1=4m TRB2=2e-5",
            "",
            -23.0,
            1.0,
            0.877313047,
        ),
        ("VTO=4 RB=0.1 TRB1=4m", "M=2", 127.0, 1.0, 0.599316804),
        ("PCHAN VTO=-4 RB=0.1 TRB1=4m", "", 127.0, -1.0, -0.693218081),
    ] {
        let voltage = vdmos_body_diode_voltage(
            card,
            instance,
            celsius,
            current,
            SpiceDialect::BestAvailable,
        );
        assert!(
            (voltage - qspice).abs() < 1.0e-6,
            "{card} {instance} at {celsius} C: {voltage:.9} V, QSPICE {qspice:.9} V"
        );
    }
}
