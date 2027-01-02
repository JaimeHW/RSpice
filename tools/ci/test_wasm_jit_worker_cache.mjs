// Run with node tools/ci/test_wasm_jit_worker_cache.mjs. Load the actual
// private worker functions in a fresh module without starting a simulation.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { qualifyAbi } from "./wasm_jit_abi_probe.mjs";

const worker = await readFile(new URL("../../crates/rspice-app/web/simulation-worker.js", import.meta.url), "utf8");
const startup = worker.indexOf("async function initializeWorkerModule()");
assert.ok(startup > 0);
const source = worker.slice(0, startup) + `
  export function connect(module, table) {
    primaryWasmExports = { memory: new WebAssembly.Memory({ initial: 1 }) };
    workerModule = module;
    wasmJitFunctionTable = table;
  }
  export { installWasmJitArtifact, dispatchWasmJitEntry, installWasmJitKernelModule };
`;
const bridge = await import("data:text/javascript;base64," + Buffer.from(source).toString("base64"));
const build = { rspiceUiWasmJitAbiVersion: () => 1, rspiceUiWasmJitEmitterVersion: () => 2 };
const table = new WebAssembly.Table({ initial: 1, element: "anyfunc" });

// One tiny real Wasm function per layout. Distinct answers make a stale
// instance visible on both direct dispatch and function-table dispatch.
function moduleBytes(name, count, answer) {
  const section = (tag, bytes) => [tag, bytes.length, ...bytes];
  return Uint8Array.from([
    0, 97, 115, 109, 1, 0, 0, 0,
    ...section(1, [1, 0x60, count, ...Array(count).fill(0x7f), 1, 0x7f]),
    ...section(3, [1, 0]),
    ...section(7, [1, name.length, ...new TextEncoder().encode(name), 0, 0]),
    ...section(10, [1, 4, 0, 0x41, answer, 0x0b]),
  ]);
}
const value = "rspice_wasm_jit_value_00000000";
const digital = "rspice_wasm_jit_digital_00000000";
const layouts = [["a".repeat(64), 7], ["b".repeat(64), 16]];
const artifact = ([key, answer]) => ({
  cacheKey: key, digest: key, abiVersion: 1, emitterVersion: 2,
  valueExports: [value], moduleBytes: moduleBytes(value, 1, answer),
});
const install = (input) => bridge.installWasmJitArtifact(build, input);
const kernel = ([key, answer], count = 1) =>
  bridge.installWasmJitKernelModule(moduleBytes(digital, 3, answer), key, count, 1, 2);

await assert.rejects(install(artifact(layouts[0])), /memory is unavailable/);
assert.throws(() => bridge.dispatchWasmJitEntry(layouts[0][0], value, 0), /not installed/);
bridge.connect(build, null);
assert.throws(() => kernel(layouts[0]), /table is unavailable/);
bridge.connect(build, table);

const installed = new Map();
for (const layout of [...layouts, layouts[0]]) {
  const [key, expected] = layout;
  const model = await install(artifact(layout));
  const handle = kernel(layout);
  if (installed.has(key)) {
    assert.equal(model.instance, installed.get(key).instance);
    assert.equal(handle, installed.get(key).handle);
  }
  installed.set(key, { instance: model.instance, handle });
  assert.equal(bridge.dispatchWasmJitEntry(key, value, 0), expected);
  assert.equal(table.get(handle)(0, 0, 0), expected);
}
assert.equal(table.length, 3);
const a = artifact(layouts[0]);
await assert.rejects(install({ ...a, digest: layouts[1][0] }), /module digest/);
await assert.rejects(install({ ...a, abiVersion: 0 }), /ABI version/);
await assert.rejects(install({ ...a, emitterVersion: 0 }), /emitter version/);
assert.throws(() => kernel(layouts[0], 2), /kernel count/);
assert.equal(bridge.dispatchWasmJitEntry(a.cacheKey, value, 0), layouts[0][1]);

// The release fixture runs rejected helpers before its positive checks.
// Neither binding layout may leak scratch space across those calls.
{
  const helper = () => { throw new Error("test helper stopped"); };
  const wasm = {
    memory: new WebAssembly.Memory({ initial: 1 }),
    rspice_ui_wasm_jit_eval_op_v1: helper,
    rspice_ui_wasm_jit_eval_op_slice_v1: helper,
    rspice_ui_wasm_jit_math1_v1: helper,
    rspice_ui_wasm_jit_math2_v1: helper,
  };
  const calls = [];
  await assert.rejects(qualifyAbi({
    ...wasm,
    __wbindgen_malloc(size, align) { calls.push([size, align]); return 1024; },
    __wbindgen_free(ptr, size, align) { calls.push([ptr, size, align]); },
  }), /test helper stopped/);
  assert.deepEqual(calls, [[8368, 16], [1024, 8368, 16]]);
  const deltas = [];
  await assert.rejects(qualifyAbi({
    ...wasm,
    __wbindgen_add_to_stack_pointer(bytes) { deltas.push(bytes); return 1024; },
  }), /test helper stopped/);
  assert.deepEqual(deltas, [-8368, 8368]);
  await assert.rejects(qualifyAbi(wasm), /scratch allocation/);
}

// An engine that does not load reports request 0, also for a run that waits for
// it, so that the page never takes it for a crash in that run. An error in a run
// of a loaded engine keeps the number of the run.
{
  const assets = "function executableAsset(name) {";
  assert.equal(worker.split(assets).length, 2);
  const needed = [...worker.matchAll(/typeof module\.(\w+) !== "function"/g)].map(([, name]) => name);
  const engine = [...needed.map((name) => `export const ${name} = () => {};`),
    "export default async () => ({});"].join("\n");
  const start = async (loader) => {
    const posted = [];
    let onMessage;
    globalThis.self = { addEventListener(type, listener) { onMessage = listener; } };
    globalThis.postMessage = (message) => posted.push(message);
    const files = { "wasm-loader.js": loader, "rspice-ui-worker.js": engine };
    const script = worker.replace("import.meta.url", '"https://rspice.test/simulation-worker.js"')
      .replace(assets, () => `${assets}
        const file = ${JSON.stringify(files)}[name];
        if (file) return new URL("data:text/javascript," + encodeURIComponent(file));`)
      .replace("new URL(path, import.meta.url)", "new URL(path, workerUrl)");
    await import("data:text/javascript;base64," + Buffer.from(script).toString("base64"));
    onMessage({ data: { type: "run", id: 7, request: {} } });
    for (let wait = 0; wait < 400 && posted.length < 2; wait += 1) {
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    return posted.filter(({ type }) => type === "error").map(({ id, error }) => `${id}: ${error}`);
  };
  const failed = await start('export const loadWasm = async () => { throw new Error("503"); };');
  assert.equal(failed.length, 2);
  for (const error of failed) assert.match(error, /^0: .*503/);
  const refused = await start("export const loadWasm = async () => null;");
  assert.equal(refused.length, 1);
  assert.match(refused[0], /^7: .*request transport/);
}
