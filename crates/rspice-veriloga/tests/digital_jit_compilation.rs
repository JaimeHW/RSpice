#![cfg(all(feature = "native", not(target_arch = "wasm32")))]
use rspice_veriloga::{CompilerOptions, VerilogACompiler, digital_jit};
use std::{
    collections::HashSet,
    sync::{Arc, Barrier},
    time::Instant,
};
#[test]
fn parallel_digital_program_misses() {
    const ROUNDS: usize = 15;
    const THREADS: usize = 4;
    let mut source = String::from("module many;\n");
    for i in 0..64 {
        source += &format!("integer q{i}; initial q{i}=0; always #1 q{i}=(q{i}+{i})&255;\n");
    }
    source.push_str("endmodule");
    let plan = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir_module(&source, Some("many"))
        .unwrap()
        .digital;
    assert_ne!(plan.content_identity, [0; 32]);
    let mut distinct = Vec::new();
    let mut times = Vec::new();
    for _ in 0..ROUNDS {
        let start = Barrier::new(THREADS + 1);
        let (elapsed, programs) = std::thread::scope(|scope| {
            let jobs = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        digital_jit::compile(&plan).unwrap()
                    })
                })
                .collect::<Vec<_>>();
            let t = Instant::now();
            start.wait();
            let programs = jobs
                .into_iter()
                .map(|j| j.join().unwrap())
                .collect::<Vec<_>>();
            (t.elapsed(), programs)
        });
        times.push(elapsed.as_micros());
        distinct.push(
            programs
                .iter()
                .map(Arc::as_ptr)
                .collect::<HashSet<_>>()
                .len(),
        );
    }
    println!(
        "{} processes, {} threads, {} synchronized cold rounds: program counts {distinct:?}, microseconds {times:?}",
        plan.processes.len(),
        THREADS,
        ROUNDS
    );
    assert!(distinct.iter().all(|&n| n == 1));
    times.sort_unstable();
    println!("median {} us", times[ROUNDS / 2]);
}
