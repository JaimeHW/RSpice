//! SPICE value and card formatting.
//!
//! Writes numbers in the engineering form a SPICE parser expects, and lays
//! out cards with continuations where a line would otherwise be too long.

use super::*;
use rspice_design::properties::card_value::card_word;
use rspice_design::properties::component::missing_value;

impl<'a> NetlistGenerator<'a> {
    pub(super) fn get_node_name(&self, point: Point) -> String {
        if let Some(net) = self.connectivity.net_at(point) {
            return net.spice_name();
        }
        // Floating terminal - assign a unique net
        format!(
            "float_{}",
            point.x.unsigned_abs() * 10000 + point.y.unsigned_abs()
        )
    }

    /// A library path quoted as `.include`, `.lib` and `.VERILOGA` read it
    /// back: as a person writes it, so a Windows path keeps its separators and
    /// goes without the prefix of a resolved one. A path that no quote can hold
    /// is written in double quotes for the parser to refuse.
    pub(super) fn quote_path_for_netlist(path: &str) -> String {
        let written = rspice_design::deck::written_path(std::path::Path::new(path));
        let path = written.to_string_lossy();
        rspice_core::netlist::lexer::quote_deck_path(&path).unwrap_or_else(|| format!("\"{path}\""))
    }

    /// The reference a component's card carries, and the stem of every name
    /// the deck derives from that card, such as a synthesized sense source. A
    /// component the deck writes as another element — a lowered controlled
    /// source — heads its card with [`Component::written_element_name`].
    pub(super) fn instance_name(&self, component: &Component) -> String {
        component.emitted_instance_name()
    }

    pub(super) fn format_nodes(&self, nodes: &[String], expected: usize) -> String {
        if nodes.len() >= expected {
            nodes[..expected].join(" ")
        } else {
            // Pad with ground if not enough terminals
            let mut result = nodes.to_vec();
            while result.len() < expected {
                result.push("0".to_string());
            }
            result.join(" ")
        }
    }

    /// The value `component` is written with, empty where something else it
    /// holds stands for one; `None` once the part is refused for having none.
    pub(super) fn stated_value(&mut self, component: &Component) -> Option<String> {
        if let Some(value) = missing_value(component) {
            self.refuse(
                component,
                format!(
                    "{} has no {}. Type one in its properties.",
                    component.name,
                    value.to_lowercase()
                ),
            );
            return None;
        }
        Some(component.value.trim().to_owned())
    }

    /// Format component parameters for SPICE netlist
    ///
    /// Converts the component.params string into proper SPICE format.
    /// Parameters are appended after the value/model in the netlist line.
    ///
    /// # SPICE Parameter Format (Cadence Spectre Parity)
    ///
    /// Passive components: `R1 net1 net2 1k m=2 tc1=0.01`
    /// Sources: `V1 net1 0 DC 5 acmag=1`
    /// MOSFETs: `M1 d g s b nmos w=1u l=180n`
    ///
    /// # Arguments
    /// * `params` - The component.params string (e.g., "m=2 tc1=0.01")
    ///
    /// # Returns
    /// Formatted parameter string with leading space if non-empty
    pub(super) fn format_params(&self, params: &str) -> String {
        let original = params.trim();
        let mut runtime_params = rspice_design::parameters::parse_params_string(original);
        let removed_editor_metadata = runtime_params.remove("model_library").is_some();
        let canonical;
        let trimmed = if removed_editor_metadata {
            canonical = rspice_design::parameters::format_params_string(&runtime_params);
            canonical.trim()
        } else {
            original
        };
        if trimmed.is_empty() {
            String::new()
        } else {
            // Ensure single space separation from previous content
            format!(" {}", trimmed)
        }
    }

    /// Format source value specification
    pub(super) fn format_source_value(&self, component: &Component) -> String {
        // An empty field writes what the property sheet hints for it: one
        // table, read by both.
        let default = |field: &str| {
            rspice_design::stimulus_library::defaults::field_default_or_empty(component.kind, field)
        };
        let source = rspice_design::stimulus_library::resolved::ResolvedSource::new(component);
        let value = source.value;
        let params = &source.params;
        match component.kind {
            ComponentType::VoltageSource | ComponentType::CurrentSource => {
                format!("DC {}", source.primary())
            }
            ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc => {
                let phase = source.field("acphase");
                format!(
                    "DC {} AC {} {}",
                    source.field("dc"),
                    source.primary(),
                    phase
                )
            }
            ComponentType::VoltageSourcePulse => {
                // PULSE(V1 V2 TD TR TF PW PER NP)
                if !Self::has_any_source_parameter(
                    params,
                    &[
                        "v1", "v2", "td", "tr", "tf", "pw", "per", "period", "phase", "np",
                    ],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "PULSE")
                {
                    return literal;
                }
                let v1 = source.field("v1").to_owned();
                let v2 = source.field("v2").to_owned();
                let td = source.field("td").to_owned();
                let tr = source.field("tr").to_owned();
                let tf = source.field("tf").to_owned();
                let pw = source.field("pw").to_owned();
                let per = source.field("per").to_owned();
                let np =
                    Self::get_param_owned_with_aliases(params, &["np", "phase"], "", default("np"));
                format!(
                    "PULSE({})",
                    Self::waveform_arguments(&[v1, v2, td, tr, tf, pw, per], &[(np, "0")])
                )
            }
            ComponentType::CurrentSourcePulse => {
                // PULSE(I1 I2 TD TR TF PW PER NP)
                if !Self::has_any_source_parameter(
                    params,
                    &[
                        "i1", "i2", "td", "tr", "tf", "pw", "per", "period", "phase", "np",
                    ],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "PULSE")
                {
                    return literal;
                }
                let i1 = source.field("i1").to_owned();
                let i2 = source.field("i2").to_owned();
                let td = source.field("td").to_owned();
                let tr = source.field("tr").to_owned();
                let tf = source.field("tf").to_owned();
                let pw = source.field("pw").to_owned();
                let per = source.field("per").to_owned();
                let np =
                    Self::get_param_owned_with_aliases(params, &["np", "phase"], "", default("np"));
                format!(
                    "PULSE({})",
                    Self::waveform_arguments(&[i1, i2, td, tr, tf, pw, per], &[(np, "0")])
                )
            }
            ComponentType::VoltageSourceSin => {
                // SIN(VO VA FREQ TD THETA PHASE [NCYCLES])
                if !Self::has_any_source_parameter(
                    params,
                    &["vo", "va", "freq", "td", "theta", "phase", "ncycles"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "SIN")
                {
                    return literal;
                }
                let vo = source.field("vo").to_owned();
                let va = source.field("va").to_owned();
                let freq = source.field("freq").to_owned();
                let td = source.field("td").to_owned();
                let theta = source.field("theta").to_owned();
                let phase = source.field("phase").to_owned();
                let cycles = source.field("ncycles").to_owned();
                format!(
                    "SIN({})",
                    Self::waveform_arguments(&[vo, va, freq, td, theta, phase], &[(cycles, "")])
                )
            }
            ComponentType::CurrentSourceSin => {
                // SIN(IO IA FREQ TD THETA PHASE [NCYCLES])
                if !Self::has_any_source_parameter(
                    params,
                    &["io", "ia", "freq", "td", "theta", "phase", "ncycles"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "SIN")
                {
                    return literal;
                }
                let io = source.field("io").to_owned();
                let ia = source.field("ia").to_owned();
                let freq = source.field("freq").to_owned();
                let td = source.field("td").to_owned();
                let theta = source.field("theta").to_owned();
                let phase = source.field("phase").to_owned();
                let cycles = source.field("ncycles").to_owned();
                format!(
                    "SIN({})",
                    Self::waveform_arguments(&[io, ia, freq, td, theta, phase], &[(cycles, "")])
                )
            }
            ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => {
                // PWL(T1 V1 T2 V2 ...)
                if !Self::has_any_source_parameter(params, &["pwl_data", "td", "r"])
                    && let Some(literal) = Self::legacy_waveform_literal(value, "PWL")
                {
                    return literal;
                }
                let pwl_data = source.primary();
                let mut specification = format!("PWL({})", Self::table_words(pwl_data));
                if let Some(delay) = params.get("td").filter(|delay| {
                    !delay.trim().is_empty() && !matches!(delay.trim(), "0" | "0.0" | "0s")
                }) {
                    specification.push_str(&format!(" TD={delay}"));
                }
                if let Some(repeat) = params.get("r").filter(|repeat| !repeat.trim().is_empty()) {
                    specification.push_str(&format!(" R={}", repeat.trim()));
                }
                specification
            }
            ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => {
                // PWL FILE="path" [TD=][R=][TSCALE=][VSCALE=][TOFFSET=][VOFFSET=]
                let path = source.field("file").to_owned();
                // The path is always quoted: the reader refuses a bare path
                // containing '=', and a directory name may hold spaces.
                let (route, _) = self.source_table_route(component, &path);
                // A wave file plays one channel of a WAV: its file and its
                // channel are the whole of its line.
                if let Some(channel) = params
                    .get("chan")
                    .map(|channel| channel.trim())
                    .filter(|channel| !channel.is_empty())
                {
                    return format!(
                        "WAVEFILE={} CHAN={channel}",
                        Self::quote_path_for_netlist(route.path())
                    );
                }
                let mut specification =
                    format!("PWL FILE={}", Self::quote_path_for_netlist(route.path()));

                // TSCALE has no zero-valued spelling and the offsets have no
                // unit one, so each modifier states its own unset value rather
                // than sharing a single "is this blank" test.
                for (key, keyword, unset) in [
                    ("td", "TD", "0"),
                    ("r", "R", ""),
                    ("tscale", "TSCALE", "1"),
                    ("vscale", "VSCALE", "1"),
                    ("toffset", "TOFFSET", "0"),
                    ("voffset", "VOFFSET", "0"),
                ] {
                    let value = Self::get_param_owned(params, key, "", "");
                    if !value.trim().is_empty() && value.trim() != unset {
                        specification.push_str(&format!(" {keyword}={}", value.trim()));
                    }
                }
                specification
            }
            ComponentType::VoltageSourceExp => {
                // EXP(V1 V2 TD1 TAU1 TD2 TAU2)
                if !Self::has_any_source_parameter(
                    params,
                    &["v1", "v2", "td1", "tau1", "td2", "tau2", "period", "count"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "EXP")
                {
                    return literal;
                }
                let v1 = source.field("v1").to_owned();
                let v2 = source.field("v2").to_owned();
                let td1 = source.field("td1").to_owned();
                let tau1 = source.field("tau1").to_owned();
                let td2 = source.field("td2").to_owned();
                let tau2 = source.field("tau2").to_owned();
                Self::exp_specification([v1, v2, td1, tau1, td2, tau2], params)
            }
            ComponentType::CurrentSourceExp => {
                // EXP(I1 I2 TD1 TAU1 TD2 TAU2)
                if !Self::has_any_source_parameter(
                    params,
                    &["i1", "i2", "td1", "tau1", "td2", "tau2", "period", "count"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "EXP")
                {
                    return literal;
                }
                let i1 = source.field("i1").to_owned();
                let i2 = source.field("i2").to_owned();
                let td1 = source.field("td1").to_owned();
                let tau1 = source.field("tau1").to_owned();
                let td2 = source.field("td2").to_owned();
                let tau2 = source.field("tau2").to_owned();
                Self::exp_specification([i1, i2, td1, tau1, td2, tau2], params)
            }
            ComponentType::VoltageSourceNoise | ComponentType::CurrentSourceNoise => {
                // DC <offset> TRNOISE(NA NT NALPHA NAMP RTSAM RTSCAPT RTSEMT):
                // white noise via NA/NT, optional 1/f via NALPHA/NAMP, optional
                // random telegraph via the last three. The core requires
                // NT > 0 whenever NA or NAMP is nonzero, 0 <= NALPHA < 2 when
                // NAMP is nonzero, and both RTS mean times positive whenever
                // RTSAM is set and either of them is
                // (`netlist/parser/source_specs.rs:590-615`).
                if !Self::has_any_source_parameter(
                    params,
                    &[
                        "dc", "na", "nt", "nalpha", "namp", "rtsam", "rtscapt", "rtsemt",
                    ],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "TRNOISE")
                {
                    return literal;
                }
                let na = source.field("na").to_owned();
                let nt = source.field("nt").to_owned();
                let nalpha = source.field("nalpha").to_owned();
                let namp = source.field("namp").to_owned();
                let rtsam = source.field("rtsam").to_owned();
                let rtscapt = source.field("rtscapt").to_owned();
                let rtsemt = source.field("rtsemt").to_owned();
                let dc = source.field("dc").to_owned();
                // The RTS triple is a positional tail, so it is trimmed back
                // to the last field that carries information rather than
                // appending ` 0 0 0` to every noise source in every deck. A
                // line that stops after RTSAM reads identically to one that
                // spells two explicit zeroes after it: the parser defaults an
                // omitted RTS field to zero, and zero capture and emission
                // means disable the group (`source_specs.rs:586-607`). The
                // source's noise switch is not read here: it belongs to the
                // source's parasitic resistors, never to the noise train.
                let arguments = Self::waveform_arguments(
                    &[na, nt, nalpha, namp],
                    &[(rtsam, "0"), (rtscapt, "0"), (rtsemt, "0")],
                );
                format!("DC {dc} TRNOISE({arguments})")
            }
            ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => {
                // TRRANDOM(TYPE TS TD PARAM1 PARAM2). All five are written every
                // time: the trailing three are positional, but what PARAM1 and
                // PARAM2 mean changes with TYPE, so a card that named its
                // distribution and then went quiet would be the harder one to
                // read — and unlike the pulse and FM tails there is no fourth
                // family of decks that would gain ` 0 0 0` from spelling them.
                //
                // TYPE is the distribution's name on the sheet and an integer on
                // the card; a spelling the table does not know is passed through
                // as authored so the parser refuses it in its own words, which
                // is what `source_contract::trrandom_findings` already told the
                // editor it would do.
                if !Self::has_any_source_parameter(
                    params,
                    &["type", "ts", "td", "param1", "param2"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "TRRANDOM")
                {
                    return literal;
                }
                let authored_type = source.field("type").to_owned();
                let distribution =
                    rspice_design::properties::trrandom_distribution_number(&authored_type)
                        .map_or_else(
                            || authored_type.trim().to_owned(),
                            |number| number.to_string(),
                        );
                let ts = source.field("ts").to_owned();
                let td = source.field("td").to_owned();
                let param1 = source.field("param1").to_owned();
                let param2 = source.field("param2").to_owned();
                format!("TRRANDOM({distribution} {ts} {td} {param1} {param2})")
            }
            ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm => {
                // SFFM(VO VA FC MDI FM TD PHASEM PHASEC)
                if !Self::has_any_source_parameter(
                    params,
                    &["vo", "va", "fc", "mdi", "fm", "td", "phasem", "phasec"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "SFFM")
                {
                    return literal;
                }
                let vo = source.field("vo").to_owned();
                let va = source.field("va").to_owned();
                let fc = source.field("fc").to_owned();
                let mdi = source.field("mdi").to_owned();
                let fm = source.field("fm").to_owned();
                let td = source.field("td").to_owned();
                let phasem = source.field("phasem").to_owned();
                let phasec = source.field("phasec").to_owned();
                format!(
                    "SFFM({})",
                    Self::waveform_arguments(
                        &[vo, va, fc, mdi, fm],
                        &[(td, "0"), (phasem, "0"), (phasec, "0")]
                    )
                )
            }
            ComponentType::VoltageSourceAm | ComponentType::CurrentSourceAm => {
                // AM(VO VMO VMA FM FC TD PHASEM PHASEC)
                if !Self::has_any_source_parameter(
                    params,
                    &["vo", "vmo", "vma", "fm", "fc", "td", "phasem", "phasec"],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "AM")
                {
                    return literal;
                }
                let vo = source.field("vo").to_owned();
                let vmo = source.field("vmo").to_owned();
                let vma = source.field("vma").to_owned();
                let fm = source.field("fm").to_owned();
                let fc = source.field("fc").to_owned();
                let td = source.field("td").to_owned();
                let phasem = source.field("phasem").to_owned();
                let phasec = source.field("phasec").to_owned();
                format!(
                    "AM({})",
                    Self::waveform_arguments(
                        &[vo, vmo, vma, fm, fc],
                        &[(td, "0"), (phasem, "0"), (phasec, "0")]
                    )
                )
            }
            ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => {
                // LFSR(VLOW VHIGH TDELAY TRISE TFALL RATE SEED [TAPS] jitter):
                // HSPICE's card, with Spectre's jitter names inside the
                // parentheses, where the parser reads them. Explicit taps win;
                // otherwise the register length's standard maximal taps are
                // written, so the line always carries the register it plays.
                let head = [
                    source.field("vlow"),
                    source.field("vhigh"),
                    source.field("td"),
                    source.field("tr"),
                    source.field("tf"),
                    source.field("rate"),
                    source.field("seed"),
                ];
                let mut specification = format!("LFSR({}", head.join(" "));
                if let Some(taps) = Self::prbs_taps(params, default("length")) {
                    specification.push_str(&format!(" [{taps}]"));
                }
                let given = |name: &str| {
                    params
                        .get(name)
                        .map(|value| value.trim())
                        .filter(|value| !value.is_empty())
                };
                for (name, card) in [
                    ("rjrms", "RJRMS"),
                    ("rjseed", "RJSEED"),
                    ("pjamp", "PJAMP"),
                    ("pjfreq", "PJFREQ"),
                ] {
                    if let Some(value) = given(name) {
                        specification.push_str(&format!(" {card}={value}"));
                    }
                }
                // The shape of a periodic jitter there is none of says nothing.
                if given("pjamp").is_some()
                    && let Some(shape) = given("pjtype")
                {
                    specification.push_str(&format!(" PJTYPE={shape}"));
                }
                specification.push(')');
                specification
            }
            ComponentType::VoltageSourceMultiTone | ComponentType::CurrentSourceMultiTone => {
                // SIN(VO VA FREQ TD THETA PHASE) TONE(VA FREQ PHASE) ...: the
                // sine states all six, because the parser wants its FREQ when
                // tones are added to it.
                let (offset, amplitude) = if component.kind == ComponentType::VoltageSourceMultiTone
                {
                    ("vo", "va")
                } else {
                    ("io", "ia")
                };
                let head = [
                    source.field(offset),
                    source.field(amplitude),
                    source.field("freq"),
                    source.field("td"),
                    source.field("theta"),
                    source.field("phase"),
                ];
                let mut specification = format!("SIN({})", head.join(" "));
                for tone in rspice_design::properties::tone_rows(source.field("tones")) {
                    let tone = tone.into_iter().map(card_word).collect::<Vec<_>>();
                    specification.push_str(&format!(" TONE({})", tone.join(" ")));
                }
                specification
            }
            ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => {
                // PAT(VHI VLO TD TR TF TSAMPLE DATA [R=n]). The engine rejects a
                // non-positive TR/TF/TSAMPLE and a DATA string without its
                // leading B, so both are normalized here rather than handed to
                // the parser as an error the user cannot trace back to a field.
                if !Self::has_any_source_parameter(
                    params,
                    &[
                        "vhi",
                        "vlo",
                        "td",
                        "tr",
                        "tf",
                        "tsample",
                        "data",
                        "repeat_count",
                    ],
                ) && let Some(literal) = Self::legacy_waveform_literal(value, "PAT")
                {
                    return literal;
                }
                let vhi = source.field("vhi").to_owned();
                let vlo = source.field("vlo").to_owned();
                let td = source.field("td").to_owned();
                let tr = source.field("tr").to_owned();
                let tf = source.field("tf").to_owned();
                let tsample = source.field("tsample").to_owned();
                let data = Self::pattern_bit_string(&Self::get_param_owned(
                    params,
                    "data",
                    "",
                    default("data"),
                ));
                let repeat = source.field("repeat_count").to_owned();
                let mut specification = format!("PAT({vhi} {vlo} {td} {tr} {tf} {tsample} {data}");
                if !matches!(repeat.trim(), "" | "0") {
                    specification.push_str(&format!(" R={}", repeat.trim()));
                }
                specification.push(')');
                specification
            }
            _ => {
                if value.is_empty() {
                    "DC 0".to_string()
                } else {
                    value.to_string()
                }
            }
        }
    }

    /// Helper to get param value with fallbacks (returns owned String)
    pub(super) fn get_param_owned(
        params: &HashMap<String, String>,
        key: &str,
        value_fallback: &str,
        default: &str,
    ) -> String {
        if let Some(v) = params.get(key)
            && !v.is_empty()
        {
            return v.clone();
        }
        if !value_fallback.is_empty() {
            value_fallback.to_string()
        } else {
            default.to_string()
        }
    }

    fn get_param_owned_with_aliases(
        params: &HashMap<String, String>,
        keys: &[&str],
        value_fallback: &str,
        default: &str,
    ) -> String {
        for key in keys {
            if let Some(value) = params.get(*key)
                && !value.is_empty()
            {
                return value.clone();
            }
        }
        if !value_fallback.is_empty() {
            value_fallback.to_owned()
        } else {
            default.to_owned()
        }
    }

    fn has_any_source_parameter(params: &HashMap<String, String>, keys: &[&str]) -> bool {
        keys.iter().any(|key| params.contains_key(*key))
    }

    /// Join a waveform's mandatory arguments with the optional tail that
    /// follows them, dropping trailing entries still at their default.
    ///
    /// These tails are positional: emitting PHASEC means emitting TD and
    /// PHASEM ahead of it. Writing them unconditionally would work, but it
    /// would also append ` 0 0 0` to every pulse and FM source in every deck
    /// RSpice generates, so the tail is trimmed back to the last field that
    /// carries information.
    /// `EXP(V1 V2 TD1 TAU1 TD2 TAU2 [PERIOD [N]])`: the repeat period and
    /// pulse count follow the six SPICE values only when a period is set, so
    /// a count never lands in the period's place.
    fn exp_specification(mut head: [String; 6], params: &HashMap<String, String>) -> String {
        // A blank TD2 is no fall, so the fall's time constant has nothing to
        // shape and goes with it.
        if head[4].trim().is_empty() {
            head[5].clear();
        }
        let period = Self::get_param_owned(params, "period", "", "");
        let count = Self::get_param_owned(params, "count", "", "");
        let tail = if period.trim().is_empty() {
            Vec::new()
        } else {
            vec![(period, ""), (count, "")]
        };
        format!("EXP({})", Self::waveform_arguments(&head, &tail))
    }

    /// The feedback taps a PRBS line carries, as the card lists them: the
    /// explicit taps when the field holds any, else the standard maximal taps
    /// of the register length. `None` when neither can be read here, such as
    /// a length given by a design variable; the line then carries none, and
    /// the parser's refusal says what to write.
    fn prbs_taps(params: &HashMap<String, String>, default_length: &str) -> Option<String> {
        let explicit = params
            .get("taps")
            .map(|taps| taps.trim())
            .filter(|taps| !taps.is_empty());
        let taps = match explicit {
            Some(text) => {
                return Some(
                    text.split(|c: char| c.is_whitespace() || matches!(c, ',' | '[' | ']'))
                        .filter(|word| !word.is_empty())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            None => {
                let length = params
                    .get("length")
                    .map(|length| length.trim())
                    .filter(|length| !length.is_empty())
                    .unwrap_or(default_length);
                rspice_core::netlist::prbs_standard_taps(rspice_design::properties::prbs_length(
                    length,
                )?)?
            }
        };
        Some(
            taps.iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", "),
        )
    }

    /// The points of an inline table as the card lists them: as they are
    /// written, but for a formula outside braces, which the card would read as
    /// more than one value.
    fn table_words(table: &str) -> std::borrow::Cow<'_, str> {
        let tokens = rspice_design::properties::pwl_table::tokens(table);
        if tokens.iter().all(|token| card_word(token) == *token) {
            return table.into();
        }
        tokens
            .iter()
            .map(|token| card_word(token))
            .collect::<Vec<_>>()
            .join(" ")
            .into()
    }

    fn waveform_arguments(head: &[String], tail: &[(String, &str)]) -> String {
        // A blank field at the end of the head is left off the card, which
        // then means what SPICE makes of the omitted argument (a pulse with
        // no period fires once); nothing after it has a position to be
        // written in.
        let written = head
            .iter()
            .rposition(|value| !value.trim().is_empty())
            .map_or(0, |last| last + 1);
        let mut arguments = head[..written].to_vec();
        let last_meaningful = tail
            .iter()
            .rposition(|(value, default)| value.trim() != *default);
        if let Some(last) = last_meaningful
            && written == head.len()
        {
            arguments.extend(tail[..=last].iter().map(|(value, _)| value.clone()));
        }
        arguments.join(" ")
    }

    /// Normalize a PAT bit pattern to the `B<bits>` form the parser demands.
    ///
    /// Typing `0101` is the obvious mistake to make in a field labelled "bit
    /// pattern", and the parser's answer to it is a deck-level syntax error
    /// naming neither the device nor the field. Anything that is not a bit is
    /// left in place so a genuinely malformed pattern still fails loudly
    /// instead of being silently rewritten into a valid one.
    fn pattern_bit_string(data: &str) -> String {
        let trimmed = data.trim();
        let bits = trimmed.strip_prefix(['b', 'B']).unwrap_or(trimmed);
        if bits.is_empty() || !bits.chars().all(|bit| matches!(bit, '0' | '1')) {
            return trimmed.to_owned();
        }
        format!("b{bits}")
    }

    /// Accept the waveform literals emitted by older project/example data
    /// without ever prefixing the function name a second time. Canonical
    /// property-backed components store the first positional value in
    /// `Component::value` and the remaining fields in `Component::params`.
    fn legacy_waveform_literal(value: &str, waveform: &str) -> Option<String> {
        let literal = value.trim();
        if literal.contains(['\r', '\n']) {
            return None;
        }
        let (name, arguments) = literal.split_once('(')?;
        if !name.trim().eq_ignore_ascii_case(waveform) {
            return None;
        }
        // The call closes; words of the card it came from (`load`, `DC 0`)
        // may follow it.
        let mut depth = 1_usize;
        arguments
            .chars()
            .any(|character| {
                match character {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                depth == 0
            })
            .then(|| literal.to_owned())
    }

    /// Extract optional explicit model name and params string with model= removed.
    ///
    /// Users can provide model either in the primary value field (e.g. "2N2222")
    /// or as `model=<name>` in params. When both are present, params wins.
    pub(super) fn extract_model_override(component: &Component) -> (Option<String>, String) {
        let mut params_map = rspice_design::parameters::parse_params_string(&component.params);
        let explicit_from_params = params_map
            .remove("model")
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        params_map.remove("model_library");
        let params_without_model = rspice_design::parameters::format_params_string(&params_map);

        let explicit_model = explicit_from_params.or_else(|| {
            let value_model = component.value.trim();
            if value_model.is_empty() {
                None
            } else {
                Some(value_model.to_string())
            }
        });

        (explicit_model, params_without_model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netlist_generation_never_discards_malformed_parameters_after_editor_metadata() {
        for params in ["model_library=vendor note='unterminated", "temp=27 TEMP=85"] {
            let mut schematic = Schematic::default();
            let mut component = Component::new(1, ComponentType::Resistor, Point::origin());
            component.name = "R1".to_owned();
            component.value = "1k".to_owned();
            component.params = params.to_owned();
            schematic.document_mut_for_test().components.push(component);
            let mut generator =
                NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
            let deck = generator.generate();
            assert!(
                !generator.nets().is_empty(),
                "connectivity remains available for diagnosis"
            );
            assert!(
                generator
                    .errors()
                    .iter()
                    .any(|error| error.contains("R1: invalid parameter text"))
            );
            assert!(!deck.lines().any(|line| line.starts_with("R1 ")));
            assert_eq!(schematic.document().components[0].params, params);
        }
    }

    #[test]
    fn standalone_source_preview_reports_parameter_errors_instead_of_a_simplified_card() {
        let mut component = Component::new(1, ComponentType::VoltageSource, Point::origin());
        component.name = "V1".to_owned();
        component.value = "2".to_owned();
        component.params = "ac=1 note='unterminated".to_owned();
        let errors = crate::netlist_gen::independent_source_card(
            &component,
            ["in", "0"],
            "V1",
            NetlistSourceData::project(
                &crate::netlist_gen::FixtureSourceFiles,
                None,
                rspice_design::stimulus_library::library::StimulusLibrary::empty(),
            ),
        )
        .unwrap_err();
        assert!(errors[0].contains("unterminated"));
    }

    #[test]
    fn pwl_delay_and_repeat_are_present_in_the_canonical_source_specification() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut source = Component::new(1, ComponentType::VoltageSourcePwl, Point::origin())
            .with_name_value("V1", "0 0 1u 1");
        source.params = "td=2u r=500n".to_owned();

        assert_eq!(
            generator.format_source_value(&source),
            "PWL(0 0 1u 1) TD=2u R=500n"
        );
    }

    /// A blank period leaves PER off the card, and a blank fall delay leaves
    /// the fall off: what SPICE makes of the omitted arguments is one pulse,
    /// and an exponential that only rises, as QSPICE runs
    /// `PULSE(0 1 1u 10n 10n 1u)` and `EXP(0 1 1u 1u)`. A count has no period
    /// to count, and a fall time no fall to shape, so they go too.
    #[test]
    fn a_blank_period_or_fall_delay_is_left_off_the_card() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let line = |kind, params: &str| {
            let mut source = Component::new(1, kind, Point::origin()).with_name_value("V1", "0");
            source.params = params.to_owned();
            generator.format_source_value(&source)
        };
        assert_eq!(
            line(
                ComponentType::VoltageSourcePulse,
                "v2=1 td=1u tr=10n tf=10n pw=1u np=4"
            ),
            "PULSE(0 1 1u 10n 10n 1u)"
        );
        assert_eq!(
            line(ComponentType::CurrentSourcePulse, "i2=1m pw=1u"),
            "PULSE(0 1m 0 1n 1n 1u)"
        );
        assert_eq!(
            line(
                ComponentType::VoltageSourceExp,
                "v2=1 td1=1u tau1=1u tau2=2u"
            ),
            "EXP(0 1 1u 1u)"
        );
        assert_eq!(
            line(ComponentType::CurrentSourceExp, "i2=1m td1=1u tau1=1u"),
            "EXP(0 1m 1u 1u)"
        );
        assert_eq!(
            line(
                ComponentType::VoltageSourceExp,
                "v2=1 td1=1u tau1=1u td2=5u"
            ),
            "EXP(0 1 1u 1u 5u 1u)"
        );
    }

    /// The fields past SPICE's six follow them only when they are set, and a
    /// pulse count never lands in the repeat period's place.
    #[test]
    fn a_sine_burst_and_a_repeating_exponential_write_their_extra_values() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let line = |kind, value: &str, params: &str| {
            let mut source = Component::new(1, kind, Point::origin()).with_name_value("V1", value);
            source.params = params.to_owned();
            generator.format_source_value(&source)
        };
        assert_eq!(
            line(
                ComponentType::VoltageSourceSin,
                "0",
                "va=1 freq=1k ncycles=3"
            ),
            "SIN(0 1 1k 0 0 0 3)"
        );
        assert_eq!(
            line(ComponentType::CurrentSourceSin, "0", "ia=1m freq=1k"),
            "SIN(0 1m 1k 0 0 0)"
        );
        assert_eq!(
            line(
                ComponentType::VoltageSourceExp,
                "0",
                "v2=1 td1=0 tau1=1u td2=5u tau2=1u period=20u count=4"
            ),
            "EXP(0 1 0 1u 5u 1u 20u 4)"
        );
        assert_eq!(
            line(
                ComponentType::CurrentSourceExp,
                "0",
                "i2=1m td1=0 tau1=1u td2=5u tau2=1u count=4"
            ),
            "EXP(0 1m 0 1u 5u 1u)"
        );
    }

    /// The noise switch belongs to the source's parasitic resistors on every
    /// source type; it never turns a noise source's own train off.
    #[test]
    fn the_noise_switch_never_turns_off_a_noise_train() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut source = Component::new(1, ComponentType::CurrentSourceNoise, Point::origin())
            .with_name_value("I1", "1n");
        source.params = "dc=2m isnoisy=false nt=1u".to_owned();

        let line = generator.format_source_value(&source);
        assert!(line.starts_with("DC 2m TRNOISE(1n 1u"), "{line}");
    }

    #[test]
    fn a_zero_tc1_survives_a_rename_and_clearing_it_restores_the_temperature_sweep() {
        use rspice_core::engine::{Engine, SimulationConfig};
        use rspice_core::netlist::Netlist;
        use rspice_design::properties::PropertyCatalog;
        use rspice_design::properties::field_edit::{FieldEdit, edited_part};
        let schematic = Schematic::default();
        let mut generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut sweep = |part: &Component| {
            let line = generator
                .passive_line(part, &["out".into(), "0".into()], &part.name)
                .expect("a part with a value");
            let deck =
                format!("TC1 sweep\nI1 0 out 1m\n{line}\n.model RM R (TC1=0.01 TNOM=27)\n.end\n");
            let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{deck}\n{error}"));
            [27.0, 37.0, 47.0].map(|celsius| {
                let config = SimulationConfig {
                    temperature: celsius + 273.15,
                    ..Default::default()
                };
                Engine::try_new(config)
                    .unwrap()
                    .run_dc_op(&netlist)
                    .unwrap_or_else(|error| panic!("{deck}\n{error}"))
                    .try_voltage_named("out")
                    .unwrap()
            })
        };
        let mut part =
            Component::new(1, ComponentType::Resistor, Point::origin()).with_name_value("R1", "1k");
        part.params = "model=RM tc1=0".to_owned();
        let catalog = PropertyCatalog::new();
        let sheet = catalog.get(part.kind);
        let original = sweep(&part);
        assert!(
            original.iter().all(|v| (v - 1.0).abs() < 1e-6),
            "{original:?}"
        );
        let typed = |part: &Component, field: &str, text: &str| {
            let edits = [FieldEdit::new(field, text)];
            edited_part(part, sheet, &edits, Default::default()).unwrap()
        };
        part = typed(&part, "name", "R2");
        assert_eq!(original, sweep(&part));
        part = typed(&part, "tc1", "");
        let restored = sweep(&part);
        for (measured, expected) in restored.into_iter().zip([1.0, 1.1, 1.2]) {
            assert!((measured - expected).abs() < 1e-6, "{restored:?}");
        }
    }

    #[test]
    fn placed_ac_current_uses_the_same_magnitude_in_label_form_and_card() {
        use rspice_design::properties::{
            PropertyCatalog, component::collect_properties_with_sheet,
        };
        use rspice_design::schematic::value_label::component_value_label;
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut source = Component::new(1, ComponentType::CurrentSourceAc, Point::origin());
        let catalog = PropertyCatalog::new();
        for (authored, expected) in [("", "1"), ("0", "0"), ("2m", "2m")] {
            source.value = authored.to_owned();
            let values = collect_properties_with_sheet(&source, catalog.get(source.kind));
            assert_eq!(
                rspice_design::properties::component::property_value_to_string(&values["ac"]),
                expected
            );
            assert_eq!(component_value_label(&source), format!("AC: {expected} A"));
            assert_eq!(
                generator.format_source_value(&source),
                format!("DC 0 AC {expected} 0")
            );
        }
    }

    #[test]
    fn ac_phase_is_positional_and_editor_catalog_metadata_is_not_netlisted() {
        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        let mut source = Component::new(1, ComponentType::VoltageSourceAc, Point::origin())
            .with_name_value("V1", "2");
        source.params = "acphase=90 model_library=vendor".to_owned();

        assert_eq!(generator.format_source_value(&source), "DC 0 AC 2 90");
        assert_eq!(generator.format_params(&source.params), " acphase=90");
        assert!(!generator.format_params(&source.params).contains("model_"));
    }

    /// A data-file source given a channel plays that channel of a WAV
    /// recording: its line is the file and the channel, and nothing else.
    #[test]
    fn a_channel_makes_a_data_file_line_a_wave_file() {
        let schematic = Schematic::default();
        let generator = NetlistGenerator::new(
            &schematic,
            NetlistSourceData::project(
                &EveryFileThere,
                None,
                rspice_design::stimulus_library::library::StimulusLibrary::empty(),
            ),
        );
        let mut source = Component::new(1, ComponentType::VoltageSourcePwlFile, Point::origin())
            .with_name_value("V1", "take.wav");
        source.params = "chan=1".to_owned();
        let line = generator.format_source_value(&source);
        assert!(
            line.starts_with("WAVEFILE=\"")
                && line.contains("take.wav")
                && line.ends_with("\" CHAN=1"),
            "{line}"
        );

        source.params.clear();
        assert!(
            generator
                .format_source_value(&source)
                .starts_with("PWL FILE=\""),
            "a table file is read as a table"
        );
    }

    /// Every independent source type, on both quantities.
    const SOURCE_KINDS: [ComponentType; 24] = [
        ComponentType::VoltageSource,
        ComponentType::VoltageSourceAc,
        ComponentType::VoltageSourcePulse,
        ComponentType::VoltageSourceSin,
        ComponentType::VoltageSourceExp,
        ComponentType::VoltageSourcePwl,
        ComponentType::VoltageSourcePwlFile,
        ComponentType::VoltageSourceSffm,
        ComponentType::VoltageSourceAm,
        ComponentType::VoltageSourcePat,
        ComponentType::VoltageSourceNoise,
        ComponentType::VoltageSourceRandom,
        ComponentType::CurrentSource,
        ComponentType::CurrentSourceAc,
        ComponentType::CurrentSourcePulse,
        ComponentType::CurrentSourceSin,
        ComponentType::CurrentSourceExp,
        ComponentType::CurrentSourcePwl,
        ComponentType::CurrentSourcePwlFile,
        ComponentType::CurrentSourceSffm,
        ComponentType::CurrentSourceAm,
        ComponentType::CurrentSourcePat,
        ComponentType::CurrentSourceNoise,
        ComponentType::CurrentSourceRandom,
    ];

    /// Whether two source lines carry the same values: the same words, and
    /// numbers equal however they are spelled (`1n`, `1.000n`, `1e-9`).
    fn same_drive(a: &str, b: &str) -> bool {
        let words = |line: &str| {
            line.replace(['(', ')'], " ")
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let number = rspice_vocabulary::quantity::parse_engineering_value;
        let (a, b) = (words(a), words(b));
        a.len() == b.len()
            && a.iter().zip(&b).all(|(a, b)| {
                a.eq_ignore_ascii_case(b)
                    || matches!((number(a), number(b)), (Ok(x), Ok(y))
                        if (x - y).abs() <= 1e-12 * x.abs().max(y.abs()))
            })
    }

    /// A data folder in which every file a line names is there and readable.
    struct EveryFileThere;

    impl crate::netlist_gen::NetlistSourceHost for EveryFileThere {
        fn route_retaining(
            &self,
            stored: &str,
            _: Option<&std::path::Path>,
            _: Option<&rspice_design::stimulus_library::definition::StoredDataFile>,
        ) -> (crate::netlist_gen::TableRoute, Option<String>) {
            (
                crate::netlist_gen::TableRoute::Named(stored.to_owned()),
                None,
            )
        }
        fn is_file(&self, _: &str) -> std::io::Result<bool> {
            Ok(true)
        }
        fn engine_refusal(&self, _: &str, _: Option<u16>) -> Option<String> {
            None
        }
        fn named_file_matches(
            &self,
            _: &str,
            _: &rspice_design::stimulus_library::definition::StoredDataFile,
        ) -> Option<bool> {
            Some(true)
        }
        fn subcircuits_in(&self, _: &str) -> std::collections::BTreeSet<String> {
            std::collections::BTreeSet::new()
        }
        fn reads_named_files(&self) -> bool {
            true
        }
    }

    /// What an empty source field shows as its hint is what the line carries
    /// when the field is left empty, on every type and both quantities:
    /// typing the hint into the field changes nothing the engine reads. A
    /// current FM source once hinted 1 mA for its amplitude and wrote 1 A.
    #[test]
    fn an_empty_source_fields_hint_is_what_its_line_carries() {
        use rspice_design::properties::PropertyCatalog;
        use rspice_design::properties::component::{
            get_primary_property_name, property_value_to_string,
        };
        use rspice_design::stimulus_library::defaults::field_default;
        use rspice_vocabulary::property::PropertyValue;

        let schematic = Schematic::default();
        let generator = NetlistGenerator::new(
            &schematic,
            NetlistSourceData::project(
                &EveryFileThere,
                None,
                rspice_design::stimulus_library::library::StimulusLibrary::empty(),
            ),
        );
        let catalog = PropertyCatalog::new();
        for kind in SOURCE_KINDS {
            let sheet = catalog.get(kind).expect("every source type has a sheet");
            let empty = Component::new(1, kind, Point::origin()).with_name_value("X1", "");
            let empty_line = generator.format_source_value(&empty);
            let mut checked = 0;
            for definition in sheet.iter() {
                let Some(table) = field_default(kind, &definition.name) else {
                    continue;
                };
                // A choice shows its default as its state; a typed field
                // shows it as the faint text in the empty well.
                let shown = match &definition.default_value {
                    PropertyValue::Enum { .. } | PropertyValue::Boolean(_) => {
                        property_value_to_string(&definition.default_value)
                    }
                    _ => definition.empty_reading(),
                };
                if table.is_empty() {
                    assert!(
                        shown.is_empty(),
                        "{kind:?} {}: an empty field writes nothing, so it hints nothing, not {shown:?}",
                        definition.name
                    );
                    continue;
                }
                let mut typed = empty.clone();
                if definition.name == get_primary_property_name(kind) {
                    typed.value = shown.clone();
                } else {
                    typed.params = format!("{}={shown}", definition.name);
                }
                let typed_line = generator.format_source_value(&typed);
                assert!(
                    same_drive(&typed_line, &empty_line),
                    "{kind:?} {}: the field hints {shown:?}; typed, the line is {typed_line:?}, \
                     left empty it is {empty_line:?}",
                    definition.name
                );
                checked += 1;
            }
            assert!(checked > 0, "{kind:?}: no field of its sheet was checked");
        }
    }

    /// A pulse, sine or exponential stimulus switched to the other quantity
    /// is written with the levels it carried, and a source of the quantity
    /// it left refuses it.
    #[test]
    fn a_quantity_switched_stimulus_netlists_its_levels_and_the_other_quantity_refuses_it() {
        use rspice_design::stimulus_library::definition::{StimulusDefinition, StimulusKind};

        let schematic = Schematic::default();
        let generator =
            NetlistGenerator::new(&schematic, crate::netlist_gen::NetlistSourceData::fixture());
        for (kind, params, line) in [
            (
                ComponentType::VoltageSourcePulse,
                "v1=0 v2=3.3 pw=1u per=2u",
                "PULSE(0 3.3 0 1n 1n 1u 2u)",
            ),
            (
                ComponentType::VoltageSourceSin,
                "vo=1 va=2 freq=1k",
                "SIN(1 2 1k 0 0 0)",
            ),
            (
                ComponentType::VoltageSourceExp,
                "v1=0 v2=1 tau1=1u td2=5u",
                "EXP(0 1 0 1u 5u 1u)",
            ),
        ] {
            let mut voltage = StimulusDefinition::new("drive", kind).expect("a stimulus");
            voltage.params = params.to_owned();
            let current = voltage.with_kind(StimulusKind::Current);
            assert_eq!(
                generator.format_source_value(&current.transient_component()),
                line,
                "{kind:?}"
            );
            let mut source = Component::new(1, kind, Point::origin()).with_name_value("V1", "");
            assert!(current.use_on(&mut source).is_err(), "{kind:?}");
            assert_eq!(source.follows, None, "{kind:?}");
            assert_eq!(source.kind, kind, "{kind:?}");
        }
    }
}
