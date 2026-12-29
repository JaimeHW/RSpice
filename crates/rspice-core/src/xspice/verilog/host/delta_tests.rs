//! Observe Active waves, side effects and settled values independently.
use super::*;
use crate::config::HdlStream;
use crate::xspice::event_scheduler::OscillationCause;
use rspice_veriloga::canonical_ir::digital_eval::DigitalUpdate;

fn host(source: &str) -> DigitalHost {
    let compiler = rspice_veriloga::VerilogACompiler::default();
    let unit = compiler
        .prepare_testbench_roots(
            &[("tb.sv".into(), format!("`timescale 1ns/1ns\n{source}"))],
            rspice_veriloga::ast::SourceLanguage::Verilog2005,
            None,
        )
        .unwrap();
    let plan = unit.compile(Some("tb")).unwrap().digital;
    DigitalHost::from_plan(
        Arc::new(plan),
        TimeResolution::new(-9).unwrap(),
        SchedulerLimits::default(),
    )
}

#[test]
fn sparse_edges_inspect_only_listeners_on_the_changed_net() {
    // Keep debug elaboration short. Release tests also exercise large banks.
    let sizes: &[usize] = if cfg!(debug_assertions) {
        &[10, 100]
    } else {
        &[10, 100, 1_000, 10_000]
    };
    for &count in sizes {
        let mut h = host(&format!(
            "module tb;
               bit clk, shared, rose, fell;
               bit [5:0] hits;
               always_ff @(posedge clk) hits <= hits + 1;
               always_ff @(posedge shared) rose <= 1;
               always_ff @(negedge shared) fell <= 1;
               for (genvar i=3; i<{count}; i++) begin : idle
                   bit pin, q;
                   always_ff @(posedge pin) q <= ~q;
               end
               initial begin
                   #1;
                   repeat (64) #1 clk = ~clk;
                   #1 shared = 1;
                   #1 shared = 0;
               end
             endmodule"
        ));
        h.start().unwrap();
        assert_eq!(h.waiters.iter().map(Vec::len).sum::<usize>(), count);
        let before = h.single_wakes.unwrap().inspected;
        h.advance_to(1).unwrap();
        assert_eq!(h.single_wakes.unwrap().inspected, before);
        h.advance_to(65).unwrap();
        assert_eq!(h.single_wakes.unwrap().inspected - before, 64);
        assert_eq!(
            h.read(h.signal("hits").unwrap()).unwrap().to_u64(),
            Some(32)
        );
        // Two listeners on the same net take the batch path for both polarities.
        h.advance_to(67).unwrap();
        assert_eq!(h.single_wakes.unwrap().inspected - before, 68);
        for name in ["rose", "fell"] {
            assert_eq!(h.read(h.signal(name).unwrap()).unwrap().to_u64(), Some(1));
        }
    }
}

#[test]
fn single_change_dispatch_keeps_forces_waves_and_event_limits() {
    let mut fast = host(
        "module rx(input wire pin);
             logic [3:0] seen = 0;
             always @(posedge pin) seen <= seen + 1;
             initial begin #3 force pin = 0; #4 release pin; end
         endmodule
         module tb;
             logic clk = 0;
             rx child(.pin(clk));
             initial repeat (5) #2 clk = ~clk;
         endmodule",
    );
    let mut generic = fast.clone();
    generic.single_wakes = None;
    fast.start().unwrap();
    generic.start().unwrap();
    for tick in [2, 3, 4, 6, 7, 8, 10] {
        fast.advance_to(tick).unwrap();
        generic.advance_to(tick).unwrap();
        assert_eq!(
            fast.checkpoint(Default::default()).unwrap(),
            generic.checkpoint(Default::default()).unwrap(),
            "tick {tick}"
        );
        assert_eq!(
            fast.scheduler.slot_delta_cycles(),
            generic.scheduler.slot_delta_cycles()
        );
    }
    assert!(fast.single_wakes.unwrap().dispatched > 0);
    #[cfg(all(
        digital_kernels,
        not(feature = "digital-oracle"),
        not(target_arch = "wasm32")
    ))]
    assert!(fast.single_wakes.unwrap().copies > 0);
    let seen = fast.signal("child.seen").unwrap();
    assert_eq!(fast.read(seen).unwrap().to_u64(), Some(3));

    // Repeat changes in tick 1 until the event ceiling interrupts the wave.
    let base = host(
        "module tb;
        logic src; wire pin; assign pin = src;
        initial begin #1 src = 1; #0 src = 0; #0 src = 1; end
    endmodule",
    );
    let limit = |single_wakes| {
        let mut h = DigitalHost::from_plan(
            Arc::clone(&base.plan),
            base.resolution,
            SchedulerLimits {
                max_events_per_tick: 3,
                ..Default::default()
            },
        );
        h.single_wakes = single_wakes;
        h.start().unwrap();
        let result = h.advance_to(1);
        let Err(DigitalRunError::Scheduler(SchedulerError::Oscillation(d))) = result else {
            panic!("event ceiling not reached: {result:?}");
        };
        assert_eq!(d.cause, OscillationCause::EventLimit);
        assert_eq!(d.events_executed, 4);
        d
    };
    assert_eq!(limit(Some(SingleWakes::default())), limit(None));
}

#[test]
fn copy_wakes_preserve_wide_forces_delays_and_checkpoint_state() {
    let mut fast = host(
        "module tb;
           logic [67:0] src;
           wire [67:0] pin, delayed;
           assign pin = src;
           assign #2 delayed = src;
           initial begin
             src = '0;
             #3 src = 'z;
             #6 src = 68'h5a55a55a55a55a55a;
             #3 src = 'x;
             #3 src = 'z;
           end
           initial begin #2 force pin = '1; #5 release pin; end
         endmodule",
    );
    let mut generic = fast.clone();
    generic.single_wakes = None;
    fast.start().unwrap();
    generic.start().unwrap();
    for tick in 1..=17 {
        fast.advance_to(tick).unwrap();
        generic.advance_to(tick).unwrap();
        assert_eq!(
            fast.checkpoint(Default::default()).unwrap(),
            generic.checkpoint(Default::default()).unwrap(),
            "tick {tick}"
        );
    }
    #[cfg(all(
        digital_kernels,
        not(feature = "digital-oracle"),
        not(target_arch = "wasm32")
    ))]
    assert!(fast.single_wakes.unwrap().copies >= 4);
    let value = |name| fast.read(fast.signal(name).unwrap()).unwrap();
    assert_eq!(value("pin"), value("src"));
    assert_eq!(value("delayed"), value("src"));
}

#[test]
fn countdown_settles_and_rotation_repeats_across_recompile_and_restore() {
    for (operation, repeats) in [("n - 1", false), ("{n[11:0], n[12]}", true)] {
        let source = format!(
            "module tb;
            bit [12:0] n;
            initial begin
                n = 4096;
                #1;
                while (n != 0) begin
                    #0;
                    n = {operation};
                end
            end
        endmodule"
        );
        let mut original = host(&source);
        original.start().unwrap();
        let image = original.checkpoint(Default::default()).unwrap();
        let wire = serde_json::to_vec(&image).unwrap();
        let mut resumed = host(&source)
            .restored_checkpoint(&serde_json::from_slice(&wire).unwrap(), Default::default())
            .unwrap();
        for h in [&mut original, &mut resumed] {
            assert_eq!(h.next_tick(), Some(1));
            let result = h.advance_to(1);
            if repeats {
                let Err(DigitalRunError::Scheduler(SchedulerError::Oscillation(d))) = result else {
                    panic!("expected a proven oscillation, got {result:?}");
                };
                // Thirteen rotations of a one-hot word. Each #0 requires
                // one Inactive promotion and one Active resumption.
                assert_eq!(d.cause, OscillationCause::RepeatedState { period: 26 });
                assert!((REPETITION_SUSPICION..2048).contains(&d.delta_cycles));
            } else {
                result.unwrap();
                assert_eq!(h.scheduler.slot_zero_delays(), 4096);
                assert_eq!(h.scheduler.slot_delta_cycles(), 1 + 2 * 4096);
                assert_eq!(h.read(h.signal("n").unwrap()).unwrap().to_u64(), Some(0));
                assert_eq!(h.slots[0].status, ProcessStatus::Finished);
                assert_eq!(h.next_tick(), None);
            }
        }
    }
}

#[test]
fn pending_external_waves_are_not_a_repeated_hdl_state() {
    struct Work(u32);
    impl DigitalActiveParticipant for Work {
        fn holds_hidden_step_state(&self) -> bool {
            false
        }
        fn settle_active(
            &mut self,
            _: &mut DigitalActiveExchange<'_>,
        ) -> Result<bool, DigitalRunError> {
            self.0 -= 1;
            Ok(self.0 != 0)
        }
    }
    let mut h = host("module tb; bit a; initial #1 a=1; endmodule");
    h.start().unwrap();
    let mut work = Work(4096);
    h.advance_to_with(1, &mut work).unwrap();
    assert_eq!(work.0, 0);
    assert_eq!(h.scheduler.slot_delta_cycles(), 4095);
}

#[test]
fn real_frame_and_queued_update_compare_every_bit() {
    let mut h = host(
        r#"module tb;
  real y;
  task automatic drive;
    real x;
    begin
      x = 0.0;
      y <= #2 x;
      #1; y = x;
    end
  endtask
  initial drive;
endmodule"#,
    );
    h.start().unwrap();
    assert!(h.repeats(&h.clone()));
    for value in [-0.0, f64::from_bits(0x7ff8_0000_0000_0001)] {
        let mut frame = h.clone();
        let resume = frame.slots[0].resume.as_mut().unwrap();
        let x = resume
            .slots()
            .iter()
            .position(|v| matches!(v, DigitalScalar::Real(_)))
            .unwrap();
        resume
            .write_fork_slot(x as u32, &DigitalScalar::Real(value))
            .unwrap();
        assert!(!h.repeats(&frame));
        assert!(frame.repeats(&frame.clone()));

        let mut pending = h.clone();
        pending.delayed_updates.get_mut(&2).unwrap()[0].update.value = DigitalUpdate::Real(value);
        assert!(!h.repeats(&pending));
        assert!(pending.repeats(&pending.clone()));

        let mut before = h.clone();
        let mut after = h.clone();
        let mut update = h.delayed_updates[&2][0].update.clone();
        update.wait = None;
        before.store.defer_update(update.clone());
        update.value = DigitalUpdate::Real(value);
        after.store.defer_update(update);
        assert!(!before.repeats(&after));
        assert!(after.repeats(&after.clone()));
    }
}

#[derive(Default)]
struct Waves {
    // Active wave delta, pending #0 waits, completed promotions, sampled a.
    sequence: Vec<(u32, usize, u32, u64)>,
    output: Vec<(u32, String)>,
    vcd: String,
}

impl Waves {
    fn drain(&mut self, h: &mut DigitalHost) {
        for record in h.drain_hdl_output() {
            match record.stream {
                HdlStream::File { handle: 0, .. } => self.vcd.push_str(&record.text),
                HdlStream::Stdout => {
                    assert_eq!(record.tick, 10);
                    assert!((record.seconds - 10e-9).abs() < 1e-18);
                    self.output
                        .push((h.scheduler.slot_delta_cycles(), record.text));
                }
                _ => panic!("unexpected record {record:?}"),
            }
        }
    }
}

impl DigitalActiveParticipant for Waves {
    fn settle_active(
        &mut self,
        exchange: &mut DigitalActiveExchange<'_>,
    ) -> Result<bool, DigitalRunError> {
        assert_eq!(exchange.tick(), 10);
        let ExchangeHost::Owned(h) = &mut exchange.host else {
            unreachable!()
        };
        self.drain(h);
        self.sequence.push((
            h.scheduler.slot_delta_cycles(),
            h.inactive.len(),
            h.scheduler.slot_zero_delays(),
            h.read(h.signal("a")?).unwrap().to_u64().unwrap(),
        ));
        Ok(false)
    }
}

#[test]
fn delta_pulse_fires_before_inactive_while_settled_vcd_matches_quiet() {
    for staged in [false, true] {
        let run = |level| {
            let mut h = host(&format!(
                r#"module tb;
                logic a;
                initial begin
                    a=0;
                    #10 a={level};
                    #0 a=0;
                    $strobe("settled %0t %b", $time, a);
                    #1;
                end
                always @(posedge a) $display("got edge %0t %b", $time, a);
            endmodule"#
            ));
            h.set_staged_start(staged);
            h.capture_vcd().unwrap();
            h.start().unwrap();
            let mut waves = Waves::default();
            waves.drain(&mut h);
            h.advance_to_with(10, &mut waves).unwrap();
            h.advance_to(11).unwrap();
            h.end_hdl_run(11, 11e-9);
            waves.drain(&mut h);
            waves
        };
        let pulse = run(1);
        let quiet = run(0);
        assert!(quiet.vcd.contains("$dumpvars\n0!\n"));
        assert!(!quiet.vcd.contains("1!\n"));
        assert_eq!(pulse.vcd, quiet.vcd);
        // A rising-edge handler gets a separate Active wave, before
        // Inactive promotes the #0 continuation. Monitor runs last.
        assert_eq!(
            pulse.sequence,
            [
                (0, 1, 0, 1),
                (1, 1, 0, 1),
                (2, 1, 0, 1),
                (3, 0, 1, 0),
                (4, 0, 1, 0),
                (5, 0, 1, 0),
            ]
        );
        assert_eq!(
            quiet.sequence,
            [
                (0, 1, 0, 0),
                (1, 1, 0, 0),
                (2, 0, 1, 0),
                (3, 0, 1, 0),
                (4, 0, 1, 0),
            ]
        );
        assert_eq!(
            pulse.output,
            [(1, "got edge 10 1\n".into()), (5, "settled 10 0\n".into())]
        );
        assert_eq!(quiet.output, [(4, "settled 10 0\n".into())]);
    }
}
