//! An electronic load's card: the current source's `I` card with `LOAD=`
//! and the keys its mode reads, its setpoint driven as the Function says.

use super::*;
use rspice_design::parameters::source_value_is_zero_or_blank;
use rspice_design::schematic::electronic_load::{
    FILE, LATCH, LoadFunction, LoadMode, LoadSetting, PWL_DATA, REVERSE,
};

impl NetlistGenerator<'_> {
    /// `I<name> n+ n- <setpoint> [AC m p] LOAD=<mode> [keys]`, with the
    /// parallel resistance and capacitance written beside it as a current
    /// source's are. `None`, with the reason in the errors, when the fields
    /// cannot be written.
    pub(super) fn generate_electronic_load(
        &mut self,
        component: &Component,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        if node_names.len() < 2 {
            self.refuse(
                component,
                format!(
                    "{} '{}' is missing a terminal",
                    component.kind.display_name(),
                    component.name
                ),
            );
            return None;
        }
        let setting = LoadSetting::of(component);
        let refuse = |this: &mut Self, message: String| {
            this.refuse(component, format!("{}: {message}", component.name));
            None
        };
        let mode = match setting.mode() {
            Ok(mode) => mode,
            Err(token) => {
                return refuse(
                    self,
                    format!("'{token}' is not a load's mode. A load takes CC, CR, CP or CV."),
                );
            }
        };
        let function = match setting.function() {
            Ok(function) => function,
            Err(token) => {
                return refuse(
                    self,
                    format!(
                        "'{token}' is not a load's function. A load takes DC, PULSE, PWL or FILE."
                    ),
                );
            }
        };
        let mut findings = Vec::new();
        rspice_design::properties::load_findings(
            &|field| setting.set(field).map(str::to_owned),
            &|field| {
                rspice_vocabulary::quantity::parse_engineering_value(setting.value(field)).ok()
            },
            &mut findings,
        );
        for finding in findings {
            match finding.strength {
                rspice_design::properties::ContractStrength::Refusal => {
                    return refuse(self, finding.message);
                }
                // A turn-on hint speaks to the sheet's reader, not the run.
                _ if finding.field == "von" => {}
                _ => self
                    .warnings
                    .push(format!("{}: {}", component.name, finding.message)),
            }
        }

        let setpoint = match function {
            LoadFunction::Dc => format!("DC {}", setting.value(mode.dc_field())),
            LoadFunction::Pulse => {
                let [initial, pulsed] = mode.pulse_fields();
                let mut arguments = [initial, pulsed, "td", "tr", "tf", "pw"]
                    .map(|field| setting.value(field).to_owned())
                    .to_vec();
                // A blank period fires once, and a count needs a period to
                // count.
                if let Some(period) = setting.set("per") {
                    arguments.push(period.to_owned());
                    arguments.extend(setting.set("np").map(str::to_owned));
                }
                format!("PULSE({})", arguments.join(" "))
            }
            LoadFunction::Pwl => {
                let table = setting.value(PWL_DATA);
                if let Some(problem) = rspice_design::properties::pwl_table::refusal(table) {
                    let mut message = problem.message;
                    if let Some(first) = message.get(..1).map(str::to_lowercase) {
                        message.replace_range(..1, &first);
                    }
                    self.refuse(component, format!("{}: {message}", component.name));
                    return None;
                }
                format!("PWL({table})")
            }
            LoadFunction::PwlFile => {
                if let Some(message) = self.pwl_data_file_defect(component, setting.params()) {
                    self.refuse(component, message);
                    return None;
                }
                let (route, _) = self.source_table_route(component, setting.value(FILE));
                format!("PWL FILE={}", Self::quote_path_for_netlist(route.path()))
            }
        };

        let mut card = format!(
            "{instance_name} {} {} {setpoint}",
            node_names[0], node_names[1]
        );
        let ac = setting
            .set("ac")
            .filter(|ac| !source_value_is_zero_or_blank(ac));
        if ac.is_some() || setting.set("acphase").is_some() {
            card.push_str(&format!(
                " AC {} {}",
                ac.unwrap_or("0"),
                setting.set("acphase").unwrap_or("0")
            ));
        }
        card.push_str(&format!(" LOAD={}", mode.token()));
        if let Some(knee) = mode.knee_field().and_then(|field| setting.set(field)) {
            card.push_str(&format!(" VKNEE={knee}"));
        }
        if mode.turns_on()
            && let Some(turn_on) = setting.set("von")
        {
            card.push_str(&format!(" VON={turn_on}"));
            if setting.value(LATCH) == "0" {
                card.push_str(" LATCH=0");
            }
        }
        if let Some(limit) = mode.limit_field().and_then(|field| setting.set(field)) {
            card.push_str(&format!(" ILIMIT={limit}"));
        }
        if mode == LoadMode::Voltage
            && let Some(slope) = setting.set("rslope")
        {
            card.push_str(&format!(" RSLOPE={slope}"));
        }
        if mode == LoadMode::Current && setting.value(REVERSE).eq_ignore_ascii_case("BLOCK") {
            card.push_str(" REVERSE=BLOCK");
        }

        if setting.set("rp").is_some_and(source_value_is_zero_or_blank) {
            return refuse(
                self,
                "The parallel resistance must be more than zero, or blank.".to_owned(),
            );
        }
        // Written under the names the design authority gives them, which is
        // what the duplicate check judges.
        let parasitics = component.source_parasitics().unwrap_or_default();
        if let Some(parallel) = &parasitics.parallel_resistance {
            self.lines.push(format!(
                "{} {} {} {}",
                parallel.name, node_names[0], node_names[1], parallel.value
            ));
        }
        if let Some(parallel) = &parasitics.parallel_capacitance {
            self.lines.push(format!(
                "{} {} {} {}",
                parallel.name, node_names[0], node_names[1], parallel.value
            ));
        }
        Some(card)
    }
}

#[cfg(test)]
mod tests {
    use crate::netlist_gen::{GenerationError, generate_netlist};
    use rspice_design::schematic::component::Component;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design::schematic::owned::Schematic;
    use rspice_design_model::Point;

    /// The card a load with `params` writes, or the errors it writes instead.
    fn card(params: &str) -> Result<String, Vec<GenerationError>> {
        let mut load = Component::new(1, ComponentType::ElectronicLoad, Point::origin())
            .with_name_value("I1", "");
        load.params = params.to_owned();
        let mut schematic = Schematic::default();
        schematic.document_mut_for_test().components.push(load);
        let generated = generate_netlist(&schematic);
        if !generated.errors.is_empty() {
            return Err(generated.errors);
        }
        Ok(generated
            .netlist
            .lines()
            .find(|line| line.starts_with("I1 "))
            .expect("the load's card")
            .to_owned())
    }

    /// Each function writes its setpoint, each mode only the keys it reads,
    /// and the engine reads every card as written.
    #[test]
    fn a_load_writes_its_setpoint_and_its_modes_keys() {
        for (params, written) in [
            ("", " DC 1 LOAD=CC"),
            (
                "cc=2 reverse=BLOCK vknee=0.2",
                " DC 2 LOAD=CC VKNEE=0.2 REVERSE=BLOCK",
            ),
            (
                "mode=CR function=PULSE von=3 latch=0 per=200u",
                " PULSE(10 5 0 1u 1u 100u 200u) LOAD=CR VON=3 LATCH=0",
            ),
            (
                "mode=CP function=PWL ilimit=8 pwl_data=\"0 0 1m 10\" ac=1",
                " PWL(0 0 1m 10) AC 1 0 LOAD=CP ILIMIT=8",
            ),
            (
                "mode=CV cv=4.8 cvlimit=3 rslope=10m von=2 reverse=BLOCK",
                " DC 4.8 LOAD=CV ILIMIT=3 RSLOPE=10m",
            ),
        ] {
            let card = card(params).unwrap_or_else(|errors| panic!("{params}: {errors:?}"));
            assert!(card.ends_with(written), "{params}: {card}");
            rspice_core::netlist::Netlist::parse(&format!("load\n{card}\n.end\n"))
                .unwrap_or_else(|error| panic!("{card}: {error}"));
        }
    }

    /// A setting the load cannot run with writes no card, and the error
    /// names the load in the sheet's words.
    #[test]
    fn a_refused_setting_writes_no_card_and_names_the_load() {
        let errors = card("mode=CR cr=0").expect_err("no resistance to load with");
        let errors = errors.iter().map(|error| &**error).collect::<Vec<_>>();
        assert_eq!(errors, ["I1: The resistance must be more than zero."]);
    }
}
