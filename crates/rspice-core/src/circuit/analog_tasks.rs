//! Accepted analog task delivery across every Verilog-A instance route.

use super::CircuitData;
use rspice_veriloga_runtime::{AnalogTaskEvent, AnalogTaskKind};

impl CircuitData {
    /// Give every Verilog-A instance what its value-returning system
    /// functions read from the run: its plusargs, its random seed and its
    /// files, which a digital design in the circuit shares.
    #[cfg(feature = "veriloga")]
    pub(crate) fn configure_analog_hdl(
        &mut self,
        config: &crate::config::HdlRunConfig,
        run: &crate::config::HdlRunFiles,
    ) -> Result<(), String> {
        use crate::xspice::verilog::effects::{analog, files::HdlFileOptions};
        let files = self
            .scheduler
            .mixed_digital_coordinator
            .as_ref()
            .map_or_else(
                || HdlFileOptions::for_run(config, run),
                |coordinator| coordinator.hdl_file_options().clone(),
            );
        for device in self.veriloga_devices.iter_mut() {
            analog::configure_device(device, config, &files)?;
        }
        for host in &mut self.mixed_signal_hosts {
            host.configure_analog_hdl(config, &files)?;
        }
        Ok(())
    }

    /// The warnings every instance's file table raised at accepted points,
    /// with the instance's and its model's names, to report once.
    #[cfg(feature = "veriloga")]
    pub(crate) fn take_analog_file_warnings(&mut self) -> Vec<(String, String, String)> {
        let mut warnings = Vec::new();
        for device in self.veriloga_devices.iter_mut() {
            if device.has_analog_files() {
                let (instance, model) = (device.name.to_string(), device.model_name().to_owned());
                for text in device.take_analog_file_warnings() {
                    warnings.push((instance.clone(), model.clone(), text));
                }
            }
        }
        // Asked at every accepted point, so an instance's names are spelled
        // only once it has a warning to carry them.
        for host in &mut self.mixed_signal_hosts {
            let texts = host.take_analog_file_warnings();
            if texts.is_empty() {
                continue;
            }
            let (instance, model) = (
                host.analog_device().name.to_string(),
                host.analog_device().model_name().to_owned(),
            );
            for text in texts {
                warnings.push((instance.clone(), model.clone(), text));
            }
        }
        warnings
    }

    /// Held digital state has no trial to commit at a frequency point. Only
    /// the analog halves that produced a task journal need acceptance here.
    pub(crate) fn accept_frequency_candidate(&mut self) -> Result<(), String> {
        #[cfg(feature = "veriloga")]
        for host in &self.mixed_signal_hosts {
            let device = host.analog_device();
            if device.has_point_analog_tasks() {
                host.validate_analog_task_delivery()
                    .map_err(|e| e.to_string())?;
                device.validate_advance_state().map_err(|error| {
                    format!(
                        "mixed Verilog-AMS instance '{}' frequency acceptance failed: {error}",
                        host.instance_name()
                    )
                })?;
            }
        }
        self.accept_veriloga_analysis_point()?;
        #[cfg(feature = "veriloga")]
        for host in &mut self.mixed_signal_hosts {
            if host.analog_device().has_point_analog_tasks() {
                host.analog_device_mut().apply_validated_advance_state();
            }
        }
        Ok(())
    }

    /// Point-level host effects require publication in sweep order.
    pub(crate) fn has_point_analog_tasks(&self) -> bool {
        #[cfg(feature = "veriloga")]
        if self
            .veriloga_devices
            .iter_waiting()
            .chain(
                self.mixed_signal_hosts
                    .iter()
                    .map(|host| host.analog_device()),
            )
            .any(|device| device.has_point_analog_tasks())
        {
            return true;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if self.generated_veriloga_devices.has_point_analog_tasks() {
            return true;
        }
        false
    }

    /// Refresh only the primal model bodies at the solved bias. Derivative
    /// and noise probes never own these candidate task journals.
    pub(crate) fn evaluate_frequency_analog_candidate(
        &mut self,
        matrix: &mut crate::solver::StaticMatrix,
        solution: &[f64],
        analysis: u8,
    ) -> Result<(), String> {
        #[cfg(feature = "veriloga")]
        for device in self.veriloga_devices.iter_mut().chain(
            self.mixed_signal_hosts
                .iter_mut()
                .filter(|host| host.analog_device().has_point_analog_tasks())
                .map(|host| host.analog_device_mut()),
        ) {
            device
                .try_update_all_voltages(solution)
                .and_then(|()| {
                    device.try_evaluate_with_mode(
                        rspice_veriloga::vm::VerilogAEvaluationMode::SmallSignal,
                    )
                })
                .map_err(|error| {
                    format!(
                        "Verilog-A device '{}' frequency candidate failed: {error}",
                        device.name
                    )
                })?;
        }
        #[cfg(feature = "veriloga-builtins-base")]
        {
            use crate::device::veriloga_builtins::{
                GeneratedAnalysisKind, GeneratedEvaluationMode, GeneratedEvaluationRequest,
            };
            let analysis = match analysis {
                1 => GeneratedAnalysisKind::Ac,
                3 => GeneratedAnalysisKind::Noise,
                _ => return Err("frequency candidate requires AC or noise analysis".into()),
            };
            let num_nodes = self.num_nodes;
            let simparams = self.generated_simulation_parameters;
            matrix.with_probe_values(|probe, rhs| {
                self.generated_veriloga_devices
                    .stamp_all_with_task_recording(
                        probe,
                        rhs,
                        solution,
                        num_nodes,
                        GeneratedEvaluationRequest {
                            analysis,
                            simparams,
                            evaluation_mode: GeneratedEvaluationMode::SmallSignal,
                        },
                        true,
                    )
                    .map_err(|error| error.to_string())
            })?;
        }
        let _ = (matrix, solution, analysis);
        Ok(())
    }

    /// Inspect a solved non-mixed candidate before advancing model history.
    /// Mixed transient candidates belong to the host's committable trial and
    /// must not be inferred from its last rejected numerical probe.
    pub(crate) fn first_nonmixed_candidate_analog_task(
        &self,
        kind: AnalogTaskKind,
    ) -> Result<Option<AnalogTaskEvent<'_>>, String> {
        #[cfg(feature = "veriloga")]
        for device in self.veriloga_devices.iter_waiting() {
            if let Some(event) = device
                .first_candidate_analog_task(kind)
                .map_err(|error| error.to_string())?
            {
                return Ok(Some(event));
            }
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if let Some(event) = self
            .generated_veriloga_devices
            .first_candidate_analog_task(kind)?
        {
            return Ok(Some(event));
        }
        let _ = kind;
        Ok(None)
    }

    /// Inspect a solved equilibrium candidate: every non-mixed model as
    /// [`Self::first_nonmixed_candidate_analog_task`] does, then every mixed
    /// module's analog half. At an equilibrium point the module's trial has
    /// been settled and kept as the held equilibrium, so its analog half holds
    /// the candidate of that kept settle rather than of a rolled-back probe.
    pub(crate) fn first_equilibrium_candidate_analog_task(
        &self,
        kind: AnalogTaskKind,
    ) -> Result<Option<AnalogTaskEvent<'_>>, String> {
        if let Some(event) = self.first_nonmixed_candidate_analog_task(kind)? {
            return Ok(Some(event));
        }
        #[cfg(feature = "veriloga")]
        for host in &self.mixed_signal_hosts {
            if let Some(event) = host
                .analog_device()
                .first_candidate_analog_task(kind)
                .map_err(|error| error.to_string())?
            {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }

    /// Validate all runtime and generated candidates before a control request
    /// replaces their equations with a final-step evaluation.
    pub(crate) fn validate_nonmixed_model_acceptance(&self) -> Result<(), String> {
        #[cfg(feature = "veriloga")]
        self.veriloga_devices.validate_timestep_acceptance()?;
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .validate_state_acceptance()?;
        Ok(())
    }

    /// Deliver accepted analog calls exactly once, in runtime, generated, then
    /// mixed-signal instance order and each instance's source execution order.
    /// Rejected candidates are never delivered, except their `$debug` and
    /// `$fdebug` calls, which the next accepted point delivers first.
    ///
    /// Mixed-signal trials must be closed before delivery, because a later
    /// rollback must not restore output already delivered to the host. Every
    /// host is checked before the first call is consumed. The visitor is
    /// synchronous and receives borrowed names plus an owned argument snapshot.
    pub fn visit_accepted_analog_tasks(
        &mut self,
        consume: &mut dyn FnMut(AnalogTaskEvent<'_>),
    ) -> Result<(), String> {
        #[cfg(feature = "veriloga")]
        for host in &self.mixed_signal_hosts {
            host.validate_analog_task_delivery()
                .map_err(|error| error.to_string())?;
        }
        #[cfg(feature = "veriloga")]
        for device in self.veriloga_devices.iter_waiting_mut() {
            device.visit_accepted_analog_tasks(consume);
        }
        #[cfg(feature = "veriloga-builtins-base")]
        self.generated_veriloga_devices
            .visit_accepted_analog_tasks(consume);
        #[cfg(feature = "veriloga")]
        for host in &mut self.mixed_signal_hosts {
            host.visit_accepted_analog_tasks(consume)
                .map_err(|error| error.to_string())?;
        }
        let _ = consume;
        Ok(())
    }
}

#[cfg(all(test, feature = "veriloga"))]
mod tests {
    use super::*;
    use crate::xspice::event_scheduler::SchedulerLimits;
    use crate::xspice::verilog::MixedSignalHost;
    use rspice_veriloga::vm::IntegrationCoefficients;
    use rspice_veriloga::{
        CompiledModel, CompilerOptions, VerilogACompiler, device::VerilogADevice,
    };
    use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskKind};

    fn calls(circuit: &mut CircuitData) -> Vec<(String, String, u32, f64, i64)> {
        let mut calls = Vec::new();
        circuit
            .visit_accepted_analog_tasks(&mut |event| {
                assert_eq!(event.call.kind, AnalogTaskKind::Finish);
                let [AnalogTaskArgument::Integer(level)] = event.call.arguments.as_ref() else {
                    panic!("finish argument snapshot is missing");
                };
                calls.push((
                    event.instance.into(),
                    event.model.into(),
                    event.call.site,
                    event.call.time,
                    *level,
                ));
            })
            .unwrap();
        calls
    }

    #[test]
    fn delivery_preserves_identity_order_and_acceptance_across_runtime_and_mixed_hosts() {
        // Other analog statements share the site's number space. Match the
        // authored calls by source position, including the two on one line.
        fn finish_sites(model: &CompiledModel) -> [u32; 3] {
            let mut sites = model.analog_task_origins.iter().collect::<Vec<_>>();
            sites.sort_by_key(|origin| model.analog_task(origin.site).unwrap().span.start);
            let [initial, first, second] = sites.as_slice() else {
                panic!("expected three distinct finish sites");
            };
            assert_eq!([initial.line, first.line, second.line], [3, 5, 5]);
            assert_ne!(first.site, second.site);
            [initial.site, first.site, second.site]
        }

        let source = r#"module task_source(p,n);
inout p,n; electrical p,n;
analog initial $finish(0);
analog begin
  if (V(p,n)>0) begin $finish(1); $finish(2); end
  I(p,n)<+V(p,n);
end
endmodule"#;
        let compiler = VerilogACompiler::default();
        let runtime = compiler.compile_runtime(source, None).unwrap();
        let [runtime_initial, _, _] = finish_sites(&runtime.model);
        let device = VerilogADevice::try_new_with_canonical_ir(
            "xruntime",
            runtime.model,
            &runtime.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        let mut circuit = CircuitData::new();
        circuit.get_or_create_node("p");
        circuit.add_veriloga_device(device);
        circuit.begin_veriloga_analysis(0).unwrap();

        let mixed_source = source
            .replace("module task_source", "module mixed_tasks")
            .replace(
                "analog initial",
                "reg started; initial started=1; analog initial",
            );
        let mixed = VerilogACompiler::new(CompilerOptions {
            enable_ams: true,
            ..CompilerOptions::default()
        })
        .compile_runtime(&mixed_source, None)
        .unwrap();
        let [mixed_initial, first, second] = finish_sites(&mixed.model);
        let mut host = MixedSignalHost::compile(
            &mixed_source,
            None,
            "xmixed",
            &[1, 0],
            SchedulerLimits::default(),
        )
        .unwrap();
        let mut initial_calls = Vec::new();
        host.visit_accepted_analog_tasks(&mut |event| initial_calls.push(event.call))
            .unwrap();
        assert_eq!(initial_calls.len(), 1);
        assert_eq!(initial_calls[0].kind, AnalogTaskKind::Finish);
        assert_eq!(initial_calls[0].site, mixed_initial);
        // This transport-level test deliberately resumes after consuming the
        // initial call. The engine instead returns a normal finish outcome.
        host.start_digital_execution().unwrap();
        circuit.add_mixed_signal_host(host).unwrap();
        circuit.mixed_signal_hosts[0]
            .begin_trial(0.0, 0.0, IntegrationCoefficients::inactive(), true, false)
            .unwrap();
        let mut delivered = false;
        assert!(
            circuit
                .visit_accepted_analog_tasks(&mut |_| delivered = true)
                .is_err()
        );
        assert!(
            !delivered,
            "one active mixed trial must prevent partial circuit delivery"
        );
        circuit.mixed_signal_hosts[0].reject_trial().unwrap();
        assert_eq!(
            calls(&mut circuit),
            vec![(
                "xruntime".into(),
                "task_source".into(),
                runtime_initial,
                0.0,
                0
            )]
        );
        assert!(calls(&mut circuit).is_empty());

        circuit
            .veriloga_devices
            .get_mut(0)
            .unwrap()
            .try_stamp(&[1.0], |_, _, _| {}, |_, _| {})
            .unwrap();
        assert!(
            calls(&mut circuit).is_empty(),
            "Newton candidates are not accepted calls"
        );
        let host = &mut circuit.mixed_signal_hosts[0];
        host.begin_trial(
            1e-9,
            1e-9,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .unwrap();
        host.stamp(&[1.0], |_, _, _| {}, |_, _| {}).unwrap();
        assert!(!host.settle_analog_bridges(&[1.0]).unwrap());
        host.accept_trial().unwrap();
        assert_eq!(
            calls(&mut circuit),
            vec![
                ("xmixed".into(), "mixed_tasks".into(), first, 1e-9, 1),
                ("xmixed".into(), "mixed_tasks".into(), second, 1e-9, 2),
            ]
        );
        let device = circuit.veriloga_devices.get_mut(0).unwrap();
        device.try_stamp(&[0.0], |_, _, _| {}, |_, _| {}).unwrap();
        device.try_advance_state().unwrap();
        assert!(
            calls(&mut circuit).is_empty(),
            "the replacement candidate must discard earlier calls"
        );
        let host = &mut circuit.mixed_signal_hosts[0];
        host.begin_trial(
            2e-9,
            1e-9,
            IntegrationCoefficients::inactive(),
            false,
            false,
        )
        .unwrap();
        host.stamp(&[1.0], |_, _, _| {}, |_, _| {}).unwrap();
        host.reject_trial().unwrap();
        assert!(
            calls(&mut circuit).is_empty(),
            "a rejected trial must not publish calls"
        );
    }
}
