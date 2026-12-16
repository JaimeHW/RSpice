// Rounded MPFR-256 references for the exact binary64 values of these literals.
// Each input previously depended on host libm rounding, overflow or cancellation.
pub const INPUTS: &[(&str, &str, u64)] = &[
    ("exp", "46.191164527571246", 0x4418_eddf_46ba_9208),
    ("asinh", "1e308", 0x4086_2f1d_6695_e8ec),
    ("acosh", "9.115678479029632e307", 0x4086_2e5f_c726_d7d7),
    ("atanh", "-0.9999999999999999", 0xc032_b708_8723_20e2),
    ("atanh", "0.9999999999999999", 0x4032_b708_8723_20e2),
    ("asinh", "1e-200", 0x1668_7e92_154e_f7ac),
];
