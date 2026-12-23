//! Compiled behavioural expressions in a WebAssembly engine, held to the
//! evaluators they stand in for, bit for bit.
//!
//! The kernels compile to WebAssembly modules that the engine compiles and
//! instantiates as the browser worker installs them, so every answer here
//! comes from the engine's own arithmetic and the worker's helpers. The
//! native tests hold the same kernels to the same evaluators in machine code.
//!
//! `python3 tools/ci/wasm_tests.py wasm_expression_kernels`, with
//! `wasm-bindgen-test-runner` as the runner.
#![cfg(all(target_arch = "wasm32", feature = "veriloga-wasm-jit"))]

use std::sync::Arc;

use js_sys::{Object, Reflect, Uint8Array, WebAssembly};
use rspice_core::NoAbort;
use rspice_core::config::ExpressionDialect;
use rspice_core::engine::install_behavioral_source_kernels;
use rspice_core::expr::{
    AcceptedSdtState, CompiledExpr, Context, LogarithmDomain, TimeDerivatives, Vm, compile_shared,
    parse_expression_strict,
};
use rspice_veriloga_runtime::spice_expr::{JetOp, JetTape};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_test::{console_log, wasm_bindgen_test};

// The worker's helpers, under the names a kernel module imports them by, as
// the worker exports them (`rspice-worker/src/main.rs`): raw exports, so a
// kernel calls them without a JavaScript frame between.

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn rspice_ui_wasm_jit_eval_op_v1(
    frame_offset: u32,
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operand0: f64,
    operand1: f64,
    operand2: f64,
    operand3: f64,
    operand4: f64,
) -> f64 {
    rspice_veriloga::wasm_jit::eval_op_v1(
        frame_offset,
        opcode,
        aux0,
        aux1,
        aux2,
        operand0,
        operand1,
        operand2,
        operand3,
        operand4,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn rspice_ui_wasm_jit_eval_op_slice_v1(
    frame_offset: u32,
    opcode: i32,
    aux0: i32,
    aux1: i32,
    aux2: i64,
    operand_count: i32,
) -> f64 {
    rspice_veriloga::wasm_jit::eval_op_slice_v1(
        frame_offset,
        opcode,
        aux0,
        aux1,
        aux2,
        operand_count,
    )
}

#[unsafe(no_mangle)]
pub extern "C" fn rspice_ui_wasm_jit_math1_v1(opcode: i32, value: f64) -> f64 {
    rspice_veriloga::wasm_jit::math1_v1(opcode, value)
}

#[unsafe(no_mangle)]
pub extern "C" fn rspice_ui_wasm_jit_math2_v1(opcode: i32, left: f64, right: f64) -> f64 {
    rspice_veriloga::wasm_jit::math2_v1(opcode, left, right)
}

/// Install `bytes`, a module of `kernels` compiled expressions, as the
/// worker's installer does (`simulation-worker.js`): compiled and
/// instantiated synchronously against this module's memory and helpers, its
/// kernels in fresh slots of this module's function table. The first slot.
fn install_module(bytes: &[u8], kernels: u32) -> Result<u32, JsValue> {
    let module = WebAssembly::Module::new(&Uint8Array::from(bytes))?;
    let exports = wasm_bindgen::exports();
    let helpers = Object::new();
    Reflect::set(&helpers, &"memory".into(), &wasm_bindgen::memory())?;
    for (import, export) in [
        ("eval_op_v1", "rspice_ui_wasm_jit_eval_op_v1"),
        ("eval_op_slice_v1", "rspice_ui_wasm_jit_eval_op_slice_v1"),
        ("math1_v1", "rspice_ui_wasm_jit_math1_v1"),
        ("math2_v1", "rspice_ui_wasm_jit_math2_v1"),
    ] {
        Reflect::set(
            &helpers,
            &import.into(),
            &Reflect::get(&exports, &export.into())?,
        )?;
    }
    let imports = Object::new();
    Reflect::set(&imports, &"rspice_jit".into(), &helpers)?;
    let instance = WebAssembly::Instance::new(&module, &imports)?;
    let entries = instance.exports();
    let table: WebAssembly::Table = wasm_bindgen::function_table().unchecked_into();
    let handle = table.grow(kernels)?;
    for index in 0..kernels {
        let name = format!("rspice_wasm_jit_value_{index:08x}");
        let entry = Reflect::get(&entries, &name.into())?;
        table.set(handle + index, entry.unchecked_ref())?;
    }
    Ok(handle)
}

/// End a run whose kernel call broke the contract, as the worker does.
fn fail(message: &str) -> ! {
    wasm_bindgen::throw_str(message)
}

/// Let this module compile kernels, as the worker does once its JIT
/// qualified.
fn compile_kernels_here() {
    rspice_veriloga::wasm_jit::install_browser_kernel_installer(
        |bytes, _, kernels, _, _| {
            install_module(bytes, kernels).map_err(|error| format!("{error:?}"))
        },
        fail,
    );
}

/// A deterministic stream of choices.
struct Rng(u64);

impl Rng {
    fn below(&mut self, count: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % count as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const LEAVES: [&str; 14] = [
    "v(a)", "v(b)", "v(c)", "v(a)", "v(b)", "0", "1", "-1", "0.5", "2", "3", "1e-12", "time",
    "temper",
];
const UNARY: [&str; 30] = [
    "-", "abs", "sqrt", "exp", "ln", "log", "log10", "sin", "cos", "tan", "asin", "acos", "atan",
    "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "floor", "ceil", "round", "int", "sqr",
    "sgn", "uramp", "stp", "u", "u2", "!",
];
const BINARY: [&str; 13] = [
    "+", "-", "*", "/", "**", "%", ">", "<", ">=", "<=", "==", "!=", "&&",
];
const CALLS: [&str; 7] = ["pow", "pwr", "pwrs", "atan2", "min", "max", "sign"];

/// A random expression over three node voltages, `depth` levels deep at
/// most, in every family the rounding bound has a rule for and in some that
/// have none.
fn expression(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 || rng.below(5) == 0 {
        return rng.pick(&LEAVES).to_owned();
    }
    let mut operand = || expression(rng, depth - 1);
    let (a, b, c) = (operand(), operand(), operand());
    match rng.below(10) {
        0..=2 => format!("({a}{}{b})", rng.pick(&BINARY)),
        3..=5 => match rng.pick(&UNARY) {
            sign @ ("-" | "!") => format!("{sign}({a})"),
            function => format!("{function}({a})"),
        },
        6 => format!("{}({a},{b})", rng.pick(&CALLS)),
        7 => format!("limit({a},{b},{c})"),
        8 => format!("(({a})>({b}) ? {c} : {a})"),
        _ => match rng.below(4) {
            0 => format!("sdt({a})"),
            1 => format!("table({a},-1,0,0,1,2,3)"),
            2 => format!("min({a},{b},{c})"),
            _ => format!("rand({a})"),
        },
    }
}

const TIME_LEAVES: [&str; 10] = [
    "time", "time", "time", "0.5", "2", "-1.25", "3", "1e-3", "temper", "-0",
];
const TIME_UNARY: [&str; 20] = [
    "-", "abs", "sqrt", "exp", "ln", "log", "log10", "sin", "cos", "tan", "asin", "acos", "atan",
    "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "sqr",
];
const TIME_BINARY: [&str; 5] = ["+", "-", "*", "/", "**"];
const TIME_CALLS: [&str; 4] = ["pow", "pwr", "pwrs", "atan2"];

/// A random expression of time alone, `depth` levels deep at most, over
/// every operator the Taylor jets take.
fn time_expression(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 || rng.below(4) == 0 {
        return rng.pick(&TIME_LEAVES).to_owned();
    }
    let mut operand = || time_expression(rng, depth - 1);
    let (a, b) = (operand(), operand());
    match rng.below(10) {
        0..=3 => format!("({a}{}{b})", rng.pick(&TIME_BINARY)),
        4..=8 => match rng.pick(&TIME_UNARY) {
            "-" => format!("-({a})"),
            function => format!("{function}({a})"),
        },
        _ => format!("{}({a},{b})", rng.pick(&TIME_CALLS)),
    }
}

/// Node voltages at an edge of some function, or ordinary.
const VOLTAGES: [f64; 12] = [
    0.0, -0.0, 1.0, -1.0, 0.5, 0.124, -1.7, 2.5, 1e-12, 1e12, 1e300, -3.0,
];

/// The rounding-bound companion of a behavioural source gives the bound the
/// VM's own walk gives, bit for bit, at every point of a sample of random
/// expressions in each dialect and logarithm domain.
#[wasm_bindgen_test]
fn the_rounding_companion_matches_the_vm_walk_in_webassembly() {
    compile_kernels_here();
    let mut rng = Rng(0x5eed_b0d5);
    let history = [
        AcceptedSdtState {
            time: 2.5e-7,
            input: 0.75,
            integral: -3.0e-7,
            ..Default::default()
        },
        AcceptedSdtState {
            time: 5.0e-7,
            input: -1.5,
            integral: 1.0e-6,
            ..Default::default()
        },
    ];
    let mut programs = Vec::new();
    let mut plain = Vec::new();
    while programs.len() < 1200 {
        let text = expression(&mut rng, 4);
        let Ok(tree) = parse_expression_strict(&text) else {
            continue;
        };
        let program = Arc::new(compile_shared(&Arc::new(tree)));
        if program.sdt_count > history.len() {
            continue;
        }
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for domain in [LogarithmDomain::Guarded, LogarithmDomain::Ieee] {
                plain.push((Arc::clone(&program), text.clone()));
                programs.push((Arc::new((*program).clone()), dialect, domain));
            }
        }
    }
    assert!(
        install_behavioral_source_kernels(&mut programs),
        "the kernels compiled"
    );

    let (mut points, mut bounded) = (0, 0);
    for ((compiled, dialect, domain), (plain, text)) in programs.iter().zip(&plain) {
        assert!(compiled.kernel().is_some());
        for _ in 0..6 {
            let voltages = [0; 3].map(|_| VOLTAGES[rng.below(VOLTAGES.len())]);
            let mut context = Context::transient(&voltages, &[], 1.0e-6)
                .with_expression_dialect(*dialect)
                .with_temperature(27.0);
            if *domain == LogarithmDomain::Ieee {
                context = context.with_ieee_logarithm();
            }
            let mut vm = Vm::new();
            vm.restore_sdt_history(&history[..plain.sdt_count]);
            let bound = vm.rounding_bound(compiled, &context);
            let walked = vm.rounding_bound(plain, &context);
            assert_eq!(
                bound.map(f64::to_bits),
                walked.map(f64::to_bits),
                "`{text}` in {dialect:?} {domain:?} at {voltages:?}: companion {bound:?}, walk {walked:?}"
            );
            points += 1;
            bounded += usize::from(bound.is_some());
        }
    }
    console_log!("{bounded} of {points} points bounded");
    // The bound must have been computed, not refused, at many points.
    assert!(bounded > points / 4, "{bounded} of {points} points bounded");
}

/// A program whose kernel compiled without its companion compiles that on
/// its first call: an unused source costs no module.
#[wasm_bindgen_test]
fn a_program_with_no_companion_call_compiles_no_companion() {
    compile_kernels_here();
    let table: WebAssembly::Table = wasm_bindgen::function_table().unchecked_into();
    let tree = parse_expression_strict("v(a)*0.75+atan(v(b))*1.5").expect("parses");
    let program: Arc<CompiledExpr> = Arc::new(compile_shared(&Arc::new(tree)));
    let mut programs = vec![(
        Arc::clone(&program),
        ExpressionDialect::Ngspice,
        LogarithmDomain::Guarded,
    )];
    let before = table.length();
    assert!(install_behavioral_source_kernels(&mut programs));
    let installed = table.length();
    assert!(installed > before, "the source's kernels installed");
    let voltages = [0.25, -0.5];
    let context = Context::transient(&voltages, &[], 0.0);
    let vm = Vm::new();
    assert_eq!(
        vm.rounding_bound(&programs[0].0, &context)
            .map(f64::to_bits),
        vm.rounding_bound(&program, &context).map(f64::to_bits)
    );
    assert_eq!(
        table.length(),
        installed + 1,
        "one companion module, of one kernel"
    );
}

/// A tape that applies nothing and counts the steps handed to it.
struct CountSteps(usize);

impl JetTape for CountSteps {
    fn apply(&mut self, _: JetOp, operands: &[f64]) -> f64 {
        self.0 += 1;
        operands[0]
    }
}

/// A time expression's derivatives from its kernel's compiled steps, each a
/// call from the kernel module back into the engine's jets, are the bytecode
/// walk's, bit for bit, failures included.
#[wasm_bindgen_test]
fn time_derivative_steps_match_the_bytecode_walk_in_webassembly() {
    compile_kernels_here();
    let mut rng = Rng(0x71de_5eed);
    let mut programs = Vec::new();
    let mut plain = Vec::new();
    while programs.len() < 600 {
        let text = time_expression(&mut rng, 4);
        let Ok(tree) = parse_expression_strict(&text) else {
            continue;
        };
        let program = Arc::new(compile_shared(&Arc::new(tree)));
        if !TimeDerivatives::supports(&program) {
            continue;
        }
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for domain in [LogarithmDomain::Guarded, LogarithmDomain::Ieee] {
                plain.push((Arc::clone(&program), text.clone()));
                programs.push((Arc::new((*program).clone()), dialect, domain));
            }
        }
    }
    assert!(
        install_behavioral_source_kernels(&mut programs),
        "the kernels compiled"
    );

    let mut tally = [0_usize; 2];
    for ((compiled, dialect, _), (plain, text)) in programs.iter().zip(&plain) {
        for time in [0.0, 0.37, -1.3] {
            for ieee in [false, true] {
                let mut context = Context::transient(&[], &[], time)
                    .with_expression_dialect(*dialect)
                    .with_temperature(41.5);
                if ieee {
                    context = context.with_ieee_logarithm();
                }
                let kernel = compiled.kernel().expect("installed");
                let mut steps = CountSteps(0);
                let (status, raw) = kernel
                    .time_jets(compiled, &context, &mut steps)
                    .expect("the steps compile");
                assert_eq!((status, steps.0), (0.0, plain.instructions.len()));
                let walked = Vm::new().execute_raw(plain, &context);
                assert!(
                    raw.to_bits() == walked.to_bits() || (raw.is_nan() && walked.is_nan()),
                    "`{text}` in {dialect:?} at t={time}: kernel {raw}, VM {walked}"
                );
                for order in [0, 1, 4] {
                    let derivatives = |program: &CompiledExpr| {
                        TimeDerivatives::new(program, order, 1 << 24, &NoAbort)
                            .and_then(|plan| plan.evaluate(&context, &NoAbort))
                            .map(|values| values.iter().map(|value| value.to_bits()).collect())
                            .map_err(|error| format!("{error:?}"))
                    };
                    let stepped: Result<Vec<u64>, String> = derivatives(compiled);
                    let walked = derivatives(plain);
                    assert_eq!(
                        stepped, walked,
                        "`{text}` in {dialect:?} at t={time}, IEEE logarithm {ieee}, order {order}"
                    );
                    tally[usize::from(walked.is_err())] += 1;
                }
            }
        }
    }
    console_log!("{} computed, {} refused", tally[0], tally[1]);
    assert!(tally[0] > 0 && tally[1] > 0);
}
