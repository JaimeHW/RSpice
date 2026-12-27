//! Source-ordered solver options and supported control-session settings.

use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlSettings {
    /// `set noinit` suppresses the automatic initial operating-point listing.
    /// It does not select UIC or change the transient's electrical startup.
    pub suppress_initial_listing: bool,
    /// Requested upper bound from `set num_threads`. Available parallelism
    /// and the caller's resource ceiling may reduce the actual worker count.
    pub maximum_parallel_workers: Option<usize>,
    /// `set digital_delay_type`, which the gates read when an analysis starts
    /// (xspice/icm/dlmain.c:582). `Some(None)` after `unset`, which drops the
    /// deck's own value too.
    pub digital_delay_type: Option<Option<i64>>,
    /// `set xtrtol`: the TRTOL of an analysis of a circuit that places an `A`
    /// device, where TRTOL is above 1 (spicelib/analysis/cktdojob.c:81).
    pub device_trtol: Option<i64>,
}

/// Overlay only the subset supported by the runtime grammar. Authored options
/// outside this command retain their parameter-dependent source bindings.
pub(in crate::engine) fn apply_runtime_options(
    target: &mut crate::netlist::SimulationOptions,
    overrides: &crate::netlist::SimulationOptions,
) {
    macro_rules! apply {
        ($($field:ident),+ $(,)?) => { $(
            if overrides.$field.is_some() {
                target.$field = overrides.$field;
            }
        )+ };
    }
    apply!(
        reltol,
        abstol,
        vntol,
        gmin,
        chgtol,
        eventfluxtol,
        trtol,
        xmu,
        itl1,
        itl2,
        itl4,
        temp,
        tnom,
        auto_bridge,
        auto_bridge_show_generated,
        auto_bridge_family
    );
    if !overrides.auto_bridge_templates.is_empty() {
        target.auto_bridge_templates = overrides.auto_bridge_templates.clone();
    }
    if !overrides.auto_bridge_param_names.is_empty() {
        target.auto_bridge_param_names = overrides.auto_bridge_param_names.clone();
    }
    if overrides.method.is_some() {
        target.method = overrides.method.clone();
    }
}

impl ControlCircuit {
    pub(super) fn apply_options(
        &mut self,
        engine: &Engine,
        command: &ControlCommand,
        variables: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<(), ControlExecutionError> {
        if command.arguments.trim().is_empty() {
            return Err(command_error(command.line, "option requires at least one setting").into());
        }
        let candidate = crate::netlist::control_options(
            &command.arguments,
            command.line,
            variables,
            &self.runtime_options,
            abort,
        )
        .map_err(|error| match error {
            crate::netlist::ParseWithAbortError::Aborted => {
                simulation_error(command.line, SimulationError::Aborted)
            }
            crate::netlist::ParseWithAbortError::Parse(
                crate::netlist::ParseError::ResourceLimit(error),
            ) => simulation_error(command.line, error.into()),
            crate::netlist::ParseWithAbortError::Parse(error) => {
                ControlError::new(command.line, ControlErrorKind::Syntax, error.to_string()).into()
            }
        })?;
        let resolved = engine.resolved_for_netlist(&self.netlist);
        let configured = crate::resolve_simulation_config(
            resolved.config(),
            Some(&candidate),
            &crate::SimulationConfigOverrides::default(),
        );
        configured
            .validate()
            .map_err(|source| ControlExecutionError::Configuration {
                line: command.line,
                source,
            })?;
        // A source or .param can already have evaluated TEMPER, VT or
        // TNOM. Re-read their dependents at the same statistical coordinate
        // before publishing either the new circuit or the runtime options.
        let mut temperatures = Vec::new();
        if let Some(temp) = candidate.temp
            && self.runtime_options.temp != Some(temp)
        {
            temperatures.push(("TEMP".to_owned(), temp));
        }
        if let Some(tnom) = candidate.tnom
            && self.runtime_options.tnom != Some(tnom)
            && self.authored.params.is_temperature_default("TNOM")
        {
            temperatures.push(("TNOM".to_owned(), tnom));
        }
        if !temperatures.is_empty() {
            let (mut updated, _) = Engine::create_perturbed_netlist_multi_with_limits_and_abort(
                &self.netlist,
                &temperatures,
                configured.resource_limits,
                abort,
            )
            .map_err(|error| simulation_error(command.line, error))?;
            if let Some(temp) = candidate.temp {
                super::super::step::apply_temperature_scalars(&mut updated, temp);
            }
            self.netlist = updated;
        }
        apply_runtime_options(&mut self.netlist.options, &candidate);
        self.runtime_options = candidate;
        self.netlist
            .retain_control_options(self.runtime_options.clone());
        Ok(())
    }

    pub(super) fn apply_set(
        &mut self,
        engine: &Engine,
        command: &ControlCommand,
        variables: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<(), ControlExecutionError> {
        use crate::engine::control::shell::{SetValue, number_prefix};
        use crate::netlist::control_command::preload::{set_assignments, simulator_option};
        let assignments = set_assignments(&command.name, &command.arguments, command.line)?;
        if command.arguments.trim().is_empty() {
            return Err(command_error(command.line, "set requires a variable").into());
        }
        // The variables ngspice reads as a number (cp_getvar, CP_NUM).
        let number = |value: &SetValue| match value {
            SetValue::Word(value) => number_prefix(&value.text).unwrap_or(Value::NAN),
            SetValue::Flag | SetValue::List(_) => Value::NAN,
        };
        // Validate every assignment before applying any, so a refused
        // variable leaves the session's settings as they were.
        let mut settings = self.settings.clone();
        let mut shell = self.shell.clone();
        let mut plot = None;
        let mut options = Vec::new();
        for assignment in &assignments {
            let name = assignment.name.to_ascii_lowercase();
            shell.insert(
                name.clone(),
                crate::engine::control::shell::ShellValue::assigned(&assignment.value),
            );
            if name == "curplot" {
                // frontend/options.c:377 cp_usrset: `plot_setcur`, as
                // `setplot` does.
                let SetValue::Word(value) = &assignment.value else {
                    return Err(command_error(command.line, "curplot requires a plot name").into());
                };
                plot = Some(value.text.clone());
            } else if name == "plots" {
                return Err(command_error(command.line, "plots is a read-only variable").into());
            } else if name == "noinit" || name == "noacct" {
                // ngspice frontend/options.c sets ft_noinitprint (noinit) or
                // ft_noacctprint (noacct). Both suppress the initial transient
                // listing (spicelib/analysis/dctran.c:251); noacct also drops
                // the batch accounting summary (frontend/dotcards.c:401), which
                // this host never prints. Neither changes the circuit, charge
                // state, or .TRAN UIC flag.
                settings.suppress_initial_listing = true;
            } else if name == "num_threads" {
                let SetValue::Word(value) = &assignment.value else {
                    return Err(command_error(
                        command.line,
                        "num_threads requires a positive representable integer",
                    )
                    .into());
                };
                let count = scalar(&value.text, variables, command.line, abort)?;
                if count < 1.0 || count.fract() != 0.0 || count >= usize::MAX as Value {
                    return Err(command_error(
                        command.line,
                        "num_threads requires a positive representable integer",
                    )
                    .into());
                }
                settings.maximum_parallel_workers = Some(count as usize);
            } else if name == "digital_delay_type" {
                let value = number(&assignment.value);
                if ![0.0, 1.0, 2.0, 3.0].contains(&value) {
                    return Err(command_error(
                        command.line,
                        "digital_delay_type requires an integer from 0 through 3",
                    )
                    .into());
                }
                settings.digital_delay_type = Some(Some(value as i64));
            } else if name == "xtrtol" {
                let value = number(&assignment.value);
                // ngspice reads the variable as an integer.
                if !(1.0..i64::MAX as Value).contains(&value) {
                    return Err(command_error(
                        command.line,
                        "xtrtol requires a number of 1 or more",
                    )
                    .into());
                }
                settings.device_trtol = Some(value as i64);
            } else if simulator_option(&name) {
                // frontend/options.c:453 cp_usrset hands the circuit a
                // simulator option (if_option), as `option` does.
                options.push(match &assignment.value {
                    SetValue::Word(value) => format!("{name}={}", value.text),
                    SetValue::Flag => name.clone(),
                    SetValue::List(_) => {
                        return Err(command_error(
                            command.line,
                            format!("simulator option '{}' takes one value", assignment.name),
                        )
                        .into());
                    }
                });
            }
            // Any other name is a shell variable, which the session keeps;
            // it steers nothing here, as interactive, plotting and hardcopy
            // variables steer nothing in a batch run. The plot labels
            // (curplotname, curplottitle, curplotdate) label nothing a batch
            // run prints.
        }
        if !options.is_empty() {
            let options = ControlCommand {
                arguments: options.join(" "),
                ..command.clone()
            };
            self.apply_options(engine, &options, variables, abort)?;
        }
        if let Some(plot) = plot {
            self.set_plot(&plot, command.line)?;
        }
        self.settings = settings;
        self.shell = shell;
        Ok(())
    }

    /// `unset`: the variables this host keeps return to their defaults.
    pub(super) fn apply_unset(&mut self, command: &ControlCommand) -> Result<(), ControlError> {
        let words = crate::engine::control::shell::words(&command.arguments);
        if words.is_empty() {
            return Err(command_error(command.line, "unset requires a variable"));
        }
        for word in words {
            self.shell.remove(&word.text.to_ascii_lowercase());
            match word.text.to_ascii_lowercase().as_str() {
                "noinit" | "noacct" => self.settings.suppress_initial_listing = false,
                "num_threads" => self.settings.maximum_parallel_workers = None,
                "digital_delay_type" => self.settings.digital_delay_type = Some(None),
                "xtrtol" => self.settings.device_trtol = None,
                _ => {}
            }
        }
        Ok(())
    }
}
