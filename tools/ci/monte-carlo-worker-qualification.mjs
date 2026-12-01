// A small real-worker scenario: a deck's own Monte Carlo study runs in the
// shipping worker, an older request transport is refused, and a second
// worker draws the same trials.
const workerUrl = new URL(new URL(location.href).searchParams.get("worker"), location.href);
if (workerUrl.origin !== location.origin) throw new Error("Worker must use this origin");
const workers = new Set();
const assert = (condition, message) => { if (!condition) throw new Error(message); };
const json = value => JSON.stringify(value, (_, item) => typeof item === "bigint" ? item.toString() : item);
const deck = "Browser checkpoint\n.param r=1k\nV1 in 0 1\nR1 in out {r}\nR2 out 0 1k\n.mc 6 uniform 0.2 seed 37\n.end\n";
// The worker transport revisions and the shipping default execution resource
// policy. rspice-simulation's worker-contract tests pin these to the Rust
// contract (`worker_protocol.rs`, `ResourceLimits::default()`).
const REQUEST_PROTOCOL = 51;
const RESPONSE_PROTOCOL = 40;
const EXECUTION_LIMITS = {
  "max_netlist_bytes": 67108864, "max_netlist_lines": 2000000,
  "max_expanded_source_bytes": 268435456, "max_dependency_source_bytes": 268435456,
  "max_external_data_bytes": 268435456, "max_external_data_values": 25000000,
  "max_shared_cache_bytes": 536870912, "max_include_depth": 64, "max_hierarchy_depth": 100,
  "max_flattened_elements": 250000, "max_circuit_nodes": 250000, "max_matrix_unknowns": 250000,
  "max_result_values": 25000000,
  "max_transport_history_bytes": 268435456, "max_mixed_interval_events": 1000000,
  "max_parallel_workers": 64, "max_batch_runs": 10000
};

async function openWorker() {
  const worker = new Worker(workerUrl, {type: "module"});
  workers.add(worker);
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Worker startup timed out")), 90000);
    worker.onerror = event => { clearTimeout(timer); reject(new Error(event.message)); };
    worker.onmessage = ({data}) => {
      if (data.type === "ready") { clearTimeout(timer); resolve(); }
      if (data.type === "error") { clearTimeout(timer); reject(new Error(data.error)); }
    };
  });
  return worker;
}

function request(id, bins, source = deck) {
  return {
    protocolVersion: REQUEST_PROTOCOL,
    request: {
      request: {
        execution_limits: EXECUTION_LIMITS,
        id, request: {Spec: {spec: {MonteCarlo: {variation_source: "parameter_tolerance", params: []}},
          options: {mc_histogram_bins: bins}}},
        netlist: source, source_path: null,
        project_veriloga_runtimes: {runtimes: [], connections: []},
      },
      dependency_metadata: '{"snapshot_digest":null,"bindings":[],"artifacts":[]}',
      dependency_buffer_count: 0,
    },
    buffers: [], byteBuffers: [],
  };
}

function run(worker, packet) {
  const id = packet.request.request.id;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`Run ${id} timed out`)), 30000);
    const finish = result => { clearTimeout(timer); resolve(result); };
    worker.onerror = event => { clearTimeout(timer); reject(new Error(event.message)); };
    worker.onmessage = ({data}) => {
      try {
        assert(Number(data.id) === id, `Run ${id} received a different request identity`);
        if (data.type === "result") {
          assert(data.response.protocolVersion === RESPONSE_PROTOCOL, "Unexpected response protocol");
          assert(Number(data.response.response.id) === id, "Nested response identity differs");
          finish({outcome: data.response.response.outcome});
        } else if (data.type === "error") {
          finish({error: data.error});
        }
      } catch (error) { clearTimeout(timer); reject(error); }
    };
    worker.postMessage({type: "run", id, request: packet});
  });
}

function population(run) {
  const value = run.outcome?.Success?.Inline?.MonteCarlo;
  assert(value, `Worker did not return Monte Carlo success: ${json(run)}`);
  assert(Number(value.runs_completed) === 6 && Number(value.num_failures) === 0,
    `Incomplete trial population: ${json([value.runs_completed, value.num_failures])}`);
  assert(value.member_measurements.length === 6, "Lost per-trial evidence");
  return value;
}

async function qualify() {
  const first = await openWorker();
  const incompatible = request(7, 3);
  incompatible.protocolVersion -= 1;
  const rejected = await run(first, incompatible);
  assert(rejected.error?.includes("request transport"),
    "Worker accepted an incompatible request protocol");
  const drawn = population(await run(first, request(1, 5)));
  const varying = drawn.variables.find(value => value.name.toLowerCase() === "v(out)");
  assert(varying?.histogram.length === 5 && varying.max > varying.min,
    "The histogram configuration did not reach the result");

  const second = await openWorker();
  assert(json(population(await run(second, request(2, 5)))) === json(drawn),
    "A second worker drew different trials");
  const changed = population(await run(second, request(3, 5, deck.replace("R2 out 0 1k", "R2 out 0 2k"))));
  assert(changed.variables.find(value => value.name.toLowerCase() === "v(out)")?.mean !== varying.mean,
    "A changed circuit returned the same population");
  return {status: "passed", trials: 6, histogramBins: varying.histogram.length,
    reproducedInSecondWorker: true, changedCircuitChangedPopulation: true,
    refusedIncompatibleProtocol: true};
}

let verdict;
try { verdict = await qualify(); }
catch (error) { verdict = {status: "failed", error: error.stack || String(error)}; }
finally { for (const worker of workers) worker.terminate(); }
document.body.textContent = json(verdict);
await fetch("/mc-verdict", {method: "POST", headers: {"Content-Type": "application/json"},
  body: json(verdict)});
