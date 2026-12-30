//! Model and subcircuit cards.
//!
//! Emits the model definitions the instance cards reference, and the
//! subcircuit bodies for hierarchical blocks.
//!
//! Two kinds of card are written here, and the difference matters. A switch,
//! a transmission line, a coupled line, a memristor or a magnetic core carries
//! its own parameters on its own card: the sheet offers RON, ROFF, VT, the
//! RLGC entries, and a per-instance card is the only place those can go. A
//! semiconductor the user never bound a model to carries nothing: it names its
//! family's generic card, which the engine resolves to the standard SPICE
//! defaults wherever the deck defines no model of that name
//! (`rspice_core::library::GenericDeviceFamily`). Which family that is, and
//! whether there is one, is the component's own answer
//! (`Component::unchosen_model`), so a bare placement means the same thing in
//! the editor, in the deck and at bind time.

use rspice_design::schematic::component::{ModelRequirement, UnchosenModel};

use super::*;

/// Why the deck cannot carry `parts`, the placements of `requirement`'s kind
/// with no model, in designator order: one error for the kind, which names
/// the one placement or counts them and names the first.
fn no_model_error(parts: &[DrawnPart], requirement: ModelRequirement) -> String {
    match parts {
        [part] => format!(
            "{} has no model, so the deck cannot carry it: it is {}, and {}. Choose a model \
             for it in the inspector.",
            part.name,
            requirement.device(),
            requirement.reason()
        ),
        _ => format!(
            "{} have no model, so the deck cannot carry them; the first is {}. {}",
            requirement.counted(parts.len()),
            parts.first().map_or("", |part| part.name.as_str()),
            requirement.need()
        ),
    }
}

/// A ` NAME=value` fragment for a switch model parameter the user left blank,
/// or nothing at all.
///
/// Omission is not the same as a written default here: a switch with no
/// SMOOTH is the engine's ideal SPICE3 switch, and any written width would
/// silently turn every deck that never asked for one into a smooth switch.
fn optional_model_param(
    params: &std::collections::HashMap<String, String>,
    key: &str,
    card_name: &str,
) -> String {
    params
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(|value| format!(" {card_name}={value}"))
        .unwrap_or_default()
}

impl<'a> NetlistGenerator<'a> {
    /// The model an instance card names, for a semiconductor whose card is a
    /// statement about what it is rather than a carrier for its own values.
    ///
    /// An explicit binding is trusted verbatim. Otherwise the placement names
    /// its family's generic card, and no card is written beside it: the engine
    /// supplies the empty card only where the deck defines no model of that
    /// name, so a card of the user's own under that name always wins.
    ///
    /// `None`, with the reason recorded as a generation error, when the
    /// placement must be given a model first, which leaves the caller to emit
    /// no instance line rather than one that would run the wrong device.
    pub(super) fn get_default_device_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> Option<String> {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(model_name.to_string());
        }

        match component.unchosen_model()? {
            UnchosenModel::StandardDefaults(family) => Some(family.model_name().to_owned()),
            UnchosenModel::MustBeChosen(requirement) => {
                let part = DrawnPart::new(self.cell_view.clone(), component);
                self.unmodelled.entry(requirement).or_default().push(part);
                None
            }
        }
    }

    /// State each kind of placement left out for want of a model as one
    /// error, on the first of them, once the instances are written.
    pub(super) fn state_unmodelled_placements(&mut self) {
        for (requirement, mut parts) in std::mem::take(&mut self.unmodelled) {
            parts.sort_by(|left, right| {
                rspice_vocabulary::natural_order::natural_cmp(&left.name, &right.name)
            });
            let error = GenerationError::from(no_model_error(&parts, requirement));
            self.errors.push(match parts.into_iter().next() {
                Some(first) => error.at(ErrorPlace::Part(first)),
                None => error,
            });
        }
    }

    /// State each compact model that this version of RSpice has otherwise
    /// than the parts placed with it as one error, on the first of them.
    pub(super) fn state_older_models(&mut self) {
        let older = std::mem::take(&mut self.older_models);
        if older.is_empty() {
            return;
        }
        let mut said = rspice_design::schematic::generated_veriloga_catalog::older_model_refusals(
            self.schematic,
        );
        for (model, (first, refusal)) in older {
            let error = GenerationError::from(said.remove(&model).unwrap_or(refusal));
            self.errors.push(error.at(ErrorPlace::Part(first)));
        }
    }

    /// Get a current-controlled switch model (CSW) and add to models.
    pub(super) fn get_iswitch_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> String {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            return model_name.to_string();
        }

        let model_name = format!("isw_{}", component.name);

        if !self.models.contains_key(&model_name) {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            let it = Self::get_param_owned(&params, "it", "", "1m");
            let ih = Self::get_param_owned(&params, "ih", "", "0");
            let ron = Self::get_param_owned(&params, "ron", "", "1");
            let roff = Self::get_param_owned(&params, "roff", "", "1meg");
            let smooth = optional_model_param(&params, "smooth", "SMOOTH");
            self.models.insert(
                model_name.clone(),
                format!(
                    ".MODEL {} CSW (IT={} IH={} RON={} ROFF={}{})",
                    model_name, it, ih, ron, roff, smooth
                ),
            );
        }

        model_name
    }

    /// Get an expression-controlled switch model card.
    ///
    /// Deliberately not the `SW` card the voltage switch synthesizes: the
    /// generic-switch builder only honours ON/OFF/ONH/OFFH/RON/ROFF and
    /// silently drops everything else, so a VT/VH card would leave the
    /// device on its default 0..1 control window whatever the user typed.
    pub(super) fn get_generic_switch_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> String {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            return model_name.to_string();
        }

        let model_name = format!("sw_{}", component.name);

        if !self.models.contains_key(&model_name) {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            let on = Self::get_param_owned(&params, "on", "", "1");
            let off = Self::get_param_owned(&params, "off", "", "0");
            let ron = Self::get_param_owned(&params, "ron", "", "1");
            let roff = Self::get_param_owned(&params, "roff", "", "1e12");
            let onh = optional_model_param(&params, "onh", "ONH");
            let offh = optional_model_param(&params, "offh", "OFFH");
            self.models.insert(
                model_name.clone(),
                format!(
                    ".MODEL {} SW (ON={} OFF={} RON={} ROFF={}{}{})",
                    model_name, on, off, ron, roff, onh, offh
                ),
            );
        }

        model_name
    }

    /// The lossy transmission line's model: the library model it names, kept
    /// as its own type, or a card generated from its per-length RLGC values
    /// for the engine's line that solves them (see [`lossy_line_card`]).
    /// `None`, with the reason recorded, when neither line solves them.
    pub(super) fn get_lossy_tline_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> Option<String> {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(model_name.to_string());
        }

        let params = rspice_design::parameters::parse_params_string(&component.params);
        let r = Self::get_param_owned(&params, "r", "", "1");
        let l = Self::get_param_owned(&params, "l", "", "250n");
        let g = Self::get_param_owned(&params, "g", "", "0");
        let c = Self::get_param_owned(&params, "c", "", "100p");
        let len = Self::get_param_owned(&params, "len", "", "1");
        let card = match lossy_line_card(&r, &l, &g, &c) {
            Ok(card) => card,
            Err(reason) => {
                self.refuse(
                    component,
                    format!("Lossy transmission line '{}' {reason}", component.name),
                );
                return None;
            }
        };
        let model_name = match card {
            LossyLineCard::Ltra => format!("ltra_{}", component.name),
            LossyLineCard::Txl => format!("txl_{}", component.name),
        };
        if !self.models.contains_key(&model_name) {
            let card = match card {
                LossyLineCard::Ltra => {
                    format!(".MODEL {model_name} LTRA (R={r} L={l} C={c} G={g} LEN={len})")
                }
                LossyLineCard::Txl => {
                    format!(".MODEL {model_name} TXL (R={r} L={l} G={g} C={c} LENGTH={len})")
                }
            };
            self.models.insert(model_name.clone(), card);
        }

        Some(model_name)
    }

    /// Get a two-conductor CPL model card. R/L/C/G are upper-triangle
    /// (11, 12, 22) per-length entries; the core validates passivity.
    pub(super) fn get_cpl_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> String {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            return model_name.to_string();
        }

        let model_name = format!("cpl_{}", component.name);

        if !self.models.contains_key(&model_name) {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            let entry = |key: &str, default: &str| Self::get_param_owned(&params, key, "", default);
            // The CPL card body is re-read from raw source text by a
            // line-oriented parser: one matrix key per `+` continuation.
            self.models.insert(
                model_name.clone(),
                format!(
                    ".MODEL {} CPL\n+ R = ({} {} {})\n+ L = ({} {} {})\n+ C = ({} {} {})\n+ G = ({} {} {})\n+ LENGTH = {}",
                    model_name,
                    entry("r11", "0.1"),
                    entry("r12", "0"),
                    entry("r22", "0.1"),
                    entry("l11", "380n"),
                    entry("l12", "60n"),
                    entry("l22", "380n"),
                    entry("c11", "120p"),
                    entry("c12", "-12p"),
                    entry("c22", "120p"),
                    entry("g11", "0"),
                    entry("g12", "0"),
                    entry("g22", "0"),
                    entry("length", "0.1"),
                ),
            );
        }

        model_name
    }

    /// Get a memristor model card (Xyce TEAM, LEVEL=2).
    pub(super) fn get_memristor_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> String {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            return model_name.to_string();
        }

        let model_name = format!("mem_{}", component.name);

        if !self.models.contains_key(&model_name) {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            // The engine rejects a TEAM card carrying any key outside its own
            // set, so only the keys it reads may be forwarded — and every one
            // it reads is offered on the sheet. Blank fields are omitted so the
            // engine's default stands rather than being restated here, where it
            // could drift.
            let mut card = format!(".MODEL {model_name} MEMRISTOR (LEVEL=2");
            for key in [
                "ron", "roff", "xon", "xoff", "xscaling", "kon", "koff", "alphaon", "alphaoff",
                "ion", "ioff", "wt", "d", "p", "j", "aon", "aoff", "wc",
            ] {
                card.push_str(&optional_model_param(&params, key, &key.to_uppercase()));
            }
            card.push(')');
            self.models.insert(model_name.clone(), card);
        }

        model_name
    }

    /// Get the Jiles-Atherton magnetic-core model for a saturable inductor.
    ///
    /// The core parameters (saturation magnetization, anhysteretic shape,
    /// pinning, geometry, turns) ride on a `.MODEL <name> CORE` card built
    /// from the component's property values. An explicit `model=` override
    /// binds a library core model instead.
    pub(super) fn get_saturable_core_model(&mut self, component: &Component) -> String {
        let mut params = rspice_design::parameters::parse_params_string(&component.params);
        if let Some(model_name) = params
            .remove("model")
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
        {
            return model_name;
        }

        let model_name = format!("core_{}", component.name);

        if !self.models.contains_key(&model_name) {
            // The schematic stores μ₀Ms in tesla. Standalone CORE cards
            // use Ms in A/m, including values evaluated at each .step.
            let tesla = Self::get_param_owned(&params, "ms", "", "0.4");
            let mu_0 = 4.0 * std::f64::consts::PI * 1e-7;
            let ms = match rspice_vocabulary::quantity::parse_engineering_value(&tesla) {
                Ok(value) => format!("{:e}", value / mu_0),
                Err(_) => {
                    let expression = tesla.trim();
                    let expression = expression
                        .strip_prefix('{')
                        .and_then(|s| s.strip_suffix('}'))
                        .unwrap_or(expression);
                    format!("{{({expression})/{mu_0:e}}}")
                }
            };
            let a = Self::get_param_owned(&params, "a", "", "200");
            let k = Self::get_param_owned(&params, "k", "", "150");
            let c = Self::get_param_owned(&params, "c", "", "0.1");
            let alpha = Self::get_param_owned(&params, "alpha", "", "1e-4");
            let area = Self::get_param_owned(&params, "area", "", "1e-4");
            let length = Self::get_param_owned(&params, "length", "", "0.1");
            // Without turns the engine fits them to the inductance.
            let turns = optional_model_param(&params, "n", "N");
            self.models.insert(
                model_name.clone(),
                format!(
                    ".MODEL {} CORE (MS={} A={} K={} C={} ALPHA={} AREA={} LENGTH={}{})",
                    model_name, ms, a, k, c, alpha, area, length, turns
                ),
            );
        }

        model_name
    }

    /// Get voltage-controlled switch model name and add to models
    pub(super) fn get_switch_model(
        &mut self,
        component: &Component,
        explicit_model: Option<&str>,
    ) -> String {
        if let Some(model_name) = explicit_model.map(str::trim).filter(|s| !s.is_empty()) {
            // Explicit model selected by user: trust it and do NOT inject a generic
            // .MODEL card that could silently override a library model.
            return model_name.to_string();
        }

        let model_name = format!("sw_{}", component.name);

        // Add default model if not already present
        if !self.models.contains_key(&model_name) {
            let params = rspice_design::parameters::parse_params_string(&component.params);
            let vt = Self::get_param_owned(&params, "vt", "", "0");
            let vh = Self::get_param_owned(&params, "vh", "", "0");
            let ron = Self::get_param_owned(&params, "ron", "", "1");
            let roff = Self::get_param_owned(&params, "roff", "", "1e12");
            let smooth = optional_model_param(&params, "smooth", "SMOOTH");
            self.models.insert(
                model_name.clone(),
                format!(
                    ".MODEL {} SW (VT={} VH={} RON={} ROFF={}{})",
                    model_name, vt, vh, ron, roff, smooth
                ),
            );
        }

        model_name
    }

    //-------------------------------------------------------------------------
    // Phase 5: Model Generation
    //-------------------------------------------------------------------------

    /// Generate model statements
    pub(super) fn generate_models(&mut self) {
        if !self.models.is_empty() {
            self.lines.push(String::new());
            self.lines.push("* Models".to_string());
            for model_line in self.models.values() {
                self.lines.push(model_line.clone());
            }
        }
    }
}

/// The engine's line a lossy transmission line runs as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LossyLineCard {
    Ltra,
    Txl,
}

/// The line that solves per-length `r`, `l`, `g` and `c`: LTRA for the lines
/// it solves (R, L and C with no shunt conductance, or L and C alone; R and C
/// alone; R and G alone), TXL for a line that needs G together with L and C.
/// No simulator asks this of the part: PSpice's T takes RLGC, and LTspice's
/// and QSPICE's O element is LTRA. A value written as an expression counts as
/// set, since only the run evaluates it. `Err` says why neither solves the
/// line.
pub(super) fn lossy_line_card(r: &str, l: &str, g: &str, c: &str) -> Result<LossyLineCard, String> {
    let set = |text: &str| rspice_vocabulary::quantity::parse_engineering_value(text) != Ok(0.0);
    match (set(r), set(l), set(g), set(c)) {
        (_, true, false, true) | (true, false, false, true) | (true, false, true, false) => {
            Ok(LossyLineCard::Ltra)
        }
        (_, true, true, true) => Ok(LossyLineCard::Txl),
        (r, l, g, c) => {
            let named = [(r, "R"), (l, "L"), (g, "G"), (c, "C")]
                .into_iter()
                .filter_map(|(set, name)| set.then_some(name))
                .collect::<Vec<_>>();
            let sets = match named.as_slice() {
                [] => "sets none of R, L, G and C".to_owned(),
                [one] => format!("sets {one} alone"),
                [first @ .., last] => format!("sets {} and {last} alone", first.join(", ")),
            };
            Err(format!(
                "{sets}, a line neither LTRA nor TXL solves. LTRA solves R, L and C with G = 0, \
                 L and C alone, R and C alone, or R and G alone; TXL solves G with L and C."
            ))
        }
    }
}
