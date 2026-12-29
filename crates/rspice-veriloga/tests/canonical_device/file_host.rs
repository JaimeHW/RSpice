use std::sync::{Arc, Mutex};

// Sharing the observer across rollback clones makes even a single speculative
// create, truncate, write or close observable to the test.
#[derive(Clone, Debug, Default)]
struct Files {
    log: Arc<Mutex<Vec<std::string::String>>>,
    accepted: u32,
    no_checkpoint: bool,
    opens: Vec<std::string::String>,
}

impl AnalogFileTable for Files {
    fn clone_table(&self) -> Box<dyn AnalogFileTable> {
        Box::new(self.clone())
    }
    fn begin_evaluation(&mut self) {
        self.opens.clear();
    }
    fn reset_analysis(&mut self) {
        self.begin_evaluation();
    }
    fn accept(&mut self) {
        self.accepted += self.opens.len() as u32;
        self.log.lock().unwrap().append(&mut self.opens);
    }
    fn open(&mut self, name: &str, mode: Option<&str>) -> AnalogFileOpen {
        self.opens.push(format!("{} {name}", mode.unwrap_or("mcd")));
        AnalogFileOpen::Opened(0x8000_0002 + self.accepted + self.opens.len() as u32)
    }
    fn scan(&mut self, _: &str, _: u32, _: &str, _: &[AnalogValueType]) -> AnalogScan {
        unreachable!()
    }
    fn scan_text(&mut self, _: &str, _: &str, _: &str, _: &[AnalogValueType]) -> AnalogScan {
        unreachable!()
    }
    fn read_line(&mut self, _: u32) -> std::string::String {
        unreachable!()
    }
    fn end_of_file(&mut self, _: u32) -> i32 {
        unreachable!()
    }
    fn tell(&mut self, _: u32) -> i32 {
        unreachable!()
    }
    fn seek(&mut self, _: u32, _: i32, _: i32) -> i32 {
        unreachable!()
    }
    fn last_error(&mut self, _: u32) -> (i32, std::string::String) {
        unreachable!()
    }
    fn queued(&mut self, _: AnalogTaskKind, _: u32) {}
    fn skip(&mut self, _: AnalogTaskKind) {}
    fn deliver_debug(&mut self, _: u32, _: &str) -> Vec<AnalogFileWrite> {
        unreachable!()
    }
    fn flush(&mut self, _: u32) -> Vec<AnalogFileWrite> {
        unreachable!()
    }
    fn deliver(&mut self, fd: u32, text: Option<&str>) -> Vec<AnalogFileWrite> {
        assert!((0x8000_0003..=0x8000_0002 + self.accepted).contains(&fd));
        self.log
            .lock()
            .unwrap()
            .push(format!("{fd:x} {}", text.unwrap_or("closed")));
        Vec::new()
    }
    fn take_warnings(&mut self) -> Vec<std::string::String> {
        Vec::new()
    }
    fn checkpoint(&self) -> Result<std::string::String, std::string::String> {
        if self.no_checkpoint {
            return Err("host cannot reopen the live file".into());
        }
        Ok(format!("μ/🦀:{}", self.accepted))
    }
    fn restore(&mut self, image: &str) -> Result<(), std::string::String> {
        self.accepted = image
            .strip_prefix("μ/🦀:")
            .ok_or("invalid host image")?
            .parse()
            .map_err(|_| "invalid file image")?;
        self.reset_analysis();
        Ok(())
    }
}

fn write_file(event: AnalogTaskEvent<'_>) {
    if !event.call.kind.writes_file() {
        return;
    }
    let [Integer(descriptor), args @ ..] = &*event.call.arguments else {
        panic!("bad descriptor")
    };
    let text = match args {
        [String(text)] => Some(text.as_str()),
        [] if event.call.kind == FileClose => None,
        _ => panic!("bad file task"),
    };
    assert!(
        event
            .files
            .unwrap()
            .deliver(*descriptor as u32, text)
            .is_empty()
    );
}

fn files() {
    let mut i = file_io::Instance::new(&[1]);
    trial(0., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    let before = i.capture_rollback_state();
    let error = trial(1., true, |ctx, s| i.stamp(ctx, s)).unwrap_err();
    assert!(error.to_string().contains("AnalogFileTable"), "{error}");
    assert!(i.validate_advance_state().is_err());
    i.restore_rollback_state(&before);
    let files = Files::default();
    let log = files.log.clone();
    i.set_analog_files(Box::new(files)).unwrap();
    let start = i.capture_rollback_state();
    trial(1., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    assert!(log.lock().unwrap().is_empty());
    i.restore_rollback_state(&start);
    trial(1., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    trial(3., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    trial(1., false, |ctx, s| i.stamp(ctx, s)).unwrap();
    assert!(log.lock().unwrap().is_empty());
    i.validate_advance_state().unwrap();
    i.apply_validated_advance_state();
    assert_eq!(*log.lock().unwrap(), ["w trace", "a trace"]);
    assert_eq!(
        i.dispatch_accepted_analog_tasks("u", "m", None),
        Err(AnalogEffectError::MissingTaskHost)
    );
    let status = i
        .dispatch_accepted_analog_tasks("u", "m", Some(&mut write_file))
        .unwrap();
    assert_eq!(status.batch_exit_code(), 3);
    assert_eq!(status.termination.unwrap().kind, Fatal);
    assert_eq!(
        i.dispatch_accepted_analog_tasks("u", "m", None).unwrap(),
        GeneratedTaskStatus::default()
    );
    assert_eq!(
        *log.lock().unwrap(),
        [
            "w trace",
            "a trace",
            "80000003 first",
            "80000004 second",
            "80000004 closed"
        ]
    );
    i.validate_checkpoint_ready().unwrap();
    file_continuation();
}

fn file_continuation() {
    let ctx = GeneratedEvalContext::with_analysis(&[0.], 300.15, 1, GeneratedAnalysisKind::Tran);
    let host = Files::default();
    let log = host.log.clone();
    let mut device = file_startup::Instance::new(&[1]);
    device.set_analog_files(Box::new(host.clone())).unwrap();
    device.initialize_analysis(&ctx);
    assert_eq!(*log.lock().unwrap(), ["w startup"]);
    assert!(device.try_capture_persistent_state().is_err());
    assert_eq!(
        device
            .dispatch_accepted_analog_tasks("u", "m", Some(&mut write_file))
            .unwrap(),
        GeneratedTaskStatus::default()
    );
    let state = device.try_capture_persistent_state().unwrap();
    let mut resumed = file_startup::Instance::new(&[1]);
    assert!(
        resumed
            .restore_analysis_continuation_state(&state, &ctx)
            .unwrap_err()
            .contains("AnalogFileTable")
    );
    resumed.set_analog_files(Box::new(host.clone())).unwrap();
    let mut stale = state.clone();
    *stale.event_variables.last_mut().unwrap() = 9.;
    assert!(
        resumed
            .restore_analysis_continuation_state(&stale, &ctx)
            .unwrap_err()
            .contains("version")
    );
    let mut invalid = state.clone();
    let len = invalid.event_variables.len();
    invalid.event_variables[len - 2] = 1e15;
    assert!(
        resumed
            .restore_analysis_continuation_state(&invalid, &ctx)
            .is_err()
    );
    resumed
        .restore_analysis_continuation_state(&state, &ctx)
        .unwrap();
    resumed.initialize_analysis(&ctx);
    trial(1., true, |ctx, s| resumed.stamp(ctx, s)).unwrap();
    resumed.validate_advance_state().unwrap();
    resumed.apply_validated_advance_state();
    assert_eq!(
        resumed
            .dispatch_accepted_analog_tasks("u", "m", Some(&mut write_file))
            .unwrap(),
        GeneratedTaskStatus::default()
    );
    assert_eq!(
        *log.lock().unwrap(),
        ["w startup", "80000003 initial", "80000003 point"]
    );
    let mut blocked = file_startup::Instance::new(&[1]);
    blocked
        .set_analog_files(Box::new(Files {
            no_checkpoint: true,
            ..host
        }))
        .unwrap();
    blocked
        .restore_analysis_continuation_state(&state, &ctx)
        .unwrap();
    assert!(
        blocked
            .try_capture_persistent_state()
            .unwrap_err()
            .contains("cannot reopen")
    );
    assert!(
        resumed
            .restore_analysis_continuation_state(&blocked.capture_persistent_state(), &ctx)
            .unwrap_err()
            .contains("cannot reopen")
    );
    check_file_only();
    check_files_inside();
    check_monitor();
}

fn check_files_inside() {
    let files = Files::default();
    let log = files.log.clone();
    let mut i = file_inside::Instance::try_new_named_with_simulation_parameters(
        "x1",
        &[1],
        &[],
        &GeneratedSimulationParameters::default(),
    )
    .unwrap();
    i.set_analog_files(Box::new(files)).unwrap();
    trial(1., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    i.validate_advance_state().unwrap();
    i.apply_validated_advance_state();
    assert_eq!(
        *log.lock().unwrap(),
        ["w outer", "w left", "a x1.a", "w right", "a x1.b"]
    );
    let mut callers = Vec::new();
    i.dispatch_accepted_analog_tasks("x1", "dut", Some(&mut |event| callers.push(event.scope())))
        .unwrap();
    assert_eq!(callers, ["x1.a", "x1.b"]);
}

fn check_file_only() {
    let mut missing = file_only::Instance::new(&[1]);
    let error = trial(1., true, |ctx, s| missing.stamp(ctx, s)).unwrap_err();
    assert!(error.to_string().contains("AnalogFileTable"), "{error}");
    let files = Files::default();
    let log = files.log.clone();
    let mut i = open_only::Instance::new(&[1]);
    i.set_analog_files(Box::new(files)).unwrap();
    i.set_timepoint(
        0.,
        0.,
        GeneratedDdtCoefficients::backward_euler(0.).unwrap(),
    );
    trial(1., true, |ctx, s| i.stamp(ctx, s)).unwrap();
    assert!(log.lock().unwrap().is_empty());
    assert!(i.try_capture_persistent_state().is_err());
    i.validate_advance_state().unwrap();
    i.apply_validated_advance_state();
    assert_eq!(*log.lock().unwrap(), ["mcd same", "mcd same"]);
    let cp = i.try_capture_persistent_state().unwrap();
    let mut j = open_only::Instance::new(&[1]);
    j.set_analog_files(Box::new(Files::default())).unwrap();
    j.restore_persistent_state(&cp).unwrap();
}

fn check_monitor() {
    let host = Files::default();
    let log = host.log.clone();
    let mut i = file_monitor::Instance::new(&[1]);
    i.set_analog_files(Box::new(host)).unwrap();
    let ctx = GeneratedEvalContext::with_analysis(&[0.], 300.15, 1, GeneratedAnalysisKind::Tran);
    i.initialize_analysis(&ctx);
    let mut seen = Vec::new();
    for (step, x) in [0., 1., 1., 2., 3.].into_iter().enumerate() {
        i.set_timepoint(
            step as f64,
            1.,
            GeneratedDdtCoefficients::backward_euler(1.).unwrap(),
        );
        trial(-1., true, |ctx, s| i.stamp(ctx, s)).unwrap();
        trial(x, true, |ctx, s| i.stamp(ctx, s)).unwrap();
        i.validate_advance_state().unwrap();
        i.apply_validated_advance_state();
        let status = i
            .dispatch_accepted_analog_tasks(
                "u",
                "m",
                Some(&mut |event| match event.call.kind {
                    FileMonitor => {
                        let [Integer(fd), String(_), Real(value)] = &*event.call.arguments else {
                            panic!("monitor arguments")
                        };
                        seen.push(*value);
                        event
                            .files
                            .unwrap()
                            .deliver(*fd as u32, Some(&value.to_string()));
                    }
                    FileClose => write_file(event),
                    _ => panic!("unexpected task"),
                }),
            )
            .unwrap();
        assert_eq!(status, GeneratedTaskStatus::default());
    }
    assert_eq!(seen, [0., 1.]);
    assert_eq!(
        *log.lock().unwrap(),
        ["w monitor", "80000003 0", "80000003 1", "80000003 closed"]
    );
}
