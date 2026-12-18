//! The parameters that mark a MOSFET card as BSIM3 where its LEVEL number
//! names BSIM3 in one simulator and another model in the next. They are
//! dispatch signatures, not complete parameter inventories: the engine routes
//! a card by them and the model catalog names its family by them, so the two
//! agree.

/// The parameter a BSIM3 card states its version with.
pub const BSIM3_VERSION_PARAM: &[&str] = &["VERSION"];

/// Parameters BSIM3 has and the models that share its LEVEL numbers lack.
pub const BSIM3_STRONG_SIGNATURE_PARAMS: &[&str] = &[
    "NCH", "NDEP", "TOXE", "TOXM", "DVT0", "DVT1", "DVT2", "NLX", "W0", "A0", "AGS", "B0", "B1",
    "KETA", "A1", "A2", "RDSW", "PRWG", "PRWB", "WR", "PCLM", "PDIBLC1", "PDIBLC2", "PDIBLCB",
    "DROUT", "PSCBE1", "PSCBE2", "PVAG", "MOBMOD", "CAPMOD", "NQSMOD", "ACNQSMOD", "NOIMOD", "ACM",
    "CALCACM", "BINUNIT", "PARAMCHK",
];

/// Whether a LEVEL=7 card that names the parameters `names` is PSpice's
/// BSIM3.
///
/// PSpice numbers BSIM3 LEVEL=7, and QSPICE and LTspice read every LEVEL=7
/// card as BSIM3v3.3. HSPICE gives LEVEL=7 to another model (Lattin-Jenkins-
/// Grove with SPICE-style parasitics), so a card counts only when it names
/// VERSION or a parameter BSIM3 has and that model lacks. ACM and CALCACM,
/// which every HSPICE MOS level reads, do not count.
pub fn level7_names_pspice_bsim3<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    names.into_iter().any(|name| {
        BSIM3_VERSION_PARAM
            .iter()
            .chain(BSIM3_STRONG_SIGNATURE_PARAMS)
            .filter(|known| !matches!(**known, "ACM" | "CALCACM"))
            .any(|known| known.eq_ignore_ascii_case(name))
    })
}

#[cfg(test)]
mod tests {
    use super::level7_names_pspice_bsim3;

    /// VERSION or a BSIM3 parameter in any case makes a LEVEL=7 card
    /// BSIM3; the classic MOS parameters and the HSPICE area model's ACM do
    /// not.
    #[test]
    fn a_level7_card_is_bsim3_by_version_or_a_bsim3_parameter() {
        assert!(level7_names_pspice_bsim3(["level", "version", "vth0"]));
        assert!(level7_names_pspice_bsim3(["tox", "Pdiblc1"]));
        assert!(!level7_names_pspice_bsim3(["level", "vto", "kp", "gamma"]));
        assert!(!level7_names_pspice_bsim3([
            "level", "vto", "acm", "calcacm"
        ]));
    }
}
