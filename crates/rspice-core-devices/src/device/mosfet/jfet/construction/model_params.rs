use super::*;

impl Jfet {
    /// Set model parameters from a HashMap (for .MODEL statement parsing)
    pub fn with_model_params(mut self, params: &std::collections::HashMap<String, Value>) -> Self {
        let mut p = self.params.clone();

        if let Some(level) = params.get("LEVEL").copied().filter(|v| v.is_finite()) {
            p.hfet_level = level.round() as i32;
        }
        if matches!(p.channel_model, JfetChannelModel::Hfet1) && p.hfet_level == 6 {
            p.n = 5.0;
            p.hfet_js1s = 0.0;
            p.hfet_js2s = 0.0;
            p.hfet_js1d = 0.0;
            p.hfet_js2d = 0.0;
            p.hfet_ggr = 0.0;
            p.hfet_cf = 0.0;
        }
        if let Some(v) = params.get("GATEMOD").copied().filter(|v| v.is_finite()) {
            p.hfet_gatemod = v.round() != 0.0;
        }

        if let Some(v) = params
            .get("VTO")
            .or_else(|| params.get("VT0"))
            .copied()
            .filter(|v| v.is_finite())
        {
            p.vto = v;
        }

        // Level 1 spells the Sydney doping tail `B` (jfet.c), so B is never
        // BETA there.
        let beta_from_card = params
            .get("BETA")
            .copied()
            .or_else(|| {
                (!matches!(
                    p.channel_model,
                    JfetChannelModel::ShichmanHodges
                        | JfetChannelModel::LegacyMesfet
                        | JfetChannelModel::XyceSydney
                        | JfetChannelModel::XyceModifiedShockley
                ))
                .then(|| params.get("B").copied())
                .flatten()
            })
            .filter(|v| v.is_finite() && *v >= 0.0);
        let idss_from_card = params
            .get("IDSS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0);
        if let Some(beta) = beta_from_card {
            p.beta = beta;
        } else if let Some(idss) = idss_from_card {
            let vto2 = p.vto * p.vto;
            if vto2 > 1e-30 {
                p.beta = idss / vto2;
            }
        }

        if let Some(v) = params
            .get("LAMBDA")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.lambda = v;
        }
        if let Some(v) = params
            .get("IS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.is = v;
        }
        if let Some(v) = params
            .get("JS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            if matches!(p.channel_model, JfetChannelModel::Hfet1) && p.hfet_level == 6 {
                p.hfet_js = v;
            } else {
                p.is = v;
            }
        }
        if let Some(v) = params
            .get("CGS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.cgs = v;
        }
        if let Some(v) = params
            .get("CGD")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.cgd = v;
        }
        if let Some(v) = params
            .get("PB")
            .or_else(|| params.get("VBI"))
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.pb = v;
        }
        if let Some(v) = params.get("M").copied().filter(|v| {
            v.is_finite()
                && (*v > 0.0 || (*v == 0.0 && !matches!(p.channel_model, JfetChannelModel::Hfet1)))
        }) {
            if matches!(p.channel_model, JfetChannelModel::Hfet1) {
                p.hfet_m = v;
            } else {
                p.m = v;
            }
        }

        if matches!(p.channel_model, JfetChannelModel::Hfet1) {
            if let Some(v) = params
                .get("RD")
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                p.rd = v;
            }
            if let Some(v) = params
                .get("RS")
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                p.rs = v;
            }
            if let Some(v) = params
                .get("RDI")
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                p.hfet_rdi = v;
            }
            if let Some(v) = params
                .get("RSI")
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                p.hfet_rsi = v;
            }
        } else {
            if let Some(v) = params
                .get("RD")
                .or_else(|| params.get("RDI"))
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                p.rd = v;
            }
            if let Some(v) = params
                .get("RS")
                .or_else(|| params.get("RSI"))
                .copied()
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                p.rs = v;
            }
        }

        if let Some(v) = params.get("FC").copied().filter(|v| {
            v.is_finite()
                && (matches!(
                    p.channel_model,
                    JfetChannelModel::XyceSydney | JfetChannelModel::XyceModifiedShockley
                ) || (*v >= 0.0 && *v < 1.0))
        }) {
            p.fc = v;
        }
        if let Some(v) = params
            .get("N")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.n = v;
        }
        if let Some(v) = params.get("ETA").copied().filter(|v| v.is_finite()) {
            p.eta = v;
        }
        if let Some(v) = params.get("THETA").copied().filter(|v| v.is_finite()) {
            if matches!(p.channel_model, JfetChannelModel::XyceModifiedShockley) {
                p.jfet2_theta = v;
            } else {
                p.mesa_theta = v;
            }
        }
        if let Some(v) = params.get("ALPHA").copied().filter(|v| v.is_finite()) {
            p.mesa_alpha = v;
        }
        if let Some(v) = params
            .get("B")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.mes_b = v;
        }
        if matches!(p.channel_model, JfetChannelModel::ShichmanHodges) {
            if let Some(v) = params.get("B").copied().filter(|v| v.is_finite()) {
                p.doping_tail = v;
            }
            if let Some(v) = params.get("TCV").copied().filter(|v| v.is_finite()) {
                p.tcv = v;
            }
            if let Some(v) = params.get("VTOTC").copied().filter(|v| v.is_finite()) {
                p.vtotc = Some(v);
            }
            if let Some(v) = params.get("BEX").copied().filter(|v| v.is_finite()) {
                p.bex = v;
            }
            if let Some(v) = params.get("BETATCE").copied().filter(|v| v.is_finite()) {
                p.betatce = Some(v);
            }
            if let Some(v) = params.get("EG").copied().filter(|v| v.is_finite()) {
                p.eg = v;
            }
            if let Some(v) = params.get("XTI").copied().filter(|v| v.is_finite()) {
                p.xti = Some(v);
            }
        }
        if let Some(v) = params.get("TC").copied().filter(|v| v.is_finite()) {
            p.mesa_tc = v;
        }
        if let Some(v) = params
            .get("ZETA")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_zeta = v;
        }
        if let Some(v) = params
            .get("LAMBDAHF")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.mesa_lambdahf = v;
        }
        if let Some(v) = params
            .get("SIGMA0")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.sigma0 = v;
        }
        if let Some(&v) = params.get("KF") {
            p.kf = v;
        }
        if let Some(&v) = params.get("AF") {
            p.af = v;
        }
        if let Some(&v) = params.get("EF") {
            p.ef = v;
        }

        macro_rules! set_jfet2_nonnegative {
            ($name:literal, $field:ident) => {
                if let Some(v) = params
                    .get($name)
                    .copied()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                {
                    p.$field = v;
                }
            };
        }
        macro_rules! set_jfet2_positive {
            ($name:literal, $field:ident) => {
                if let Some(v) = params
                    .get($name)
                    .copied()
                    .filter(|v| v.is_finite() && *v > 0.0)
                {
                    p.$field = v;
                }
            };
        }
        macro_rules! set_jfet2_finite {
            ($name:literal, $field:ident) => {
                if let Some(v) = params.get($name).copied().filter(|v| v.is_finite()) {
                    p.$field = v;
                }
            };
        }

        set_jfet2_finite!("ACGAM", jfet2_acgam);
        set_jfet2_nonnegative!("CDS", jfet2_capds);
        set_jfet2_finite!("DELTA", jfet2_delta);
        set_jfet2_finite!("THETA", jfet2_theta);
        set_jfet2_finite!("HFETA", jfet2_hfeta);
        set_jfet2_finite!("HFE1", jfet2_hfe1);
        set_jfet2_finite!("HFE2", jfet2_hfe2);
        set_jfet2_finite!("HFG1", jfet2_hfg1);
        set_jfet2_finite!("HFG2", jfet2_hfg2);
        set_jfet2_finite!("MVST", jfet2_mvst);
        set_jfet2_finite!("MXI", jfet2_mxi);
        set_jfet2_nonnegative!("IBD", jfet2_ibd);
        set_jfet2_finite!("LFGAM", jfet2_lfgam);
        set_jfet2_finite!("LFG1", jfet2_lfg1);
        set_jfet2_finite!("LFG2", jfet2_lfg2);
        set_jfet2_positive!("P", jfet2_p);
        set_jfet2_positive!("Q", jfet2_q);
        set_jfet2_nonnegative!("TAUD", jfet2_taud);
        set_jfet2_nonnegative!("TAUG", jfet2_taug);
        set_jfet2_positive!("VBD", jfet2_vbd);
        set_jfet2_finite!("VER", jfet2_ver);
        set_jfet2_finite!("VST", jfet2_vst);
        set_jfet2_finite!("XC", jfet2_xc);
        set_jfet2_positive!("XI", jfet2_xi);
        set_jfet2_nonnegative!("Z", jfet2_z);
        set_jfet2_finite!("HFGAM", jfet2_hfgam);

        if let Some(v) = params
            .get("MC")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_mc = v;
        }
        if let Some(v) = params
            .get("GAMMA")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_gamma = v;
        }
        if let Some(v) = params.get("VSIGMAT").copied().filter(|v| v.is_finite()) {
            p.hfet_vsigmat = v;
        }
        if let Some(v) = params
            .get("VSIGMA")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_vsigma = v;
        }
        if let Some(v) = params
            .get("MU")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_mu = v;
        }
        if let Some(v) = params
            .get("DI")
            .or_else(|| params.get("D"))
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_di = v;
        }
        if let Some(v) = params
            .get("DU")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_du = v;
        }
        if let Some(v) = params
            .get("ND")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_nd = v;
        }
        if let Some(v) = params
            .get("NDU")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_ndu = v;
        }
        if let Some(v) = params
            .get("TH")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_th = v;
        }
        if let Some(v) = params
            .get("NDELTA")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_ndelta = v;
        }
        if let Some(v) = params
            .get("DELTA")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_delta = v;
        }
        if let Some(v) = params
            .get("VS")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_vs = v;
        }
        if let Some(v) = params
            .get("NMAX")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_nmax = v;
        }
        if let Some(v) = params
            .get("DELTAD")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_deltad = v;
        }
        if let Some(v) = params
            .get("EPSI")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_epsi = v;
        }
        if let Some(v) = params
            .get("CAS")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_cas = v;
        }
        if let Some(v) = params
            .get("CBS")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.mesa_cbs = v;
        }
        if let Some(v) = params
            .get("JS1S")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_js1s = v;
        }
        if let Some(v) = params
            .get("JS2S")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_js2s = v;
        }
        if let Some(v) = params
            .get("JS1D")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_js1d = v;
        }
        if let Some(v) = params
            .get("JS2D")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_js2d = v;
        }
        if let Some(v) = params
            .get("M1S")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_m1s = v;
        }
        if let Some(v) = params
            .get("M2S")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_m2s = v;
        }
        if let Some(v) = params
            .get("M1D")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_m1d = v;
        }
        if let Some(v) = params
            .get("M2D")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_m2d = v;
        }
        if matches!(p.channel_model, JfetChannelModel::Hfet1) && matches!(p.hfet_level, 2..=5) {
            for (name, value) in [
                ("RG", &mut p.hfet_rg),
                ("RI", &mut p.hfet_ri),
                ("RF", &mut p.hfet_rf),
            ] {
                if let Some(&r) = params.get(name) {
                    *value = r;
                }
            }
        }
        if let Some(v) = params
            .get("RGS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_rgs = v;
        }
        if let Some(v) = params
            .get("RGD")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_rgd = v;
        }
        if let Some(v) = params
            .get("GGR")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_ggr = v;
        }
        // GATEMOD=1 thermal gate-model parameters (ngspice hfetsetup.c
        // names and defaults).
        if let Some(v) = params.get("CK1").copied().filter(|v| v.is_finite()) {
            p.hfet_ck1 = v;
        }
        if let Some(v) = params.get("CK2").copied().filter(|v| v.is_finite()) {
            p.hfet_ck2 = v;
        }
        if let Some(v) = params.get("CM1").copied().filter(|v| v.is_finite()) {
            p.hfet_cm1 = v;
        }
        if let Some(v) = params.get("CM2").copied().filter(|v| v.is_finite()) {
            p.hfet_cm2 = v;
        }
        if let Some(v) = params.get("CM3").copied().filter(|v| v.is_finite()) {
            p.hfet_cm3 = v;
        }
        if let Some(v) = params
            .get("MT1")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_mt1 = v;
        }
        if let Some(v) = params
            .get("MT2")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_mt2 = v;
        }
        if let Some(v) = params
            .get("MV1")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_mv1 = v;
        }
        if let Some(v) = params.get("TALPHA").copied().filter(|v| v.is_finite()) {
            p.hfet_talpha = v;
        }
        if let Some(v) = params.get("A1").copied().filter(|v| v.is_finite()) {
            p.hfet_a1 = v;
        }
        if let Some(v) = params.get("A2").copied().filter(|v| v.is_finite()) {
            p.hfet_a2 = v;
        }
        if let Some(v) = params.get("DEL").copied().filter(|v| v.is_finite()) {
            p.hfet_del = v;
        }
        if let Some(v) = params.get("KLAMBDA").copied().filter(|v| v.is_finite()) {
            p.hfet_klambda = v;
        }
        if let Some(v) = params.get("KMU").copied().filter(|v| v.is_finite()) {
            p.hfet_kmu = v;
        }
        if let Some(v) = params.get("KNMAX").copied().filter(|v| v.is_finite()) {
            p.hfet_knmax = v;
        }
        if matches!(p.hfet_level, 2..=4) {
            for (slot, key) in p
                .mesa_rtc
                .iter_mut()
                .zip(["RTC1", "RTC2"])
                .chain(p.mesa_xtm.iter_mut().zip(["XTM0", "XTM1", "XTM2"]))
                .chain(p.mesa_mu_secondary.iter_mut().zip(["MU1", "MU2"]))
            {
                if let Some(v) = params.get(key).copied().filter(|v| v.is_finite()) {
                    *slot = v;
                }
            }
            // MESA's temperature parameters are entered in Celsius, including
            // TETA1 which is zero kelvin only when omitted (mesamparam.c).
            for (slot, key) in p
                .mesa_teta
                .iter_mut()
                .zip(["TETA0", "TETA1"])
                .chain([(&mut p.mesa_tmu, "TMU"), (&mut p.mesa_tlambda, "TLAMBDA")])
            {
                if let Some(v) = params.get(key).copied().filter(|v| v.is_finite()) {
                    *slot = v + 273.15;
                }
            }
        }
        let kvto = if matches!(p.hfet_level, 2..=4) {
            params.get("TVTO").or_else(|| params.get("ALPHAT"))
        } else {
            params.get("KVTO")
        };
        if let Some(v) = kvto.copied().filter(|v| v.is_finite()) {
            p.hfet_kvto = v;
        }
        if let Some(v) = params
            .get("ETA1")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_eta1 = v;
        }
        if let Some(v) = params
            .get("D1")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_d1 = v;
        }
        if let Some(v) = params.get("VT1").copied().filter(|v| v.is_finite()) {
            p.hfet_vt1 = v;
        }
        if let Some(v) = params
            .get("ETA2")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_eta2 = v;
        }
        if let Some(v) = params
            .get("D2")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_d2 = v;
        }
        if let Some(v) = params.get("VT2").copied().filter(|v| v.is_finite()) {
            p.hfet_vt2 = v;
        }
        if let Some(v) = params
            .get("P")
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            p.hfet_p = v;
        }
        if let Some(v) = params.get("KAPPA").copied().filter(|v| v.is_finite()) {
            p.hfet_kappa = v;
        }
        if let Some(v) = params
            .get("DELF")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_delf_freq = v;
        }
        if let Some(v) = params
            .get("FGDS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_fgds = v;
        }
        if let Some(v) = params
            .get("CDS")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_cds = v;
        }
        if let Some(v) = params
            .get("CF")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.hfet_cf = v;
        }
        if let Some(v) = params
            .get("ASTAR")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.mesa_astar = v;
        }
        if let Some(v) = params
            .get("PHIB")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            // Both model cards specify barrier heights in eV. The thermal
            // emission law and stored defaults use joules.
            p.mesa_phib = v * crate::constants::Q_ELECTRON;
            p.hfet_phib = p.mesa_phib;
        }
        if let Some(v) = params
            .get("PHIB1")
            .or_else(|| params.get("TPHIB"))
            .copied()
            .filter(|v| v.is_finite())
        {
            p.mesa_phib1 = v * crate::constants::Q_ELECTRON;
        }
        if let Some(v) = params
            .get("XCHI")
            .or_else(|| params.get("TGGR"))
            .copied()
            .filter(|v| v.is_finite())
        {
            p.mesa_xchi = v;
        }
        if let Some(v) = params.get("TF").copied().filter(|v| v.is_finite()) {
            let tf_k = v + 273.15;
            if matches!(p.hfet_level, 2..=4) {
                p.mesa_tf = tf_k;
            } else {
                p.hfet_tf = tf_k;
            }
        }
        if let Some(v) = params
            .get("FLO")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.mesa_flo = v;
        }
        if let Some(v) = params
            .get("DELFO")
            .copied()
            .filter(|v| v.is_finite() && *v >= 0.0)
        {
            p.mesa_delfo = v;
        }
        if let Some(v) = params
            .get("TNOM")
            .copied()
            .filter(|v| v.is_finite() && *v > -273.15)
        {
            p.tnom = v + 273.15;
        }
        self.params = p;
        self
    }
}
