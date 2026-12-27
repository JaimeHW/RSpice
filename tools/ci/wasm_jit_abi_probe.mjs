// Independent ABI 28 release fixture. Keep these bytes and opcodes explicit:
// deriving them from the compiler would let both sides drift together.
const ABI = 28;
const HEADER_BYTES = 176; // ABI 16 adds immutable evaluation-input pointer/length.
const FRAME_BYTES = 8368; // Header plus the bounded 1,024-element operand region.
const FRAME_ALIGNMENT = 16;
const FRAME_MAGIC = 0x5253574a;
const ERROR_OFFSET = 24;

function unsigned(value) {
  const bytes = [];
  do {
    const byte = value & 127;
    value >>>= 7;
    bytes.push(byte | (value ? 128 : 0));
  } while (value);
  return bytes;
}

function name(value) {
  const bytes = [...new TextEncoder().encode(value)];
  return [...unsigned(bytes.length), ...bytes];
}

function section(id, bytes) {
  return [id, ...unsigned(bytes.length), ...bytes];
}

// A real secondary module calls the primary helper directly. Its independently
// declared signatures also detect an incompatible raw capability at link time.
export function helperModule() {
  const body = [0, ...Array.from({ length: 10 }, (_, i) => [0x20, i]).flat(), 0x10, 0, 0x0b];
  return Uint8Array.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [4, 0x60, 10, 0x7f, 0x7f, 0x7f, 0x7f, 0x7e,
      0x7c, 0x7c, 0x7c, 0x7c, 0x7c, 1, 0x7c,
      0x60, 3, 0x7f, 0x7c, 0x7c, 1, 0x7c,
      0x60, 6, 0x7f, 0x7f, 0x7f, 0x7f, 0x7e, 0x7f, 1, 0x7c,
      0x60, 2, 0x7f, 0x7c, 1, 0x7c]),
    ...section(2, [4,
      ...name("rspice_jit"), ...name("eval_op_v1"), 0, 0,
      ...name("rspice_jit"), ...name("math2_v1"), 0, 1,
      ...name("rspice_jit"), ...name("eval_op_slice_v1"), 0, 2,
      ...name("rspice_jit"), ...name("math1_v1"), 0, 3]),
    ...section(3, [1, 0]),
    ...section(7, [4, ...name("helper"), 0, 4, ...name("math2"), 0, 1,
      ...name("slice"), 0, 2, ...name("math1"), 0, 3]),
    ...section(10, [1, ...unsigned(body.length), ...body]),
  ]);
}

export async function qualifyAbi(wasm) {
  for (const exportName of [
    "rspice_ui_wasm_jit_eval_op_v1", "rspice_ui_wasm_jit_math2_v1",
    "rspice_ui_wasm_jit_eval_op_slice_v1", "rspice_ui_wasm_jit_math1_v1"]) {
    if (typeof wasm[exportName] !== "function") throw new Error(`Missing ${exportName}.`);
  }
  if (!(wasm.memory instanceof WebAssembly.Memory)) throw new Error("Missing worker memory.");
  const { instance } = await WebAssembly.instantiate(helperModule(), {
    rspice_jit: {
      eval_op_v1: wasm.rspice_ui_wasm_jit_eval_op_v1,
      math1_v1: wasm.rspice_ui_wasm_jit_math1_v1,
      math2_v1: wasm.rspice_ui_wasm_jit_math2_v1,
      eval_op_slice_v1: wasm.rspice_ui_wasm_jit_eval_op_slice_v1,
    },
  });
  // Multi-value bindings can omit the legacy stack export entirely.
  // Always return the frame through the same allocation interface, even
  // when a negative control deliberately makes a helper fail.
  const heap = typeof wasm.__wbindgen_malloc === "function" &&
    typeof wasm.__wbindgen_free === "function";
  if (!heap && typeof wasm.__wbindgen_add_to_stack_pointer !== "function") {
    throw new Error("Missing worker scratch allocation exports.");
  }
  const frame = (heap
    ? wasm.__wbindgen_malloc(FRAME_BYTES, FRAME_ALIGNMENT)
    : wasm.__wbindgen_add_to_stack_pointer(-FRAME_BYTES)) >>> 0;
  let checks = 0;
  const view = () => new DataView(wasm.memory.buffer, frame, FRAME_BYTES);
  function reset() {
    new Uint8Array(wasm.memory.buffer, frame, FRAME_BYTES).fill(0);
    view().setUint32(0, FRAME_MAGIC, true);
    view().setUint32(4, ABI, true);
    view().setUint32(8, FRAME_BYTES, true);
  }
  function invoke(opcode, operands, terms = 0) {
    return instance.exports.helper(frame, opcode, terms, 0, 0n,
      ...Array.from({ length: 5 }, (_, i) => operands[i] ?? 0));
  }
  function invokeSliceOp(opcode, aux0, reserved, operands, count = operands.length) {
    operands.forEach((value, index) => view().setFloat64(HEADER_BYTES + index * 8, value, true));
    return instance.exports.slice(frame, opcode, aux0, reserved, 0n, count);
  }
  function invokeSlice(terms, operands, reserved = 0, count = operands.length) {
    return invokeSliceOp(251, terms, reserved, operands, count);
  }
  function expect(label, actual, expected, status = 0) {
    if (!Object.is(actual, expected) || view().getInt32(ERROR_OFFSET, true) !== status) {
      throw new Error(`ABI ${ABI} ${label}: value ${actual}, status ${view().getInt32(ERROR_OFFSET, true)}; expected ${expected}, ${status}.`);
    }
    checks += 1;
  }
  try {
    if (!frame || frame % FRAME_ALIGNMENT) throw new Error("Invalid ABI fixture frame alignment.");
    for (const [label, opcode, operands, expected] of [
      ["tiny expm1", 119, [1e-20], 1e-20],
      ["tiny ln1p", 120, [-1e-20], -1e-20],
      ["signed expm1", 119, [-0], -0],
      ["signed ln1p", 120, [-0], -0],
    ]) {
      reset();
      expect(label, invoke(opcode, operands), expected);
      // Generated kernels use the frame-free unary import on the hot path.
      expect(`math1 ${label}`, instance.exports.math1(opcode, operands[0]), expected);
    }
    for (const [label, opcode, operands, expected, terms] of [
      // Verilog-AMS 2023 section 4.2.1.1 requires rounding to nearest.
      ["integer rounding", 300, [-7.75], -8],
      ["signed integer addition", 330, [-2147483648, 1], -2147483647],
      ["checked readback", 340, [4, 0.25], 0.25],
      ["checked tangent", 340, [4, -0.5], -0.5, 1],
      ["tangent greater", 253, [4, 2], 1, 0],
      ["tangent less", 253, [4, 2], 0, 1],
      ["tangent greater or equal", 253, [2, 2], 1, 2],
      ["tangent less or equal", 253, [3, 2], 0, 3],
      ["tangent equal", 253, [-0, 0], 1, 4],
      ["tangent unequal", 253, [3, 2], 1, 5],
      ["available discrete value", 341, [1, 4.5], 4.5],
      ["discrete signed zero", 341, [1, -0], -0],
      ["overflowing products", 250, [2 ** 800, 2 ** 700, 2 ** 750, 2 ** 650], 2 ** 100],
      ["underflowing products", 250, [2 ** -800, 2 ** -700, 2 ** -750, 2 ** -650], 2 ** -100],
      ["subnormal quotient", 250, [2 ** -800, 2 ** -600, 2 ** -326, 1], 2 ** -1074],
      ["signed zero quotient", 250, [-0, 1, 1, 1], -0],
      ["overflowing quotient sum", 251, [2 ** 1023, 1, 2 ** 1023, 1, 2], 2 ** 1023, 2],
      ["rescued quotient product", 251, [2 ** -800, 2 ** -400, 2 ** -1000], 2 ** -200, 1],
      ["canceling quotient products", 251, [2 ** 800, 2 ** 700, -(2 ** 800), 2 ** 700, 3], 0, 2],
      ["separated quotient products", 251, [1, 1, 2 ** -500, 1, 3], 1 / 3, 2],
      ["rounded primal cancellation", 251, [2, 1, -2 / 3, 3, 1e-309], 0, 2],
    ]) {
      reset();
      expect(label, invoke(opcode, operands, terms), expected);
    }
    // ABI 28 carries products through the live session's small-signal tape.
    reset();
    expect("tangent product without a runtime session", invokeSliceOp(252, 2, 0, [3, 4]), 0, -2);
    reset();
    expect("invalid tangent comparison", invoke(253, [3, 4], 6), 0, -2);
    // ABI 17 validates an SSA selection without reading variable storage.
    for (const [label, raw, len, lower, expected, status] of [
      ["negative index tie", -0.5, 3, -1n, 0, 0],
      ["positive index tie", 0.5, 3, -1n, 2, 0],
      ["minimum signed index", -(2 ** 63), 1, -(2n ** 63n), 0, 0],
      ["nonfinite array index", NaN, 3, -1n, 0, -2],
      ["out of bounds array index", 2, 3, -1n, 0, -2],
      ["unrepresentable array index", 2 ** 63, 1, 0n, 0, -2],
    ]) {
      reset();
      expect(label, instance.exports.helper(frame, 3, 0, len, lower, raw, 0, 0, 0, 0), expected, status);
    }
    const sliceTerms = [2 ** 800, 2 ** 700, -(2 ** 800), 2 ** 700, 1, 1, 2];
    reset();
    expect("slice quotient cancellation", invokeSlice(3, sliceTerms), 0.5);
    for (const [sign, expected] of [[-1, 1.5], [1, 1.5 + Number.EPSILON]]) {
      reset();
      expect("underflowed quotient rounding", invokeSlice(3,
        [1.5, 1, 2 ** -53, 1, sign * 1e-200, 1e-200, 1]), expected);
    }
    reset();
    const largeTerms = Array.from({ length: 255 }, () =>
      [2 ** 800, 2 ** 700, -(2 ** 800), 2 ** 700]).flat().concat([2, 3, 2]);
    expect("maximum quotient slice", invokeSlice(511, largeTerms), 3);
    reset();
    expect("mismatched quotient count", invokeSlice(2, sliceTerms), 0, -2);
    reset();
    expect("reserved quotient metadata", invokeSlice(3, sliceTerms, 1), 0, -2);
    reset();
    expect("oversized quotient slice", invokeSlice(3, sliceTerms, 0, 1025), 0, -1);
    // ABI 15 integral derivatives. Both helpers carry per-site integration
    // state, so without a runtime session they must refuse instead of
    // returning a value, and the slice entry point must reject an operand
    // count outside the bounded region before it consults that state.
    const integralTerms = [1, 0.5, 0.25, 5, 0.25, 1];
    reset();
    expect("integral modulus derivative without a runtime session",
      invokeSliceOp(481, 0, 0, integralTerms), 0, -2);
    reset();
    expect("oversized integral derivative slice",
      invokeSliceOp(481, 0, 0, integralTerms, 1025), 0, -1);
    // ABI 24 uses separate slot and operator fields. An integral (1)
    // carries its primal, input tangent, initial-condition tangent and column.
    const framedIntegral = [1, 0.5, 0.25, 3];
    reset();
    expect("framed integral derivative without a runtime session",
      invokeSliceOp(485, 0, 1, framedIntegral), 0, -2);
    reset();
    expect("oversized framed derivative slice",
      invokeSliceOp(485, 0, 1, framedIntegral, 1025), 0, -1);
    // ABI 25 adds idtmod (operator 7) to the same framed derivative.
    // The six operands are primal, modulus, offset, input tangent,
    // initial-condition tangent and modulus tangent. The column follows.
    const framedIdtMod = [0.75, 1.5, 0.125, 0.5, 0.25, 0, 3];
    reset();
    expect("framed idtmod derivative without a runtime session",
      invokeSliceOp(485, 0, 7, framedIdtMod), 0, -2);
    reset();
    expect("oversized framed idtmod derivative slice",
      invokeSliceOp(485, 0, 7, framedIdtMod, 1025), 0, -1);
    reset();
    expect("table grid without a runtime session",
      invokeSliceOp(405, 0, 2, [1.25, 1.5]), 0, -2);
    reset();
    expect("oversized table grid slice",
      invokeSliceOp(405, 0, 2, [1.25, 1.5], 1025), 0, -1);
    reset();
    expect("hypot", instance.exports.math2(202, 3, 4), 5);
    // The nearest binary64 value of 0.1 is slightly above one tenth.
    expect("remainder below boundary", instance.exports.math2(204, 1, 0.1), 9);
    expect("remainder negative divisor", instance.exports.math2(204, 1, -0.1), -9);
    expect("remainder exact boundary", instance.exports.math2(204, 1, 0.125), 8);
    expect("cached exponential", instance.exports.math2(205, 0, 1), 1);
    expect("scaled exponential tail", instance.exports.math2(205, -710, 0), 0.36787944117144233);
    // ABI 23 SPICE expression functions: 4096 plus the function's number.
    // A SPICE min or max drops a NaN operand, where IEEE propagates it.
    expect("SPICE minimum", instance.exports.math2(4096 + 56, NaN, 2), 2);
    expect("SPICE maximum", instance.exports.math2(4096 + 57, 2, NaN), 2);
    reset();
    expect("SPICE extended-range product",
      invokeSliceOp(4096 + 0x201, 0, 0, [3, 4]), 12);
    reset();
    expect("SPICE extended-range product below the normal range",
      invokeSliceOp(4096 + 0x201, 0, 0, [1e-200, 1e-200]), 0, -3);
    for (const [label, opcode, operands] of [
      ["nonfinite integer", 300, [NaN]],
      ["invalid derivative primal", 340, [NaN, 0.25]],
      // ABI 20 accepts only a validity lane of one with a finite value.
      ["unavailable discrete value", 341, [0, 4.5]],
      ["negative zero discrete validity", 341, [-0, -0]],
      ["fractional discrete validity", 341, [0.5, 4.5]],
      ["invalid discrete validity", 341, [2, 4.5]],
      ["nonfinite discrete validity", 341, [NaN, 4.5]],
      ["discrete NaN", 341, [1, NaN]],
      ["discrete positive infinity", 341, [1, Infinity]],
      ["discrete negative infinity", 341, [1, -Infinity]],
      ["unknown operation", 249, [1]],
      ["query value without a runtime session", 470, []],
      ["query presence without a runtime session", 471, []],
      // The site-aware integration helpers. A refusal proves the opcode is not
      // answered as a pure operation, which is as far as a fixture holding no
      // runtime session can see: the scalar entry point returns this same
      // value and status whether it asked for a session and found none or
      // never asked at all. That the primary module really does route these
      // opcodes through the session is evidence only the worker's solver probe
      // can produce, by evaluating a model whose Jacobian reads an
      // integration site.
      ["integral derivative without a runtime session", 480, [1, 0.5, 0.25]],
      ["time derivative without a runtime session", 482, [1, 0.5, 0.25]],
      ["mixed delay derivative without a runtime session", 483, [1, 0.5, 0.25, 0.125]],
      ["bounded mixed delay derivative without a runtime session", 484, [1, 0.5, 0.25, 0.125, 2]],
      ["table derivative action without a runtime session", 402, [1, 0.25]],
      ["second spline derivative without a runtime session", 403, [1, 0.25]],
      ["third spline derivative without a runtime session", 404, [1, 0.25]],
    ]) {
      reset();
      expect(label, invoke(opcode, operands), 0, -2);
    }
    // Reuse a previously validated allocation so the fast frame cache must
    // observe each changed header, including after a successful helper call.
    for (const [label, offset, invalid] of [
      ["stale ABI", 4, ABI - 1], ["invalid magic", 0, 0], ["short frame", 8, HEADER_BYTES - 8],
    ]) {
      reset();
      if (invoke(250, [2, 3, 1, 1]) !== 6) throw new Error("Valid frame warmup failed.");
      view().setUint32(offset, invalid, true);
      // No status slot can be trusted. Both imports must trap, even if a
      // warm frame used this offset before the corruption.
      const before = new Uint8Array(wasm.memory.buffer, frame, HEADER_BYTES).slice();
      for (const call of [() => invoke(250, [2, 3, 1, 1]), () => invokeSlice(3, sliceTerms)]) {
        try {
          call();
          throw new Error(`ABI ${ABI} accepted ${label}.`);
        } catch (error) {
          if (!(error instanceof WebAssembly.RuntimeError)) throw error;
        }
        const after = new Uint8Array(wasm.memory.buffer, frame, HEADER_BYTES);
        if (before.some((value, index) => value !== after[index])) {
          throw new Error(`ABI ${ABI} modified ${label}.`);
        }
      }
      checks += 1;
    }
    return { abiVersion: ABI, checks };
  } finally {
    if (heap) {
      if (frame) wasm.__wbindgen_free(frame, FRAME_BYTES, FRAME_ALIGNMENT);
    } else {
      wasm.__wbindgen_add_to_stack_pointer(FRAME_BYTES);
    }
  }
}

async function rejectMutation(wasm, label, acceptsError) {
  try {
    await qualifyAbi(wasm);
  } catch (error) {
    if (acceptsError(error)) return;
    throw error;
  }
  throw new Error(`The ABI gate accepted ${label}.`);
}

if (typeof self !== "undefined" && typeof self.postMessage === "function") {
  self.addEventListener("message", async ({ data }) => {
    try {
      const urls = [data.bindings, data.wasm, data.loader].map((path) => new URL(path, self.location.href));
      if (urls.some((url) => url.origin !== self.location.origin)) throw new Error("ABI fixture assets must use this origin.");
      const [module, { loadWasm }] = await Promise.all([import(urls[0].href), import(urls[2].href)]);
      const wasm = await module.default({ module_or_path: await loadWasm(urls[1]) });
      if (module.rspiceUiWasmJitAbiVersion() !== ABI) throw new Error(`The worker does not implement ABI ${ABI}.`);
      // Prove that the release harness also refuses plausible broken bindings.
      // The real exports remain immutable; only these test import maps change.
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_eval_op_v1: wasm.rspice_ui_wasm_jit_math2_v1 },
        "an incompatible helper signature", (error) => error instanceof WebAssembly.LinkError);
      // Corrupt only the intended operation so unrelated probes can run in any order.
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_eval_op_v1: (...args) =>
        args[1] === 300 ? 0 : wasm.rspice_ui_wasm_jit_eval_op_v1(...args) },
        "an incorrect helper value", (error) => error.message.includes("integer rounding"));
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_math1_v1: (opcode, value) =>
        opcode === 119 ? Math.exp(value) - 1 : wasm.rspice_ui_wasm_jit_math1_v1(opcode, value) },
        "cancellation in expm1", (error) => error.message.includes("math1 tiny expm1"));
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_eval_op_slice_v1: wasm.rspice_ui_wasm_jit_eval_op_v1 },
        "an incompatible slice signature", (error) => error instanceof WebAssembly.LinkError);
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_eval_op_slice_v1: (...args) =>
        args[1] === 251 && args[2] === 3 && args[5] === 7 ? 0 : wasm.rspice_ui_wasm_jit_eval_op_slice_v1(...args) },
        "an incorrect slice value", (error) => error.message.includes("slice quotient cancellation"));
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_eval_op_v1: (...args) => {
        const result = wasm.rspice_ui_wasm_jit_eval_op_v1(...args);
        if (args[1] === 300) new DataView(wasm.memory.buffer).setInt32(args[0] + ERROR_OFFSET, -2, true);
        return result;
      } }, "an incorrect helper status", (error) => error.message.includes("status -2"));
      await rejectMutation({ ...wasm, rspice_ui_wasm_jit_eval_op_slice_v1: (...args) => {
        const [, opcode, slot, operator, reserved, count] = args;
        if (opcode === 485 && slot === 0 && operator === 7 && reserved === 0n && count === 7) {
          return 0; // Drop only the wrapped tangent without reporting the missing session.
        }
        return wasm.rspice_ui_wasm_jit_eval_op_slice_v1(...args);
      } }, "a dropped idtmod tangent", (error) => error.message.includes("framed idtmod derivative without"));
      const result = await qualifyAbi(wasm);
      self.postMessage({ status: "qualified", ...result, checks: result.checks + 7 });
    } catch (error) {
      self.postMessage({ status: "error", error: String(error) });
    }
  }, { once: true });
}
