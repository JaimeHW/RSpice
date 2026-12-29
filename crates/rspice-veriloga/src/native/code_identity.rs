//! Machine-code identity census over the shipped Verilog-A model set.
//!
//! The block model is meant to change nothing about what a single-block
//! program compiles to. This census makes that measurable rather than
//! argued: it compiles every shipped module through the production x64 path
//! and digests the published image, so the same run on any two revisions
//! either produces the same census digest or names the model that moved.
//!
//! It is `#[ignore]`d because compiling the whole compact-model census is
//! release-qualification work, not a per-commit gate. Run it on a System V
//! x86-64 host with `--release --features native -- --ignored --nocapture`.

use std::path::PathBuf;

use super::census_models::{SHIPPED_CENSUS_MODELS, shipped_census_models};

/// The combined machine-code digest of the shipped corpus.
///
/// # This is a drift detector, not a proof
///
/// Nothing about this number says the emitted code is *correct*. What it says
/// is that the code emitted for the shipped corpus is the same code as when it
/// was last measured, so a change that was supposed to be a refactor and moved
/// a byte says so here instead of in a customer's transient.
///
/// # Where it is measured
///
/// On System V x86-64, by the nightly's Verilog-A job, which is the one run
/// that executes this test. The JIT emits host-ABI code
/// (`x64/calling_convention.rs`): Win64 passes arguments in other registers,
/// reserves a 32-byte shadow space and saves a different XMM set, so a Windows
/// build would digest different bytes; the census is compiled out there. A
/// re-baseline reads the value from the `census_digest=` line of that job's
/// log, beside the per-module lines.
///
/// `8cf0bc72…` below was measured on Windows and never matched a Linux run
/// (09-08: `4eed74c6…`). `8ca45741…` is the System V census of `4f5e791a9`,
/// read twice from nightly 40250982234 with all 43 module digests identical
/// between the attempts. Every module differs from the Windows value by the
/// ABI alone, so that is the attribution for this move.
///
/// `11fc2b41…` is the census of `e8719cbdcd`, read from nightly 40873100255.
/// Ten modules moved and thirty-three are digest identical. The four VBIC
/// 1.3 modules moved at `0b4a5360f4`, whose directory profile defines
/// `__NGSPICE__` and so compiles `vbic_1p3.va`'s `$limit pnjlim` branch
/// (`vbic13_4t` 724 to 1,568 helper calls). `asmhemt`, `EPFL_HEMT_10a`,
/// `bsimsoi` 4.7.0 and the three `hisimsoi_va` variants moved at
/// `b7f8dc59ee`, which ties to ground an internal node that no contribution
/// reaches (2 to 8 helper calls each).
///
/// `7e735f56…` is the census of `fc035ddf98`, read from nightly 43597918930,
/// the first run of this test on the sixty-module tree. Seventeen modules are
/// new: the six PSP 102.5.0 builds and the three PSP 103.4.0 builds
/// (`d44cfd5135`), the four Mextram 504.12.1 builds (`f0a5cebbfe`) and BSIM-CMG
/// 107.0.0, 108.0.0, 110.0.0 and 111.2.1 (`32d384cf74`). The nightlies in
/// between name three moves, and every module each one moved is a module its
/// change reaches:
/// - `94680b659e` (nightly 42482275297), which differentiates `limexp` past
///   its threshold, moved the five modules that call `limexp` and no other:
///   `angelov`, `angelov_gan`, `hicumL0va`, `hicumL2va`, `vbic_4T_et_cf`.
/// - `ae6e1d3281` (nightly 42644599855), which starts a `$limit` junction from
///   its critical voltage, moved the four VBIC 1.3 modules, which are the
///   corpus's only `$limit` callers (`vbic13_4t` 410,815 to 514,095 bytes).
/// - `4dba88262d` (nightly 43597918930), in which a switch held in its flow
///   arm injects its retained current on both nodes instead of carrying a
///   private current, moved forty-eight modules. They are exactly the
///   forty-eight whose generated Rust that change rewrote; the other twelve
///   (`EPFL_HEMT_10a`, `JUNCAP200`, BSIM-CMG 107, `ekv3_rf`, `ekv_va`,
///   `mosvar`, `r2_cmc`, `r2_et_cmc` and the four VBIC 1.3 modules) changed
///   only their digest header there, and their census digests did not move.
///
/// `698ab33c…` is the census of `75ec0848f7`, read from nightly 43719595157.
/// Six modules moved and fifty-four are digest identical. The six are the
/// PSP 102.5.0 builds (`PSP102VA`, `PSP102BVA`, `PSP102EVA` and the three
/// `PSPNQS102*VA`), each at the same image size and helper-call count, and they
/// are exactly the modules `a52a720644` reaches: it reads PSP 102.5.0 through
/// `cmc/vacode_102.5.0.patch`, whose one hunk starts `mig` at `1.0e-40` instead
/// of `0.0` (PSP 103.4.0's own initialisation), so one constant in each image
/// changed. Nothing else between `fc035ddf98` and `75ec0848f7` moved a module.
///
/// `d02fe069…` is the census of `8424f74533`, measured from an
/// `x86_64-apple-darwin` build run under Rosetta, which emits the System V
/// image the nightly measures: its thirty-four unmoved modules reproduce
/// nightly 43719595157's per-module digests exactly. Twenty-six modules moved,
/// at two commits, and every module each one moved is a module its change
/// reaches:
/// - `980db0dda8`, in which an analog loop runs until it ends or the run is
///   stopped, moved the twenty-four modules whose images carry a back edge.
///   A back edge used to count its trips against the hundred-thousand limit
///   and call `rspice_native_loop_limit_error` on reaching it; it now counts
///   to a poll of the run's abort hook every 65,536 trips and calls the poll
///   helper there, saving the live value registers around the call. Every one
///   of the twenty-four keeps its helper-call count, one poll call for each
///   limit-error call it replaced. They grew 91,344 bytes in all: 144 each for
///   `bsimbulk`, `ekv3_rf`, `hicumL2va` and the ten PSP 102.5, 103.4 and
///   104.1 builds that move (`PSP102EVA` and `PSPNQS102EVA` keep no back
///   edge and did not); 288 to 304 for `bsimsoi_va`, the 4.7.0 `bsimsoi` and
///   the two `l_utsoi`; 3,056 for `hisimsotb_va`; 5,360 for each
///   `hisimsoi_va`; and 23,056 for each `hisimhv` variant.
/// - `968734c89f`, in which the native postfix plan computes the derivatives
///   of an expanded analog function, moved the two modules that keep the
///   postfix plan: `mvsg_cmc` (1,423,312 to 2,703,968 bytes, 4,671 to 6,570
///   helper calls) and the `BSIM_SOI_100.1.1` `bsimsoi` (7,686,592 to
///   7,875,232 bytes, 13,565 to 13,815 helper calls). The plan used to drop
///   the derivative shadows of a function's output arguments; the code that
///   now computes them is the growth.
///
/// The corpus went from 107,656,654 bytes to 109,217,294.
///
/// `8a79b3a6…` is the census of the change in which a guarded `ddt` whose
/// operand an if/else merges takes the CFG plan, the merge carried as a
/// select. It was measured as `d02fe069…` was, from an `x86_64-apple-darwin`
/// release build under Rosetta. Exactly the two modules that kept the postfix
/// plan for that one refusal moved, and the other fifty-eight are digest
/// identical:
/// - `mvsg_cmc`, 2,703,968 to 1,399,077 bytes and 6,570 to 5,017 helper calls;
/// - the `BSIM_SOI_100.1.1` `bsimsoi`, 7,875,232 to 4,379,985 bytes and
///   13,815 to 9,689 helper calls.
///
/// Both images are now CFG plans, and they shrank the way the rest of the
/// corpus did when it left the postfix plan. The corpus went from 109,217,294
/// bytes to 104,417,156.
///
/// `e7487270…` is the census of `3d1b849a54`, in which a source evaluation's
/// prelude evaluates a `ddx` that only the operating-point report reads
/// without failing the trial on a non-finite operand. It was measured as
/// `8a79b3a6…` was, at that commit and at its parent `dab5104c5d`, each in two
/// processes that gave the same digests. Exactly three modules moved, all at
/// `3d1b849a54`, and the other fifty-seven are digest identical. Each keeps a
/// `$finish` once the census discards output tasks, so each compiles as a
/// source evaluation, and each released check was one `CheckedValue` helper
/// call:
/// - BSIM-CMG 110.0.0 `bsimcmg`, 1,072,260 to 1,068,516 bytes and 2,620 to
///   2,549 helper calls: all 71 of its `ddx`;
/// - `bsimimg` (BSIM-IMG 103.0.0), 967,309 to 964,973 bytes and 2,445 to
///   2,413 helper calls: all 32 of its `ddx`;
/// - `bsimsoi_va` (BSIM-SOI 4.6.1), 956,795 to 955,707 bytes and 1,965 to
///   1,952 helper calls: 13 of its 17 `ddx`. The other four (`B4SOIgm`, both
///   arms of `B4SOIgds`, and `B4SOIgmbs`) feed its thermal noise and keep their
///   checks.
///
/// Nothing else between `3838a01726` and `5b480860de` moved a module: the
/// three are digest identical to `8a79b3a6…`'s at `dab5104c5d`, and the other
/// fifty-seven at `5b480860de`. The corpus went from 104,417,156 bytes to
/// 104,409,988.
///
/// `177152c6…` is the census of `23cdcd6862`, read from nightly 48122207875
/// and identical, module for module, in nightlies 48393589088 (`b759a266a5`)
/// and 48658173475 (`d68dd93a61`). Nightly 47893123719 (`f486649e6e`) still
/// measured `e7487270…` with the 104,409,988 bytes above. All sixty modules
/// moved, at three commits. The attribution was measured with a Win64 census
/// of the same code at every commit between, the ABI gate lifted for the run
/// and nowhere else: its helper-call counts at `f486649e6e` and at
/// `66d0fb2a58` reproduce the two nightlies' for all sixty modules, and helper
/// calls do not depend on the ABI.
/// - `524f95a871` with its follow-up `66d0fb2a58`, in which the current
///   contributions to one branch compile to one equation, moved all sixty.
///   They are one change for the native route: at `524f95a871` alone the
///   census cannot compile `angelov` ("canonical equation 27 is missing
///   leading static-condition guard"), which `66d0fb2a58` mends by keeping a
///   merged equation's guard. Every module now carries fewer equations, so
///   every one makes fewer helper calls: from `r2_cmc` and `r2_et_cmc`, 2
///   each, to `ekv3_rf`, 110 (697 to 587), with the PSP and BSIM-CMG builds
///   at 52 to 60 each. Fifty-nine images shrank; `vbic_4T_et_cf` grew 544
///   bytes (313,600 to 314,144) while losing 12 helper calls. The 58 modules
///   other than the two below are digest identical from `f486649e6e` to
///   `9b4602ce6c`, the merge's parent.
/// - `8ec41e10d0`, in which a routed model's contributions integrate their
///   own charges in its compiled body, moved `ekv_va` (EKV 2.6), 338 to 348
///   helper calls. `36d1a34f10` had compiled the lane charges into both routed
///   modules (`ekv3_rf` 737 to 832, `ekv_va` 338 to 370) and this commit took
///   that code out again: `ekv3_rf` returned digest identical to its
///   `f486649e6e` image.
/// - `7b516b2cf9`, in which a routed charge that passes a loop or a clamped
///   exponential integrates through its contributions, moved `ekv3_rf`, 737
///   to 697 helper calls.
///
/// `cbc781e5f9` and `9b4602ce6c` moved nothing. Over the whole range
/// `ekv3_rf` went from 283,234 bytes to 265,366 and `ekv_va` from 119,699 to
/// 116,914. The corpus went from 104,409,988 bytes to 104,024,273.
///
/// `f5726f54…` is the census of `83ff10f066`, read from nightly 48893641333.
/// Nightly 48658173475 (`d68dd93a61`) still measured `177152c6…`. Seven
/// modules moved, at `823dbe937b`, in which `$vt` reads its k/q from the
/// instance instead of a literal compiled into the model: `angelov`,
/// `angelov_gan`, `ekv_va`, the three VBIC 1.3 builds and `vbic_4T_et_cf`.
/// They are exactly the modules whose source calls `$vt`. Each keeps its
/// length and its helper calls, a load from the context standing where the
/// load of the literal stood, so the corpus is still 104,024,273 bytes.
///
/// `b6284be6…` is the census of `50e55e900d`, read from nightly 49163044221.
/// Nightly 49029841304 (`9c30330a18`) still measured `f5726f54…`. Fifty-eight
/// modules moved, at `a4c89a32ec` (with `5111e0b7ba` and `e6d4a837f4`), in
/// which a module's noise is measured by entries compiled into its image: the
/// noise replay, an assignment pass over what the gains read, and each
/// injection gain. They are exactly the modules whose source has a noise
/// source; the two that stayed identical, `EPFL_HEMT_10a` and `vbic_4T_et_cf`,
/// have none. Not one shrank. The corpus went from 104,024,273 bytes to
/// 178,880,337 and its helper calls from 216,538 to 315,385; the largest
/// factors are `bsimsoi_va` (950,039 to 5,356,967) and the `BSIM-SOI_4.7.0`
/// `bsimsoi` (1,030,423 to 5,480,023), the smallest `bsimimg` at 20 per cent,
/// and the largest image is `hisimhv_va`'s, 11,877,895 to 21,659,207. The
/// entries run only in a noise analysis.
///
/// `3088203a…` is the Linux System V census of `9f39e6ad86`, nightly
/// 49765404211, job 153310473061. All sixty images moved since `b6284be6…`
/// with unchanged model sources. The two intervals account for them:
///
/// - By nightly 49697326342 (`d577ba2efd`, `f1fd0207…`) exactly the 58
///   noise-bearing modules moved. `ac08b01e2c` stopped allocating derivative
///   shadows for noise powers and restricted second derivatives to the axes
///   read by `ddx`. The two silent modules (`EPFL_HEMT_10a`, `vbic_4T_et_cf`)
///   kept their digests. Forty-five of the 58 kept their size and call count,
///   nine shrank at the same call count, and `bsimsoi_va` (BSIM-SOI 4.6.1)
///   lost 3,005,536 bytes and 4,713 calls. The three HiSIM-HV variants each
///   lost 752 bytes and three calls. They are also the only generated stamp
///   kernels changed by `9122d555ab` after integer loop unrolling was fixed
///   in `20903fc05d`. Each drops a conversion and folds two comparisons.
/// - From there only `JUNCAP200`, `asmesd_dio`, `r2_cmc` and `r2_et_cmc`
///   stayed identical. The stable derivative of `asinh` (`689b8b6ccb`) added
///   one helper call per occurrence, five each in `bsimbulk` and BSIM-SOI
///   100.1.1 `bsimsoi` and one in `EPFL_HEMT_10a`. A Win64 census after this
///   fix and before `09d83af72e` reproduces the intermediate Linux helper
///   counts plus those eleven calls, module for module.
///
/// `09d83af72e` limits Jacobian shadows to reaching writes and loop back
/// edges. Across that change all sixty Win64 HIR and MIR digests stayed
/// fixed. The 56 modules above lost 123,551 variable slots. Their images
/// moved except for `EPFL_HEMT_10a`, whose sole image change was at `asinh`.
/// Fifteen lost 13,295 calls in all: BSIM-CMG 108, BSIM-SOI 4.7 and 4.6.1,
/// `ekv3_rf`, all three HiSIM-HV, all three HiSIM-SOI, HiSIM-SOTB and all
/// four VBIC 1.3 modules. The final Win64 helper counts match all sixty
/// Linux counts. Linux totals went from 178,880,337 bytes and 315,385 calls
/// at the previous pin to 167,912,147 bytes and 297,379 calls here.
///
/// `8858c7f7…` is the Linux System V census of `a3739ae882`, nightly
/// 49858131970, job 153640049930. The model sources are unchanged. Comparing
/// by module and source path gives two intervals from the `3088203a…` pin.
///
/// - By `d17a1b6063` (nightly 49818014393, job 153521908377, `70fb78ec…`)
///   all sixty images and all sixty branch-program operation counts changed.
///   `c7d887fed9` guards logical operands before extracting their effects and
///   `74890986fb` repeats loop tests on back edges. In the generated stamps,
///   59 models changed their counts of `&&` or `||`. The exception,
///   `EPFL_HEMT_10a`, lost its sole limited-exp shortcut. `f8e1a51f7e` restores
///   authored `lexp` branches there and in ASM-HEMT, BSIM-BULK, BSIM-CMG
///   107/108/110/112, BSIM-IMG, BSIM-SOI 100.1.1, EKV3 and all three HiSIM-HV.
///   These changes overlap the runtime power and inactive-path guards
///   (`0d0b19dbf0`, `da2ddbec43`) and stable tanh, root, log and power
///   derivatives (`5f1eba33ba`, `0d46dca1dc`, `d1e8379f74`). The corpus reached
///   177,870,466 bytes and 320,148 helper calls.
/// - From there 34 digests stayed identical. Only BSIM-SOI 4.6.1 and 4.7.0
///   and `hicumL2va` shrank. Their short-circuit loop tests split the header
///   from the exit decision. `3b0a6d9641` restored the structured CFG route
///   for all three, clearing 33, 37 and 41 noise refusals respectively.
///   `fbd4e1aeeb` and `2f03fd2234` extend derivative guards through conditional
///   writes, arrays and nested clamps. The 22 larger images are `JUNCAP200`,
///   `PSP103TVA`, `PSP104TVA`, `PSP104VA`, `PSPNQS104VA`, BSIM-BULK, all five
///   BSIM-CMG, BSIM-IMG, BSIM-SOI 100.1.1, all seven HiSIM and both L-UTSOI.
///   This interval also changes math helpers and constant folding
///   (`5595920c46`). The census masks helper addresses but retains call sites
///   and literals. `mvsg_cmc` alone moved at the same length, with one more
///   helper call. Final totals are 174,666,574 bytes and 315,908 calls.
///
/// `a33f59a0…` is the Linux System V census of `4d92b16a6c`, nightly
/// 50620679416, job 156197395236. Job 156357871956 at `9b4dca873a` reproduced
/// all sixty image digests, lengths and helper counts by module and source
/// path. The previous pin still held at `298f8da4b3`, nightly 50482443020.
///
/// `ef4ec12cf7` passes the derivative column as an extra operand to the
/// framed helper in place of the operator's own helper. `d315a9cfb8` does
/// this on the CFG route. The shipped periodic tag census at `d9af942a02`
/// found carried sites in exactly the 26 modules that grew, all on the CFG
/// route. The other 30 CFG and four postfix images kept their digests.
/// Each module kept its helper count. The corpus gained 16,192 bytes
/// (174,682,766 total) across the following images.
///
/// - 32 each for `asmesd`, `bjt504va`, `bjtd504va` and `bjtd504tva`.
/// - 48 each for `asmesd_dio`, `bjt504tva`, all four Mextram 505 modules
///   and HiSIM-SOI n4. HiSIM-SOI base and n5 gained 64 each.
/// - 80 for `hicumL2va`. BSIM-CMG 111 and 112, BSIM-SOI 4.6.1 and
///   `mvsg_cmc` gained 112 each. BSIM-SOI 4.7.0 gained 128.
/// - 224 for `angelov_gan` and 2,688 for `asmhemt`.
/// - 2,384 each for `PSPNQS102VA` and `PSPNQS102BVA`, 2,400 for
///   `PSPNQS102EVA` and 2,432 each for `PSPNQS103VA` and `PSPNQS104VA`.
///
/// # How it is re-baselined
///
/// Only with evidence that names the modules that moved and why. The census
/// prints a per-module digest before the combined one, so a run that changes
/// this value already knows which modules are responsible; a re-baseline
/// commit has to say which those were and what emitted-code change accounts
/// for each. "The census turned red so the constant was updated" is the one
/// move this pin exists to prevent — it converts a detector into a rubber
/// stamp.
///
/// # The power rule's zero-base guards
///
/// `556e82e4…` moved to `8cf0bc72…` over the six commits that guarded the
/// power rule at `a = 0` — `584a631ab`, `0a9f58819`, `644745088`, `27dd41e44`,
/// `589ffffcc` and `dfc3124a5`. They are one work stream landing the same
/// guard in the three rule sets that differentiate a `pow`
/// ([`crate::canonical_ir::ad`], `ir.rs`'s bytecode rule, and
/// [`crate::native::expr`]'s assignment pass) plus the two second-derivative
/// arms, so the honest attribution is the series and not one of them. Each
/// rewrites `b·a^(b−1)·da` and `a^b·ln(a)·db` to nudge the base off exactly
/// zero and to clamp the logarithm, **except where the exponent is a constant
/// of 1 or more, which leaves every `pow(x, 2)` program byte-identical**.
///
/// **Thirty-seven modules moved, six are byte identical, and not one image
/// shrank.** The corpus went from 105,811,376 bytes to **106,278,244, plus
/// 0.4412 per cent** — the shape of a guard inserted per site, not of a
/// lowering that was replaced.
///
/// Three readings say the mover is this series and nothing else in the range:
///
/// * **Both W-D refusals moved** — `mvsg_cmc` 2,861,548 to 2,961,256 (+3.48
///   per cent, the largest factor in the corpus) and the `BSIM_SOI_100.1.1`
///   `bsimsoi` 9,498,652 to 9,583,124. Those two keep the postfix plan, so a
///   change confined to the CFG plan cannot reach them; a rule in the bytecode
///   and canonical derivatives can, and does.
/// * **Both noiseless modules moved** — `EPFL_HEMT_10a` +2.65 per cent and
///   `vbic_4T_et_cf` +2.82 per cent are the only two shipped modules with no
///   noise source (see the W-F13a section below), which rules out the three
///   noise-pass commits that also land in this range. The converse holds too:
///   two of the six *identical* modules, `angelov` and `hicumL0va`, do carry
///   flicker noise, so a change to how a noise pass is stored would have had
///   to move them and did not.
/// * **The growth is a fixed cost per site.** The three `hisimhv` variants
///   grew by exactly 53,776 bytes each; `r2_cmc` and `r2_et_cmc` by exactly 80;
///   `vbic13` and `vbic13_3t_et` by exactly 3,104. That is a guard emitted at
///   each differentiated `pow`, counted.
///
/// The six that did not move are `angelov`, `ekv3_rf`, `ekv_va`, `hicumL0va`
/// and both `l_utsoi` variants, and they are one case rather than a residue:
/// their non-constant exponents sit in parameter-only expressions that no
/// derivative rule ever lowers, and their differentiated powers have constant
/// exponents of 1 or more, which the guard leaves alone by construction.
/// `ekv_va` spends both of its on `pow(ratioT, BEX)`, a temperature ratio
/// raised to a parameter; `l_utsoi` spends thirty-nine on the
/// `pow(iLE, ALP1LEXP)` geometry family, an inverse effective length raised to
/// a parameter, and writes its bias-dependent power as `pow(temp0, 2.0)`,
/// which is exactly the constant-exponent shape the guard skips. Those two
/// were read; the other four were classified from the same scan and not from
/// their sources line by line, so treat the case as demonstrated for `ekv_va`
/// and `l_utsoi` and as strongly indicated for `angelov`, `ekv3_rf` and
/// `hicumL0va`. The motivating model of `27dd41e44`, `bsimcmg_va`, is on the
/// other side of the line at +9,728.
///
/// Two figures are worth recording because they cost nothing to check and they
/// caught this note being written against the right revision: a census run on
/// `4a53d105e` reproduces `556e82e4…` exactly, and its corpus total of
/// 105,811,376 bytes is the figure the section below records to the byte.
///
/// Measured 2026-09-06 at `b71dabd2f`, alone under the box mutex, **196 s** —
/// the before column is this box's own, from the `4a53d105e` run, at 573 s
/// with a cold build for the older sources. The census is
/// no longer the fifteen-minute run this file's older sections describe: the
/// expression arena took its front end from 364.6 seconds of compile to 44.2
/// over the same forty-three modules.
///
/// # The observable set leaving the CFG plan's roots
///
/// `86d6920e…` moved to `556e82e4…` at W-F14c, when the CFG plan's assignment
/// pass stopped being rooted on every externally observable variable. W-F14
/// had already taken the postfix entries' reads off those roots; the observable
/// set stayed because operating-point readback had nowhere else to come from,
/// and it kept almost the whole pass alive on almost every module. A readback
/// now compiles a pass of its own on demand
/// ([`crate::device::VerilogADevice::observe_variables`]), so what an evaluation
/// publishes is what the plan reads: the static conditions, the event-state
/// leaves, and `$bound_step`/`$discontinuity`, which the stepper reads back
/// between evaluations and no entry ever reads.
///
/// **Forty-one modules moved, two are byte identical, and not one image grew.**
/// The two are exactly the W-D refusals — `mvsg_cmc` (2,861,548) and the
/// `BSIM_SOI_100.1.1` `bsimsoi` (9,498,652) — which keep the postfix plan,
/// whose entries do read the variable array and whose roots therefore did not
/// change. There is no third case, and no module can be in the wrong one: a
/// module on the CFG route that did not move would be one whose whole pass was
/// already reachable from what its plan reads.
///
/// The corpus went from 354,171,040 bytes to **105,811,376, −70.12 per cent**.
/// The largest factors are the two large `bsimsoi` variants the route accepts —
/// the 4.6.1 `bsimsoi_va` −94.20 (14,476,364 to 839,964) and the
/// `BSIM-SOI_4.7.0` `bsimsoi` −92.44 (14,987,868 to 1,133,260) — and
/// `PSPNQS104VA` −80.98 (30,795,492 to 5,858,268). The smallest are `ekv_va`
/// −16.71, `asmesd_dio` −16.92 and `EPFL_HEMT_10a` −16.96, three small modules
/// with little procedural body to drop. The three `hisimhv` variants fall from 57 MiB to 12.3
/// (`hisimhv_n5_va` 59,846,716 to 12,888,476, −78.46 per cent), which is what
/// takes the shipped-model native size budget from 60
/// MiB to 16, and `l_utsoi` −32.22 (7,414,136 to 5,025,336) — the module whose
/// CFG plan was the estate's one size *and* time regression, and is now neither:
/// a timing census read it at 0.644 of its postfix plan
/// where it read 1.734 with the pass in place.
///
/// The time reading is the sharper half of this change and belongs here beside
/// the bytes, because the pass the images no longer hold is a pass the CFG
/// route was still *running* on every evaluation. On `hisimhv_n5_va` that is
/// 4,880,238 ns per evaluation before and 41,212 after.
///
/// Measured 2026-09-05, peers idle, 300 s; the before column is `86d6920e…`'s
/// own, from the run recorded in the section below.
///
/// # The block programs' back edges getting a counter
///
/// `001961cf…` moved to `86d6920e…` at W-F14b, when every back edge of every
/// block program started counting its trips against the hundred-thousand
/// iteration limit only an assignment-step loop was held to before. That limit
/// is gone: since `980db0dda8` the counter leads to a poll of the run's abort
/// hook instead (the `d02fe069…` re-baseline above).
/// The reading is the sharpest of the four here, because the change has an
/// exact predicate: a module's image moves **if and only if one of its block
/// programs has a natural loop**.
///
/// **Seventeen moved and twenty-six are byte identical, and the seventeen are
/// exactly the seventeen a plan-level count of `loop_ranges` names.** Not one
/// module without a loop moved a byte, and not one with a loop stayed put.
/// The corpus went from 354,110,368 bytes to **354,171,040, plus 0.017 per
/// cent**, and the three `hisimhv` variants stay under
/// the shipped-model native size budget, which was
/// then 60 MiB, with `hisimhv_n5_va` at 57.07 MiB.
///
/// The per-module growth divides into two rates, and both are accounted for.
/// Fourteen modules pay only the guard, at **74 to 80 bytes per back edge**:
/// `ekv3_rf`, `hicumL2va` and `bsimbulk` +80 for one loop each; `bsimsoi_va`
/// and the 4.6.1 `bsimsoi` +144 for two; `hisimsotb_va` +1,600 for
/// twenty-one; the three `hisimsoi_va` variants +2,800/+2,816 for
/// thirty-seven; the three `hisimhv` variants +12,080 for a hundred and
/// fifty-nine; and the two `l_utsoi` +1,800/+1,784 for twenty-four. Twenty of
/// those bytes were the counter's load, increment, store and compare; the other
/// fifty-five were the call to `rspice_native_loop_limit_error` on the path that
/// never ran.
///
/// The three PSP variants pay more — +3,204, +3,236 and +3,864 for ten, ten and
/// twelve loops — and the excess is not the guard. Their loop-carrying entries
/// also call helpers, so they now keep the evaluation context in R12 and R13
/// rather than in the volatile registers it arrives in, and a memory operand
/// based on R12 needs a SIB byte while one based on R13 needs a displacement
/// byte even at zero. One byte per context or variable access, across entries of
/// nineteen thousand instructions, is the whole of the difference. `l_utsoi`'s
/// cone entries take the same rule and are inside the first rate because they
/// read the context far less often.
///
/// Measured 2026-09-05, peers idle, 805 s; the before column is this box's own,
/// from a run on the pre-change sources that reproduced `001961cf…` exactly in
/// 1,123 s. Both runs paid a cold front end — the census cache keys on the
/// test binary, so a source change invalidates it — which is 502 s of the 805.
///
/// # The assignment pass leaving the CFG plan
///
/// `8c19a2f5…` moved to `001961cf…` at W-F14, when the CFG plan's assignment
/// liveness stopped rooting on what the *postfix* plan's entries read. Under a
/// CFG plan those entries are prelude-slot loads that read no variable, so the
/// assignments they used to keep alive were a pass held open for programs the
/// image no longer holds. The roots became what this plan reads — the static
/// conditions the route does not replace, the event-state leaves the prelude
/// lowers to a `LoadVariable`, and the externally observable set, which stayed
/// until operating-point readback had somewhere else to come from. The section
/// above is where it got one.
///
/// The reading is the same shape as the two below and it comes out cleaner than
/// either: **forty-one modules moved, two are byte-identical, and not one image
/// grew**. The two identical ones are exactly the W-D refusals — `mvsg_cmc`
/// (2,861,548) and the `BSIM_SOI_100.1.1` `bsimsoi` (9,498,652) — which keep the
/// postfix plan and are therefore untouched by a change to the CFG plan's
/// liveness. There is no third case, and no module can be in the wrong one: a
/// module that took the CFG route and did *not* move would be one whose
/// assignment pass had nothing in it that only a postfix entry read.
///
/// The corpus went from 487,148,176 bytes to **354,110,368, −27.31 per cent**.
/// The largest factors are `asmhemt` −67.64 (17,290,656 to 5,595,628) and the
/// three `hisimsoi_va` variants −60.3 each; the smallest are `r2_cmc` −2.71 and
/// `r2_et_cmc` −3.14, two resistor models with almost no procedural body to
/// re-root. The three `hisimhv` variants are back **under**
/// the shipped-model native size budget on this change
/// alone — 59,834,636 / 59,830,484 / 59,329,776 against 62,914,560 — and
/// `hisimhv_n5_va` at 57.06 MiB is what now sets that budget. `l_utsoi` carries
/// a second change on top: its eleven deferred contribution-current cones are
/// called from the fused stamp kernel instead of inlined into it, which is 4.46
/// MB of its 40 per cent (12,362,140 to 7,412,336).
///
/// Both halves were measured on this box rather than carried over. The census
/// run on the pre-change sources reproduces `8c19a2f5…` exactly (634 s), which
/// is also what says the per-module before column below is this box's and not a
/// previous lane's.
///
/// Measured 2026-09-04, peers idle, 634 s.
///
/// # The noise magnitudes joining the prelude
///
/// `0899a73a…` moved to `8c19a2f5…` at W-F13a, when the noise magnitudes
/// stopped being per-entry cones and became prelude slots like every other
/// value entry. The reading is the same shape as the flip's below, with one
/// more case in it: a module's image moves **exactly when it has a noise
/// source the CFG route lowers**, so the modules that stay identical are the
/// two the route refuses plus the two that carry no noise at all.
///
/// Four are identical and thirty-nine moved. `mvsg_cmc` (2,861,548 bytes) and
/// the `BSIM_SOI_100.1.1` `bsimsoi` (9,498,652) are the W-D refusals named
/// below — byte for byte what they were before this change, which is what says
/// a refused module's plan is untouched by it. `EPFL_HEMT_10a` (241,272) and
/// `vbic_4T_et_cf` (344,160) are the other case: they are the only two shipped
/// modules with no noise source, so there was no magnitude of theirs to move.
/// Every one of the thirty-nine that moved has at least one.
///
/// The images grew by 442,240 bytes over the whole corpus — 486,705,936 to
/// 487,148,176, 0.09 per cent — and not one shrank. The largest factor is
/// `angelov` at 4.77 per cent (193,556 to 202,788); it and `angelov_gan` are
/// the two modules the frame census reads as publishing sixteen of twenty-two
/// magnitudes, the largest hoisted remainder in the corpus. The five the cost
/// census reads are `asmesd` 0.74, `vbic13_4t` 0.42, `hicumL2va` 0.09,
/// `bsimcmg_va` 0.76 and `asmhemt` 0.02 per cent. The two readings the flip
/// singled out barely move: `l_utsoi` 0.042 per cent and the three `hisimhv`
/// variants 0.005 — they are past the 60 MiB budget for the flip's reasons and
/// not for this change's.
///
/// Measured 2026-09-04, peers idle, 558 s, and reproduced per module at 178 s.
///
/// # The CFG plan flip, and how the previous value was re-baselined for it
///
/// `79e2c753…` moved to `0899a73a…` when production stopped compiling the
/// postfix plan. The census compiles through
/// [`crate::native::x64::compile_model_with_canonical_ir`], which is exactly the
/// path that changed, so the digest moving is the expected result and the
/// evidence is the per-module list read a particular way: **every** module the
/// fallback names must be digest identical, because nothing about its plan
/// changed, and **every other** module must move, because one that did not would
/// be one that never took the CFG route.
///
/// Both halves hold, and there is no third case. Two modules are identical —
/// `mvsg_cmc` (`cmc/mvsg_cmc_v4.0.0_official/vacode/mvsg_cmc_4.0.0.va`) at
/// 2,861,548 bytes and `bsimsoi`
/// (`cmc/BSIM_SOI_100.1.1_09152025/code/bsimsoi.va`) at 9,498,652 — and those
/// are precisely the two the CFG route refuses, both on the W-D
/// `Ddt`-under-condition class that a plan-size census reported as
/// `lowering=refused … canonical analog operator Ddt runs under a condition and
/// its operand cone contains BlockParameter`. The other forty-one all moved.
///
/// The images grew, and this file used to call that "the CFG route's known cost
/// and not news". W-F13b attributed it and it was neither. On `hisimhv_n5_va`
/// 81.9 per cent of the flipped image was the *postfix* assignment pass, which
/// the CFG plan kept verbatim and ran before its own prelude on every
/// evaluation, because the assignment liveness still rooted on what the postfix
/// entries read — entries that, under a CFG plan, are prelude-slot loads that
/// read no variable at all. W-F14 re-rooted it, and eleven megabytes of that
/// module went with the roots. `l_utsoi`'s 4.2x was the other half and also not
/// intrinsic: eleven deferred contribution-current cones, held once as value
/// entries and a second time inlined into the fused stamp kernel, which now
/// calls them. The growth figures below are the flip's, kept because they are
/// what the digest before this one measured:
/// `bsimcmg_va` 4,798,396 to 5,623,596, `asmhemt` 16,661,736 to 17,287,712 and
/// `hicumL2va` 939,040 to 1,266,812 reproduce
/// the plan-size census's `image route=cfg` figures exactly, which
/// was the cross-check that these are the images that census measured. Two
/// readings are worth naming beyond it: `l_utsoi` grew 4.2x (2,926,408 to
/// 12,356,892, and its `_nqs` sibling likewise), the largest factor in the
/// corpus; and the three `hisimhv` variants — 65,119,620, 71,142,388 and
/// 71,138,396 bytes — were then **past**
/// the shipped-model native size budget, which stood
/// at 60 MiB. `native_shipped_models` asserts that budget and cannot see it, because
/// it fails earlier on `vbic13_4t` for an unrelated reason that reproduces on
/// the pre-flip revision.
///
/// Measured 2026-09-03 on the flip, peers idle, 744 s.
///
/// # Earlier history
///
/// `fe9a2072…` moved to `e00c6b88…` at W-F3a (`84ba2c2bb`), which ruled
/// `limexp`'s threshold once for the whole estate — exactly five modules
/// changed (`angelov`, `angelov_gan`, `hicumL0va`, `hicumL2va`, `vbic_4T_et_cf`,
/// the five that call `limexp`) and the other thirty-eight were digest
/// identical. `e00c6b88…` moved to `79e2c753…` at W-F8/W-F8b (`5a8e55c7b`,
/// `1ba20f27c`), the reaching-definition snapshot: an equation now reads the
/// definition that reaches it, not the slot's final value, so exactly eight
/// modules changed — the five the compile-time survey named (`ekv3_rf` `tmp`;
/// `asmhemt` `t0`/`t1`; `bsimsoi_va` `qgate`; the two `bsimsoi` variants,
/// `qgate` and `sqig`/`mig`/`sqid`) plus three whose only capture is an operator
/// operand the survey's first pass did not walk (`bsimbulk` `FNPowerAt1Hz`,
/// `hicumL2va` `flicker_Pwr`, `r3_cmc` `gc`) — and the other thirty-five were
/// digest identical (measured 2026-09-03 on `1ba20f27c`, peers idle, 893 s).
///
/// 0eb170c0… updates the eight MEXTRAM 504/505 modules for the epilayer
/// correction in 829e4c1be4. The rationalized charge law adds four helper
/// calls per isothermal module and five per thermal module. Re-emitting
/// their System V images on Windows reproduced all eight previous digests,
/// byte sizes and call counts from Linux job 156357871956 before the
/// correction. The other 52 module digests come from that job.
///
/// 0c4e19fb… adds the HiSIM-SOTB equilibrium tangent to that census.
/// The hisimsotb_va System V image grows from 4,741,522 to 4,830,530
/// bytes and from 9,412 to 9,579 helper calls. Its previous image also
/// matched Linux job 156357871956 before applying the release patch.
///
/// 341cc205… keeps the two HiSIM-SOTB Newton slopes local to a single
/// evaluation. Re-emitting its System V image on Windows reproduced
/// the preceding digest before the change, then gave 4,829,842 bytes
/// and 9,577 helper calls. The other 59 images are unchanged.
///
/// 0aea4d96… updates all 60 System V images. Instance setup adds
/// entries to BSIM-BULK, BSIM-CMG 107/108/110/111, BSIM-IMG,
/// BSIM-SOI 100.1.1, the three HiSIM-HV and three HiSIM-SOI
/// variants, HiSIM-SOTB and both R2 models. The charge ledger adds
/// a derivative column at each `ddt` site in every model except `r2_cmc`.
/// Next-use register allocation and guarded inline division change
/// every image. Range-safe power and projection derivatives and
/// retained checked operations change every image except `ekv_va`.
///
/// 0358139c… includes guarded products, scaled derivatives and the
/// Boolean lowering at f01de7be8e. Re-emitting System V images on
/// Windows reproduced the a6a5fc4208 pin, then matched all 60 new
/// digests twice. Relative to 603797045b, 58 images shrank, r2_et_cmc
/// grew by 208 bytes and vbic_4T_et_cf was unchanged. Total image
/// size fell from 451,017,072 to 448,740,240 bytes.
///
/// 36e04895… reflects the revised derivative guards and ddx lowering.
/// Serial and parallel System V re-emission agreed for all 60 models.
/// The images for Angelov and Angelov-GaN, EPFL-HEMT, BSIM-BULK,
/// BSIM-CMG 108/110/111/112, BSIM-IMG, BSIM-SOI 4.6.1/4.7.0/100.1.1,
/// the three HiSIM-HV variants, HiSIM-SOTB, HICUM L0/L2, r2_et_cmc and
/// ekv3_rf changed. Total size rose by 32,400 bytes to 448,772,640,
/// with 796,213 helper calls as before.
///
/// 028e2a79… includes the frozen ddx readbacks in the three HiSIM-HV
/// variants and separated AC tangents in every model except the two
/// R2 variants. Preserving integration guards also changes r2_et_cmc.
/// The higher-derivative, quotient and sharing changes
/// affect BSIM-CMG 108, BSIM-SOI 4.6.1/4.7.0, HiSIM-HV, HiSIM-SOI,
/// HiSIM-SOTB, ekv3_rf and VBIC. The stacked solver slopes affect
/// both ASM-ESD variants, ekv_va and VBIC. System V emission on
/// Windows reproduced 36e04895… before these changes and now totals
/// 455,111,644 bytes and 812,017 helper calls.
///
/// 9a676534… reflects reuse of saved noise gains and ddx tangents,
/// narrower derivative dependencies and removal of inactive power
/// guards. The two Angelov models, BSIM-CMG 108, BSIM-SOI 4.6.1/4.7.0,
/// ekv3_rf, the three HiSIM-HV and three HiSIM-SOI variants, HiSIM-SOTB
/// and the four VBIC 1.3 variants changed. The other 43 images are
/// byte-identical. The total fell to 448,436,140 bytes and 801,565
/// helper calls.
const SHIPPED_CENSUS_DIGEST: &str =
    "9a676534ec20f5e4f85d03ae33f0f59c7813a46eccf7eeb4d4319374f22ef0ae";

/// One shipped module's compiled machine-code digest.
struct ModelImageDigest {
    name: String,
    /// The source the module was declared in.
    ///
    /// Three shipped modules are named `hisimsoi_va`, two `l_utsoi` and two
    /// `bsimsoi`, each from a different source, so a re-baseline that reads the
    /// per-module lines below cannot key a module on its name alone.
    path: PathBuf,
    digest: String,
    bytes: usize,
    helper_calls: usize,
    /// Front end plus native compilation, so a run that slows down says which
    /// module it slowed down on rather than only that the census took longer.
    seconds: f64,
}

/// Blank the host addresses an image embeds, so its digest survives ASLR.
///
/// A runtime helper is called as `movabs <reg>, <address>` immediately
/// followed by `call <reg>`, and that address is where the loader happened to
/// place the process this run. Requiring the call to name the same register
/// the move loaded is what keeps a mask constant — the encoder emits those
/// through the same `movabs` — out of the normalization. Everything else in
/// the image is position independent: literals are RIP relative and entry
/// calls are image relative.
fn normalize_host_addresses(image: &[u8]) -> (Vec<u8>, usize) {
    let mut normalized = image.to_vec();
    let mut helper_calls = 0;
    let mut offset = 0;
    while offset + 10 <= normalized.len() {
        let rex = normalized[offset];
        let opcode = normalized[offset + 1];
        if (rex == 0x48 || rex == 0x49) && (0xB8..=0xBF).contains(&opcode) {
            let register = (opcode - 0xB8) | ((rex & 1) << 3);
            let after = offset + 10;
            let call = match (rex & 1, normalized.get(after..after + 3)) {
                // call r0-r7: FF /2
                (0, Some([0xFF, modrm, _])) if *modrm == 0xD0 | register => Some(2),
                // call r8-r15: REX.B FF /2
                (1, Some([0x41, 0xFF, modrm])) if *modrm == 0xD0 | (register & 7) => Some(3),
                _ => None,
            };
            if call.is_some() {
                normalized[offset + 2..offset + 10].fill(0);
                helper_calls += 1;
                offset = after;
                continue;
            }
        }
        offset += 1;
    }
    (normalized, helper_calls)
}

fn census() -> Vec<ModelImageDigest> {
    let mut digests = Vec::new();
    let mut total_compile_seconds = 0.0_f64;
    let mut total_census_seconds = 0.0_f64;
    for shipped in shipped_census_models() {
        let module = &shipped.name;
        let started = std::time::Instant::now();
        let native = crate::native::x64::compile_model_with_canonical_ir(
            &shipped.model,
            &shipped.canonical_ir,
        )
        .unwrap_or_else(|error| {
            panic!(
                "native compile {} :: {module}: {error}",
                shipped.path.display()
            )
        });
        let image = native.image_bytes();
        let (normalized, helper_calls) = normalize_host_addresses(image);
        let census_seconds = started.elapsed().as_secs_f64();
        // The front end is shared with the other two censuses and the native
        // compile is not, so a run that slows down says which half slowed.
        eprintln!(
            "code-identity model={module} compile_seconds={:.1} census_seconds={census_seconds:.1} cached={}",
            shipped.compile_seconds, shipped.from_cache
        );
        total_compile_seconds += shipped.compile_seconds;
        total_census_seconds += census_seconds;
        digests.push(ModelImageDigest {
            name: module.to_string(),
            path: shipped.path.clone(),
            digest: blake3::hash(&normalized).to_hex().to_string(),
            bytes: image.len(),
            helper_calls,
            seconds: shipped.compile_seconds + census_seconds,
        });
    }
    eprintln!(
        "code-identity total_compile_seconds={total_compile_seconds:.1} total_census_seconds={total_census_seconds:.1}"
    );
    digests.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.path.cmp(&right.path))
    });
    digests
}

#[test]
#[ignore = "release qualification; run with --release --features native -- --ignored --nocapture"]
fn shipped_model_machine_code_census_digest() {
    let census = census();
    assert!(
        !census.is_empty(),
        "the shipped model tree produced no compilable module"
    );
    let mut combined = blake3::Hasher::new();
    for entry in &census {
        eprintln!(
            "code-identity model={} path={} bytes={} helper_calls={} seconds={:.1} digest={}",
            entry.name,
            entry.path.display(),
            entry.bytes,
            entry.helper_calls,
            entry.seconds,
            entry.digest
        );
        combined.update(entry.name.as_bytes());
        combined.update(entry.digest.as_bytes());
    }
    let digest = combined.finalize().to_hex().to_string();
    eprintln!(
        "code-identity models={} census_digest={digest}",
        census.len(),
    );
    assert_eq!(
        census.len(),
        SHIPPED_CENSUS_MODELS,
        "the shipped model tree no longer declares {SHIPPED_CENSUS_MODELS} compilable modules"
    );
    assert_eq!(
        digest, SHIPPED_CENSUS_DIGEST,
        "the shipped corpus's emitted machine code moved; the per-module digests above name \
         which modules, and re-baselining SHIPPED_CENSUS_DIGEST means naming them and the \
         emitted-code change that accounts for each"
    );
}
