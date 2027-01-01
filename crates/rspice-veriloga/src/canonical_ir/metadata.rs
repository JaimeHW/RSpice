//! Provenance metadata and the reproducible digest used to stamp it.
//!
//! [`CanonicalMetadata`] records which source package a model was compiled
//! from; [`StableDigest`] provides the compact reproducible digest historically
//! exposed by compiled model descriptors. Security-sensitive source identity
//! is recorded independently as a full BLAKE3 digest.

use serde::{Deserialize, Serialize};
use smol_str::SmolStr;

/// Canonical HIR/MIR artifact version emitted and accepted by this build.
///
/// This is a hard compatibility boundary: caches and external backends must
/// never deserialize a structurally different artifact merely because its HIR
/// and metadata happen to repeat the same stale version number.
///
/// Version 185 marks a net of a SystemVerilog real nettype
/// (`DigitalSignal::nettype`, IEEE 1800-2017 section 6.6.7) apart from a
/// Verilog-AMS `wreal`, so that a `wreal_resolution` and the sealed runtime
/// never treat the two alike: the nettype net keeps its one driver. Earlier
/// artifacts had no such nets.
///
/// Version 184 computes a `$setuphold`'s and `$recrem`'s delayed signal
/// delays across every check naming the same delayed nets
/// (`DigitalTimingCheck::delays`, `limits_inconsistent`), and carries their
/// timestamp and timecheck conditions (`timestamp_condition`,
/// `timecheck_condition`). A condition reads any discrete signal's least
/// significant bit, not only a one-bit signal's. Earlier artifacts refused a
/// delayed net named twice, both conditions and wider ones, and left the
/// host to derive one check's delays from its own limits.
///
/// Version 183 records where each digital signal was declared
/// (`DigitalSignal::origin`), as version 172 did for processes: the file and
/// line behind an `` `include ``, and on a replay the line the artifact's own
/// plan gave the span's offset. The digital plan identity covers it. Earlier
/// artifacts carry no declaration lines and must be rebuilt.
///
/// Version 182 lets HDL code reach values inside the deck's hierarchy. A
/// discrete read may name a deck node or branch by its absolute path
/// (`DigitalAnalogProbeTarget::External`, `$cds_get_analog_value`), and a
/// module may bind a local net to a deck node in `analog initial`
/// (`HirModel::node_aliases`, `$analog_node_alias`/`$analog_port_alias`),
/// which makes the net a hidden trailing terminal. Earlier artifacts refused
/// all three calls, and would read an absent alias table as none.
///
/// Version 181 lowers the timing checks of `specify` blocks
/// (`DigitalDelayPlan::checks`) and the module paths that delay their
/// delayed signals. Earlier artifacts refused timing checks, and would
/// default an absent table to none.
///
/// Version 180 lowers the module path delays of `specify` blocks
/// (`DigitalDelayPlan::paths`), which the digital plan identity covers.
/// Earlier artifacts refused `specify`.
///
/// Version 178's digital plan identity covers the net types and drive
/// strengths (`CanonicalDigitalPlan::strength`). Earlier identities left them
/// out, so two plans differing only there shared one identity. Version 178
/// also lowers delays on continuous assignments, gates and nets
/// (`CanonicalDigitalPlan::delays`), which the identity covers too. Earlier
/// artifacts refused those sources.
///
/// Version 177 carries the SPICE leaves a design instantiates
/// (`HirModel::external_leaves`) and the discrete ports it links on circuit
/// nodes (`HirModel::hoisted_ports`). An earlier artifact has neither, so a
/// host would build the design without its leaves and leave those ports
/// unlinked.
///
/// Version 176 carries a port's `supplySensitivity` and `groundSensitivity`
/// attributes (`HirPort::supply_sensitivity`, `HirPort::ground_sensitivity`),
/// which bind the converter on that port to a net. Earlier artifacts dropped
/// them, so a converter would convert against the deck's supply instead.
///
/// Version 175 lowers `trireg` nets: a typed net may be a charge storage net
/// with a charge strength and a decay time (`DigitalNetType::Trireg`).
/// Earlier artifacts refused those sources.
///
/// Version 173 lowers the bidirectional switches: a gated driver of the
/// strength table may be one direction of a `tran` (`DigitalGateKind::Tran`).
/// Earlier artifacts refused those sources.
///
/// Version 172 records where each digital process was written
/// (`CfgDigitalProcess::origin`), which a diagnostic naming the process
/// prints. Earlier artifacts carry no process origins and must be rebuilt.
///
/// Version 171 lowers the three-state gates and MOS switches: the strength
/// table's gated drivers and a driver write's enable. Earlier artifacts refused
/// these primitives and carry neither.
///
/// Version 170 lowers drive strengths and the IEEE 1364-2005 section 4.6 net
/// types: the plan's strength table and a call site's whole-net operands.
/// Earlier artifacts refused these sources or dropped the strengths `%v`
/// prints, and must be rebuilt.
///
/// Version 167 lowers `force`/`release` and procedural `assign`/`deassign`:
/// the plan's override table and the `DigitalOverride` node. Earlier
/// artifacts refused every such statement and carry neither.
/// Version 166 lets a source specialization assign a `string` parameter
/// (`ScalarParameterValue::String`). Earlier artifacts refused every string
/// parameter at code generation and cannot carry the assignment.
/// Version 164 lowers digital tasks and functions: the plan's routine table,
/// calls, task enables, routine outputs and automatic frame slots. Earlier
/// artifacts have none of these and refused every routine.
/// Version 163 evaluates a condition snapshot nested in another block only
/// under that block's guards, and holds zero otherwise; earlier artifacts
/// evaluate it on every path, over values the untaken block never wrote.
/// Version 162 reads every discrete value an analog block reads at its left
/// limit during a transient trial, and binds the reads inside analog event
/// bodies to twins sampled at the settled value
/// (`HirModel::discrete_event_reads`); version 161 artifacts carry
/// `discrete_left_limits`, twins for `slew` operands alone.
/// Version 161 keeps every `cross`, `above` and `timer` detector through
/// dead-code elimination, read or not: an event control with an empty body
/// (`@(cross(e));`) asks the stepper for a point at its crossing, and earlier
/// artifacts dropped that detector with the branch it guards.
/// Version 160 lowers an analog `@(posedge d)`/`@(negedge d)` on a discrete
/// signal to a digital edge event (`HirModel::discrete_edges`) where it was a
/// `cross` detector, reads a packed grouping or numeric part-select of 32 bits
/// or more as a real where it was refused, carries analog-owned integer
/// output ports (`HirModel::analog_drivers`), and reads a `slew` operand's
/// discrete values at their left limit (`HirModel::discrete_left_limits`).
/// Version 159 gives the digital plan a system-call site table, `%m` scopes
/// and observer functions, four process value kinds (system task, system
/// function, call output, pure function), and relocates sites and renames
/// scope roots on link; plan content identities change for every digital plan.
/// Version 158 retains formal ports, typed port directions, and parameter units,
/// descriptions and dependent-bound text for the runtime ABI.
/// Version 157 enforces array replacement on externally specialized root sizes.
/// Version 156 retains private readonly arrays and hierarchical numeric array values.
/// Version 155 binds automatically inserted connect bodies in their upper context.
/// Version 154 binds upward and absolute references in concrete selected occurrences.
/// Version 153 binds explicit hierarchical unnamed branches and contribution restrictions.
/// Version 152 binds descendant physical references to shared occurrence storage.
/// Version 148 preserves generated analog order and directly nested scope identities.
/// Version 147 elaborates generated local storage, constants, branches and analog bodies.
/// Version 146 normalizes explicitly continuous wire storage before shape elaboration.
/// Version 145 materializes scoped implicit nets and retains default_nettype policy.
/// Version 144 resolves structural wires into their inherited continuous domain.
/// Version 143 resolves inherited digital-net disciplines before selecting converters.
/// Version 142 validates port discipline compatibility and retains local branch natures.
/// Version 141 resolves structural concatenations before real-net port lowering.
/// Version 140 resolves connected wire/tri net types per concrete HDL occurrence.
/// Version 139 resolves conservative array coordinates and ranged grounds before lowering.
/// Version 138 binds real bus shapes and formal views through original resolved drivers.
/// Version 137 retains transitive real-net aliases through linking and execution.
/// Version 136 retains inline discrete disciplines and discipline-first typed ports.
/// Version 135 binds real-net array elements and scalar ports to shared signal identities.
/// Version 132 retains computed mixed-input operands and physical converter bit ownership.
/// Version 131 preserves local packed bounds and signedness across whole-net ports.
/// Version 125 preserves physical vector lanes and their elaboration dependencies.
/// Version 124 retains source assignments and hierarchy for configuration replay.
/// Version 123 retains explicit connection libraries and selected blocks for replay.
/// Version 122 materializes selected connect bodies inside typed HDL hierarchy.
/// Version 121 emits numeric parameter arrays through the generated Rust backend.
/// Version 120 initializes read-only numeric parameter arrays for shared execution.
/// Version 119 specializes array, packed, and structural hierarchy overrides together.
/// Version 118 expands bounded, parameter-specialized variable array patterns.
/// Version 117 retains atomic aggregate analog assignment occurrence groups.
/// Version 116 lowers whole-array values with complete RHS capture and declared direction.
/// Version 115 adds ordered analog counter effects to executable control flow.
/// Version 114 retains continuous array shapes, coordinates, and shaped analog probe groups.
/// Version 113 retains multidimensional digital array shapes and checked coordinate operations.
/// Version 107 retains event-assigned analog reads and continuous-driver dependencies.
/// Version 106 binds analog event occurrence probes to private digital signals.
/// Version 105 binds relocated mixed-hierarchy numeric inputs to explicit digital signals.
/// Version 104 preserves RHS signedness when initializing integer parameters.
/// Version 103 guards scalar dependencies of compiled digital behavior and numeric array shapes.
/// Version 102 guards supplied-state dependencies of elaborated structure.
/// Version 101 retains supplied-state identity for exact elaboration parameters.
/// Version 100 specializes analog-child scalar parameters before hierarchy flattening.
/// Version 99 preserves packed parameter declarations and elaboration-bound inputs.
/// Version 98 infers native scalar parameter types from final assignment values.
/// Version 97 preserves interleaved parameter/localparam declaration dependencies.
/// Version 96 retains exact private localparams through analog and digital hierarchy.
/// Version 95 closes dependent defaults over immutable exact parameter values.
/// Version 94 retains exact packed elaboration parameters outside numeric runtime slots.
/// Version 93 retains packed operand evaluation before real conversion in dependent defaults.
/// Version 92 evaluates replication operands once, including zero-count operands,
/// and uses iterative concatenation and selection lowering.
/// Version 91 represents real unary negation as exact sign inversion.
/// Version 90 short-circuits logical expressions in the discrete domain.
/// Version 89 sizes comparison operands before evaluating their arithmetic.
/// Version 88 shares typed closed scalar parameter/default evaluation across domains.
/// Version 87 specializes digital child parameters and uses typed generate constants.
/// Version 86 gives process-local arrays scoped, scheduler-visible element storage.
/// Version 85 adds exact digital integer power and corrects power associativity.
/// Version 84 binds static local initializers in complete lexical scopes and source order.
/// Version 83 gives observed and deferred process locals shared signal storage.
/// Version 82 adds pure four-state packed updates for process-local writes.
/// Version 81 validates analog packed shapes and fixed write targets/types.
/// Version 80 captures dynamic bit writes and authored packed write bounds.
/// Version 79 admits constant clipped selections of digital vectors and integers.
/// Version 78 validates packed selection widths, directions and integral types before lowering.
/// Version 77 preserves analog integer packed-read ranges and indexed probes.
/// Version 76 folds digital select bounds with typed exact expression semantics.
/// Version 75 retains dynamic packed selectors and encoded known-bit chunks.
/// Version 74 binds packed discrete selections before analog numeric conversion.
/// Version 73 adds packed array-element selects and captures partial write targets.
/// Version 72 adds checked indexed reads of immutable projected input arrays.
/// Version 71 shares one selector for each discrete value/validity array read.
/// Version 70 checks discrete-input validity at executed analog reads.
/// Version 69 adds discrete array cells and runtime-indexed read/write operations.
/// Version 68 recompiles array shapes/constant indices without float narrowing.
/// Version 67 retains runtime-indexed analog array reads in digital plans.
/// Version 66 carries typed numeric declaration initialization in digital storage.
/// Version 65 preserves table derivative payloads until final division.
/// Version 64 defines exact mixed input/timing absdelay derivative actions.
/// Version 63 bounds recursive derivatives with guarded parameter-range expansion.
/// Version 62 keeps inlined analog-function storage in the private namespace.
/// Version 61 resolves typed digital parameter values before process lowering.
/// Version 60 adds checked runtime-index selection to canonical SSA.
/// Version 59 retains procedural entry inputs and zero-seeded derivative lifetimes.
/// Version 58 retains per-site DDT candidate derivatives and checked companion arithmetic.
/// Version 57 preserves integer ownership and cross-domain signedness.
/// Version 56 retains typed analog-owned-variable reads in digital plans.
/// Version 55 retains typed node and named-branch probes in digital plans.
/// Version 54 recompiles eager four-state conditionals with branch-controlled evaluation.
/// Version 53 preserves control flow in independently observed digital expressions.
/// Version 52 retains numeric real/integer conversions in digital CFGs.
/// Version 51 retains indirect-equation absolute tolerances.
/// Version 50 validates and retains nature inheritance and physical declaration closures.
/// Version 49 exposes indirect source activation to runtime topology guards.
/// Version 48 validates indirect constraint controls, left sides, and uniqueness.
/// Version 47 retains normalized repeat counts and repeated event subscriptions.
/// Version 46 executes computed event expressions and runtime bit indices.
/// Version 45 rejects direct/indirect source conflicts across parallel branches.
/// Version 44 retains ordered switch-branch source kinds and accepted mode state.
/// Version 43 retains event-controlled nonblocking capture subscriptions.
/// Version 42 captures delayed nonblocking writes independently of their process.
/// Version 41 evaluates procedural delay expressions in their activation.
/// Version 40 adds digital clock queries and exact wide digital expressions.
/// Version 39 links each contribution to its shared physical branch unknown.
/// Version 38 resolves declaration-owned time queries before hierarchy flattening.
/// Version 37 retains module time scales and resolved digital delay ticks.
/// Version 36 resolves ground qualifiers and disciplines before allocating solver nodes.
/// Version 35 retains potential branch identities and a shared contribution direction.
/// Version 34 preserves module-local branches, nested port flows, and coincident-probe derivatives.
/// Version 33 retains the active connection source closure for every runtime transport.
/// Version 32 combines authenticated mixed parameter source and discrete analog state inputs
/// with the simultaneous flow-source probe equations introduced independently in version 31.
/// Version 31 gives flow-source probes simultaneous solver equations.
/// Version 30 distinguishes transient discontinuities from Newton convergence hints.
/// Version 29 retains control tasks in structured HIR and resets them before runtime loops.
/// Version 28 gives implicit integrators feedback-determined solver unknowns.
/// Version 27 protects scalar and packed derivative quotients against intermediate range loss.
/// Version 26 adds numerical value selection to the serialized CFG vocabulary.
/// Version 25 retains the primal validation dependency of symbolic derivatives.
/// Version 24 retains signed integer arithmetic before real conversion.
/// Earlier artifacts erased these operator types and must be recompiled.
/// Version 23 separates global-event analysis filters from phase-sensitive
/// analysis queries. Old filters cannot be recovered from lowered expressions.
/// Version 22 rejects analog $fatal, $stop, and initialization $error before
/// folding; earlier artifacts may have irrecoverably discarded those calls.
/// Version 21 separates declaration and analog initialization from Newton evaluation.
/// Version 20 retains ordered analog task calls and their source/phase metadata.
/// Version 19 rejects unrepresentable digital select and delay constants instead
/// of clamping them. Earlier artifacts must be rebuilt from source. Version 18
/// fixed constant integer comparisons; version 17 fixed digital range arithmetic.
/// Version 186 ties to ground an internal node that no contribution reaches.
/// Version 187 records which module variables are operating-point outputs.
/// Version 189 records where the analog code reads each discrete value
/// (`HirModel::discrete_reads`: the signal, the read's span and the file and
/// line it is written on), which a refusal of a read that found `x` or `z`
/// names. On a replay a read is placed where the artifact placed its span's
/// offset. Earlier artifacts carry no read lines and must be rebuilt.
/// Version 190 records the switch branches a card's potential-mode short
/// merges at setup (`HirModel::switch_shorts`). An earlier artifact carries no
/// shorts and would keep every such branch as an unknown, so it must be rebuilt.
/// Version 191 records the signals and scopes a digital plan names in another
/// top-level module (`CanonicalDigitalPlan::external_signals` and
/// `external_scopes`), which linking the roots joins, and the order a
/// discrete testbench starts its processes (`start_order`). An earlier
/// artifact refused such a name and starts a parent before its children.
/// Version 192 records the routines a digital plan calls in another top-level
/// module (`CanonicalDigitalPlan::external_routines`), which linking the roots
/// binds. An earlier artifact refused such a call.
/// Version 193 records generate blocks as scopes of their own kind, the ports
/// a port connection joined to another scope's net
/// (`CanonicalDigitalPlan::signal_aliases`), and a reference argument naming
/// such a port. An earlier artifact named neither.
/// Version 194 records a dumping design's parameters, local parameters and
/// generate loop indices with their values, by scope
/// (`CanonicalDigitalPlan::dump_parameters`). An earlier artifact's dump
/// listed none.
/// Version 195 marks a named event's storage (`DigitalSignal::event`), which
/// a value change dump declares as an `event`. An earlier artifact's dump
/// declared it as a `reg`.
/// Version 196 carries a hoisted discrete port's discipline
/// (`HirHoistedPort::discipline`), which selects the connect statement that
/// converts it at its circuit node. An earlier artifact selected every one
/// as `logic`.
/// Version 197 carries a connect module's driver access (Verilog-AMS LRM 2.4
/// section 9.22): [`CfgValueKind::DigitalDriverQuery`](super::cfg::CfgValueKind::DigitalDriverQuery)
/// and the plan's `driver_updates`. An earlier artifact refused both.
/// Version 198 carries the module's `` `default_discipline ``
/// (`HirModel::default_discipline`), which a deck-level discrete port that
/// declares no discipline converts as, and gives a hoisted port with no
/// declared discipline its module's default. An earlier artifact converted
/// every such port as `logic`.
/// Version 199 records the digital event an analog event control waits on as
/// an [`AnalogDigitalEvent`](super::digital::AnalogDigitalEvent)
/// (`HirDiscreteEdge::edge`), which adds a change of the signal's value
/// (`@(d)`). An earlier artifact compiled a bare `@(d)` as `cross(d)`.
/// Version 200 carries the nets a hoisted discrete port's `supplySensitivity`
/// and `groundSensitivity` attributes name (`HirHoistedPort::supply_sensitivity`),
/// so a port inside a design converts at its own supply. An earlier artifact
/// converted it at the deck's.
/// Version 201 reads `$vt(T)`'s k/q from the instance
/// (`CfgValueKind::ThermalVoltagePerKelvin`), the pair the run's dialect gives
/// Verilog-A. An earlier artifact folded CODATA 2018's in as a constant.
/// Version 202 records the origin of compiler-generated digital storage
/// so a scope dump can keep every user-declared identifier.
/// Version 203 records the array and evaluated index of a `$dumpvars` word.
/// Version 204 preserves unions and excluded intervals in numeric parameter ranges.
/// Version 205 binds instance names and retains dynamic string task operands.
/// Version 206 adds SDF task sites and their elaborated timing endpoints.
/// Version 207 adds the four-state real net domain.
/// Version 208 binds computed digital event expressions to analog event flags.
/// Version 209 invalidates programs with stale analog control flow,
/// function bodies and derivative rules.
/// Version 210 records AC excitation quadrature by process ID in HIR.
/// Version 211 adds digital real Abs, Min and Max and preserves integral call operands.
/// Version 212 reserves digital scheduling metadata for runtime transition delays.
/// Version 213 separates standalone IEEE keyword and parameter semantics,
/// expands packed widths and updates digital elaboration and binding.
/// Version 215 adds indexed activation slots for automatic arrays.
/// Version 216 retains generated file-open calls, modes and name selectors.
/// Version 217 adds expm1 and ln1p in continuous and discrete expressions.
/// Version 218 scopes discrete captures to their event controls and
/// corrects conditional types, setup, probe and derivative semantics.
/// Version 219 adds the exact real remainder quotient to differentiated code
/// and revises integer call typing and parameter reachability.
/// Version 220 retains signed driver indices, parent-scope parameter arithmetic,
/// packed expression widths and guards for overwritten derivative operands.
/// Version 221 preserves sampled real array types, reaching array definitions,
/// strict parameter setup and guarded and scaled derivative semantics.
/// Version 222 preserves locally constant expressions and indexed derivative guards.
/// Version 223 distinguishes internal slots and retains scaled and guarded partials.
/// Version 224 preserves static block state and cancellation in shared derivatives.
/// Version 225 preserves named storage across unrolling and resets function locals per call.
/// Version 226 preserves the full unsigned tick range of digital delays.
/// Version 227 records overrides that require rebuilding materialized array elements.
/// Version 228 adds typed routine frames, qualified decision reports
/// and four-state bit queries to the digital plan.
/// Version 229 adds immediate coverage observations and final procedures.
/// Version 230 marks readbacks and products of frequency-dependent tangents.
/// Version 231 records packed struct and union layouts and logical source sites.
/// Version 232 tracks driven AC poles and both terms of tiny quotient derivatives.
/// Version 235 includes packed word layouts, indexed origins and interface bindings.
/// Version 236 records integral user-defined net storage and port bindings.
/// Version 237 binds packed coordinates and routine defaults in their lexical scopes.
/// Version 238 stores typed integral nettype resolvers and their driver reads.
/// Version 239 preserves local array dimensions and packed slice query bounds.
/// Version 240 stores nominal record layouts and the typed fields of resolution drivers.
/// Version 241 encodes bounded clocked properties and sampled signal programs.
/// Version 242 records clocking events and the skew of each sampled input.
/// Version 243 records typed synchronous drives and their resolved output skew.
/// Version 244 bounds dynamic row origins relative to their containing packed field.
/// Version 245 represents declaration-ordered next and prev on enumerated data.
/// Version 246 adds shortreal bit conversions to digital pure functions.
/// Version 247 keeps one history per nested analog filter and preserves
/// transition and sampled filter operands in logical expressions.
/// Version 248 pairs indexed assignment histories in canonical index/value order.
/// Version 249 stores wide sign extensions, repetitions and reductions as single digital operations.
/// Version 250 types the variables an analog system call assigns and lists every argument a string variable supplies.
/// Version 251 names the module occurrence that makes each analog system call.
/// Version 252 names the module occurrence that makes each analog task call.
/// Version 253 lists what each `$simprobe` can ask for and the variables of every module placed inside another.
/// Version 254 preserves the exact HDL names of converter supply ports.
/// Version 255 retains enum types for non-ANSI routine parameters and results.
/// Version 256 checks explicit and named loop variable types.
/// Version 257 samples incoming timer enables before replaying deferred events.
/// Version 258 preserves omitted event argument slots during lowering.
/// Version 259 checks enum identity across unpacked array assignments.
/// Version 260 preserves enum identity for packed aggregate fields.
/// Version 261 merges non-ANSI port signing for type queries and storage.
/// Version 262 checks split port shapes against declared storage and source bounds.
/// Version 263 preserves the signed width of exact parameters in analog expressions.
/// Version 264 checks analog event operands in the selected language profile.
/// Version 265 validates SystemVerilog closing labels against opening names.
/// Version 266 applies destination widths while closing packed overrides.
/// Version 267 specializes converter bodies with typed and positional overrides.
/// Version 268 runs SystemVerilog static initializers before procedural and continuous activity.
/// Version 269 checks SystemVerilog primitive closing names.
/// Version 270 binds required SystemVerilog parameters before specializing each instance.
/// Version 271 preserves zero-tolerance timer deadlines and their source argument identity.
/// Version 272 reports selected SystemVerilog elaboration tasks before time zero.
/// Version 273 preserves active elaboration guards on rejected instance shapes.
/// Version 274 checks stateful detector placement before lowering.
/// Version 275 refines crossings before sampling live enable and direction controls.
/// Version 276 binds mixed timer and detector controls to incoming digital samples.
/// Version 277 evaluates live four-state disable expressions on wrapped properties.
/// Version 278 preserves explicit timer tolerance sites in serialized bytecode.
/// Version 279 retains two-state parameter domains on invalid bit selects.
/// Version 280 rejects built-in SystemVerilog nets with real data at their declaration.
/// Version 281 identifies each immediate assertion and assumption for outcome reporting.
/// Version 282 propagates explicit nature tolerances through flattened node bindings.
/// Version 283 records affine absdelta enable margins and binding identities.
/// Version 284 checks stateful operations in all analog function declarations.
/// Version 285 binds concurrent assertions to their selected generate scopes.
/// Version 286 preserves simulation checks for concurrent assumptions.
/// Version 287 retains time queries and typed arguments for deferred property diagnostics.
/// Version 288 binds inline genvars before inferring generated implicit nets.
/// Version 289 evaluates typed sampled predicates from preponed signal values.
/// Version 290 lowers chained overlapping assertion gates at the same sample.
/// Version 291 retains whole sampled assertion words across edges and checkpoints.
/// Version 292 tracks bounded assertion repetition across overlapping attempts.
/// Version 293 preserves packed parameter axes through package imports.
/// Version 294 bounds dynamic indexed selections within packed struct parameter elements.
/// Version 295 specializes packed struct rows and hierarchical port widths.
/// Version 296 keeps nested formatted strings separate from literal formats.
/// Version 297 resolves named casts against types in the declaring package.
/// Version 298 specializes packed records and enum fields in package routines.
/// Version 299 binds per-type default disciplines after numeric port specialization.
/// Version 300 carries typed real and integer analog outputs in one event group.
/// Version 301 excludes anonymous non-ANSI positions from wildcard connections.
/// Version 302 retains nominal enum identity across hierarchical references.
/// Version 303 distinguishes zero-time void functions from tasks in digital calls.
/// Version 304 resolves indexed interfaces through generated modport bindings.
/// Version 305 keeps unknown fixed selectors outside storage in Icarus mode.
/// Version 306 recognizes binary NAND and NOR under Icarus extensions.
/// Version 307 binds clocking events and signals through interface modports.
/// Version 308 checks nested comments in active Icarus source.
/// Version 309 retains semantic options and recursion limits when specializing instances.
/// Version 310 classifies invalid casts and implicit nets as language errors.
/// Version 311 ignores out-of-range constant packed-array writes without changing neighbors.
/// Version 312 keys opt-in Icarus arithmetic widths on untyped parameters.
/// Version 313 retains Icarus warnings for inert waits and empty event sets.
/// Version 314 lowers named events as individually addressable array elements.
/// Version 315 distinguishes invalid primitive and generate forms from unsupported syntax.
/// Version 316 folds integral $clog2 operands before conversion to numeric storage.
/// Version 317 keys Icarus single-driver real nets separately from width and syntax extensions.
/// Version 318 preserves the clock and synchronization mode of cycle delays and output drives.
/// Version 319 tracks explicit integration tolerances by canonical operator site and instance.
/// Version 320 binds static interface arrays and modport views in declaration order.
/// Version 321 shares mutable package storage across root instances and runs each initializer once.
pub const CANONICAL_IR_SCHEMA_VERSION: u32 = 321;

/// Collision-resistant identity of one exact preprocessed source closure.
pub fn source_identity(source_text: &str) -> String {
    blake3::hash(source_text.as_bytes()).to_hex().to_string()
}

pub(crate) fn is_source_identity(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Stable deterministic digest for canonical IR metadata.
///
/// This uses a fixed 64-bit FNV-1a-style hash to make metadata reproducible
/// across runs and platforms. It is not a cryptographic digest and must not be
/// used for trust, authentication, or collision-resistant identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StableDigest(u64);

impl StableDigest {
    pub fn from_text(text: &str) -> Self {
        let mut digest = Self(0xcbf29ce484222325);
        digest.append(text);
        digest
    }

    /// Continue with `text`: the digest of all the text taken so far, however
    /// it was divided.
    pub(crate) fn append(&mut self, text: &str) {
        for byte in text.as_bytes() {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }

    pub fn as_hex(self) -> String {
        format!("{:016x}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalMetadata {
    pub schema_version: u32,
    /// Stable logical identity of the root source document.
    ///
    /// File-backed compilation stores a portable path relative to the first
    /// configured include root containing the file, or just the file name for
    /// a standalone source. Physical paths remain file-API dependency and
    /// diagnostic data and are intentionally excluded from canonical identity.
    pub source_package: SmolStr,
    pub source_digest: SmolStr,
    /// Full BLAKE3 identity of the exact preprocessed source closure.
    pub source_identity: SmolStr,
    pub compiler_version: SmolStr,
    pub feature_flags: Vec<SmolStr>,
}

impl CanonicalMetadata {
    pub(crate) const TERMINAL_CHARGES: &'static str = "terminal-charges-v1";

    /// Compact-model terminal routing applies only when explicitly selected.
    pub(crate) fn terminal_charges(&self) -> bool {
        self.feature_flags
            .iter()
            .any(|flag| flag == Self::TERMINAL_CHARGES)
    }

    /// Older artifacts always used basic discipline resolution.
    pub fn discipline_resolution(&self) -> crate::connect::ResolutionMode {
        use crate::connect::ResolutionMode;
        if self
            .feature_flags
            .iter()
            .any(|flag| flag == ResolutionMode::DETAIL_FLAG)
        {
            ResolutionMode::Detail
        } else {
            ResolutionMode::Basic
        }
    }

    /// Earlier artifacts carry no flag and always use the legacy tangent.
    pub fn limexp_mode(&self) -> crate::LimexpMode {
        if self
            .feature_flags
            .iter()
            .any(|flag| flag == "limexp-strict-v1")
        {
            crate::LimexpMode::Strict
        } else {
            crate::LimexpMode::Legacy
        }
    }

    pub fn for_source(source_package: impl Into<SmolStr>, source_text: &str) -> Self {
        Self {
            schema_version: CANONICAL_IR_SCHEMA_VERSION,
            source_package: source_package.into(),
            source_digest: StableDigest::from_text(source_text).as_hex().into(),
            source_identity: source_identity(source_text).into(),
            compiler_version: env!("CARGO_PKG_VERSION").into(),
            feature_flags: Vec::new(),
        }
    }
}
