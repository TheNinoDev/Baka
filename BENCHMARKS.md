# BENCHMARKS.md

All numbers are end-to-end engine runs, including sandboxed differential
verification (5 profiles), on the machine below. They are produced by the
binary itself, so they can be reproduced without extra tooling.

## Environment

| Item | Value |
| --- | --- |
| CPU | AMD Ryzen 5 5500 |
| RAM | 15.9 GB |
| OS | Windows 11 Pro |
| Rust | 1.98.0 |
| Profile | release (thin LTO, 1 codegen unit, stripped) |
| Binary | BAKA.exe, 38.8 MiB (40,699,392 bytes, release v0.17.0) |

The v0.17.0 executable is larger than the 0.16.0 build (19.3 MiB) because it
links the native desktop host that `BAKA ui` opens. The figure is the shipped
asset: the release workflow built the 0.17.0 tree (run 48198467933) and the
standard `BAKA-v0.17.0-win64.zip` archive contains that exact executable.

Reproduce with the `Benchmark` workflow in GitHub Actions. It builds the
developer binary (the only one that ships `bench`), runs five repetitions and
uploads the JSON result together with the measured executable as the
`benchmark` artifact. A manual run therefore doubles as a diagnostic build of
that commit. A local run of an existing binary is allowed for diagnosis, never
as release evidence.

```powershell
# Local diagnosis only:
.\\target\\release\\BAKA.exe bench --runs 5
.\\target\\release\\BAKA.exe bench --runs 1 --json
```

The release workflow copies that binary to `BAKA-dev.exe`.

## Workloads

| Name | Bytes | What it exercises |
| --- | --- | --- |
| arith | 11,535 | 400 constant-propagated arithmetic statements (2,002 rewrites) |
| functions | 13,105 | 120 single-return helpers, 120 calls, inlining + folding |
| decoder | 2,041 | 60 encoded strings through a pure decoder closure |
| dispatcher | 2,932 | 48-state literal dispatcher with a default break |
| mixed | 6,042 | 40 blocks of branches, loops and assignments |
| closed | 76 | one 400-iteration loop with a loop-carried update, folded by bounded unrolling and constant propagation |
| region | 105 | a decoder table built before an unknown host global, foldable by closed-region evaluation |

## Known-obfuscator coverage

This is not a timing benchmark. The workloads above are synthetic and
deterministic; they measure speed and structural coverage. This section records
what BAKA actually recovers from real obfuscator output. It is updated by hand
after a run, never inferred from a `verified` report.

A sample enters the corpus only when both the obfuscator name and version are
known. The rules and manifest are in [samples/README.md](samples/README.md).

| Status | Meaning |
| --- | --- |
| **Reconstructed** | Readable Lua/Luau, payload decoded, differential verification against the original passes. |
| **Partial** | Some structure is readable, but an encoded payload, VM or host-dependent part remains. |
| **None** | No readable reconstruction; only a rewritten or simplified loader. |
| **Not tested** | No sample in the corpus. Never a success claim. |

| Obfuscator | Version | Sample | Status | Evidence |
| --- | --- | --- | --- | --- |
| Luraph | 15.2 | [sample.lua](samples/luraph/15.2/sample.lua), 283,581 B, SHA-256 `f4185968c47329c464877c04e693ee343f0b5901d969b8061601e4aa3e60de0d` | **None** | Output is 6,555 lines / 413,069 bytes after 225 rewrites; the unflattener turns 9 dispatch loops into straight-line code (v0.16.0 flattened 8, v0.15.2 flattened 3). The payload remains an encoded VM blob, not Lua source: the original and the output both exhaust the 5,000,000-step budget on all five profiles, so verification is inconclusive and the report is `unverified`, never `verified`. |
| Luraph | 14.9 | [sample.lua](samples/luraph/14.9/sample.lua), 2,635,158 B, SHA-256 `65e32dd1afad0785c2f59a277c388ae3ed4dc14346afe44f176ae355c9c95da6` | **None** | Output is 35,335 lines / 3,941,153 bytes after 1,898 rewrites; the unflattener turns 1 dispatch loop into straight-line code. A single 2.2 MB quoted string still holds the encoded payload. Verification is inconclusive, so the report is `unverified`. |
| MoonSec | V3 | - | Not tested | No sample in the corpus. |
| IronBrew | 2 | - | Not tested | No sample in the corpus. |

Reproduce the Luraph row with the developer binary:

```powershell
.\BAKA-dev.exe deobfuscate samples/luraph/15.2/sample.lua --stdout --stats
```

The sample hash is recorded in [samples/README.md](samples/README.md). A row
moves to **Reconstructed** only in the release that ships the general technique
and a regression test. Never upgrade a row because the report says `verified`.

## Results (5 runs, median)

| Workload | Median | Min | Max | Changes | Throughput | Status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| arith | 6.00 ms | 5.69 ms | 7.59 ms | 2,002 | 1.83 MB/s | verified |
| functions | 20.34 ms | 19.98 ms | 21.00 ms | 602 | 0.61 MB/s | verified |
| decoder | 17.51 ms | 17.00 ms | 25.51 ms | 124 | 0.11 MB/s | verified |
| dispatcher | 2.49 ms | 2.43 ms | 2.64 ms | 149 | 1.12 MB/s | verified |
| mixed | 6.03 ms | 5.84 ms | 6.28 ms | 1,002 | 0.96 MB/s | verified |
| closed | 5.96 ms | 5.84 ms | 5.99 ms | 2,403 | 0.01 MB/s | verified |
| region | 2.28 ms | 2.24 ms | 2.59 ms | 3 | 0.04 MB/s | verified |

Aggregate: 35,836 bytes in 60.61 ms, 0.56 MB/s per full pipeline pass including
verification. Every workload verified and every change count is identical to the
v0.16.0 run, so no rewrite changed shape. The total is 11% above that run
(54.61 ms). The verify stage, whose interpreter code is unchanged since 0.16.0,
is 3-20% slower on all seven workloads, which is evidence of a slower runner.
The transform stage rose more than verify on the function- and loop-heavy
workloads (`mixed` 2.25 -> 3.56 ms, `functions` 8.25 -> 9.56 ms,
`dispatcher` 0.34 -> 0.41 ms), consistent with the new per-loop and
per-function shape checks added in 0.17.0. Without a same-runner A/B the split
between runner speed and the new scans is not measurable, so this is recorded as
cross-runner evidence and no speed claim is made. The spreads differ by
workload: `decoder` is tight at 17.00-17.51 ms with one 25.51 ms outlier, while
`closed` is tight at 5.84-5.99 ms across five repetitions. The `closed`
workload is bound by the unroller and constant propagation rather than
whole-program execution, while `region` remains verification-bound: the sandbox
runs the original loop and the literal output for every profile. Absolute numbers
are only comparable within one run (see the regression history), never across
runners.

## Stage breakdown (run 48178328672, 5 runs)

| Workload | Parse | Analyze | Transform | Codegen | Verify | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| arith | 0.91 | 0.03 | 1.90 | 0.02 | 2.34 | 5.63 |
| functions | 0.91 | 0.05 | 9.56 | 1.96 | 6.89 | 19.99 |
| decoder | 0.11 | 0.01 | 4.11 | 0.03 | 12.49 | 16.85 |
| dispatcher | 0.10 | 0.01 | 0.41 | 0.01 | 1.76 | 2.37 |
| mixed | 0.36 | 0.02 | 3.56 | 0.04 | 1.93 | 6.07 |
| closed | 0.02 | 0.00 | 3.71 | 0.01 | 2.10 | 5.89 |
| region | 0.02 | 0.00 | 0.40 | 0.01 | 2.00 | 2.48 |

Milliseconds. Verification dominates small inputs because it executes up to 10
sandbox runs (5 profiles for the original and the output, plus determinism
checks). Transform dominates the helper workload because 120 calls are inlined,
and the closed workload because its 400-iteration loop is unrolled and folded.

## Regression history

| Date | Change | Effect |
| --- | --- | --- |
| 2026-12-09 | v0.17.0 release: nested loop arms, affine dispatcher bases, two-variable control-flag loops, returning and nested forks, numeric-for lifting and in-place closure inlining; no benchmark workload changes shape | run 48178328672 on 6bae1af: 5-run medians sum to 60.61 ms with every workload verified (arith 6.00, functions 20.34, decoder 17.51, dispatcher 2.49, mixed 6.03, closed 5.96, region 2.28). 11% above the v0.16.0 run (54.61 ms) although every change count is identical; the unchanged verify stage is 3-20% slower on all seven workloads (slower runner), while transform rose most on the function- and loop-heavy workloads (mixed 2.25 -> 3.56 ms, functions 8.25 -> 9.56 ms), consistent with the new shape checks; the split is not measurable without a same-runner A/B, so no speed claim is made |
| 2026-12-07 | v0.16.0 release: scalar range dispatch trees, repeat-loop and guarded-exit lifting, multi-target state updates, the surplus-value and integral-math fixes, and content-aware verification; no synthetic workload changes shape | run 47850729308 on 91f2e5a: 5-run medians sum to 54.61 ms with every workload verified (arith 5.48, functions 18.41, decoder 15.83, dispatcher 2.35, mixed 4.67, closed 5.66, region 2.21). 36% below the v0.15.2 run (84.90 ms) and 11% below the unusually fast v0.15.1 run (61.57 ms), but all seven workloads moved together (31-39% below v0.15.2) and their change counts are unchanged, so this is runner variance; no speed claim is made |
| 2026-12-06 | v0.15.2 patch release: reference `os.time`/`os.date`/`math.randomseed` shapes and the Luau `string.format` scanner; no benchmark workload calls those library paths | run 47698155738 on b8569dc: 5-run medians sum to 84.90 ms with every workload verified (arith 8.84, functions 28.40, decoder 24.76, dispatcher 3.83, mixed 7.31, closed 8.20, region 3.57). 38% above the unusually fast v0.15.1 run (61.57 ms) and 11% above v0.15.0 (76.48 ms), but all seven workloads shifted together, their change counts are unchanged and none of them calls the changed library paths, so this is runner variance; no speed claim is made |
| 2026-12-06 | v0.15.1 patch release: Luau argument-diagnostic wording, the missing-argument checks and the `math.random` reference shapes; no benchmark workload changes shape | run 47672838892 on 1fe587a: 5-run medians sum to 61.57 ms with every workload verified (arith 6.59, functions 21.57, decoder 17.18, dispatcher 2.50, mixed 5.27, closed 6.10, region 2.36). This is 19% below the v0.15.0 run (76.48 ms) although the release changes only library diagnostics, so the difference is runner variance; no speed claim is made |
| 2026-12-06 | v0.15.0 release: field-installed handler tables, the per-profile verification budget and reference edge-semantics fixes; no benchmark workload changes shape | run 47656736187 on 01673f9: 5-run medians sum to 76.48 ms with every workload verified (arith 7.31, functions 26.30, decoder 22.42, dispatcher 3.27, mixed 6.43, closed 7.72, region 3.03). 1.3% below the v0.14.1 run (77.48 ms), which is within run-to-run noise; `functions` spans 25.83-28.25 ms, so no speed claim is made |
| 2026-12-06 | v0.14.1 release: dead-slot traversal, ignored trailing arguments, literal metatable replay and metatable-aware verification; no benchmark workload changes shape | run 47624154440 on f4abcac: 5-run medians sum to 77.48 ms with every workload verified (arith 7.29, functions 26.00, decoder 22.32, dispatcher 3.45, mixed 7.19, closed 7.91, region 3.32). Within 0.7% of the v0.14.0 run, which was treated as noisy runner evidence; the narrower spreads here (decoder 22.06-23.55 ms, functions 25.20-26.71 ms) support that reading, and no speed claim is made |
| 2026-12-06 | v0.14.0 release plus the prototype-escape fix on b74acd3: recursive table-flow model, nested hand-out taints and the dialect key-zero rule; no benchmark workload changes shape | run 47608460654 on b74acd3: 5-run medians sum to 78.02 ms with every workload verified (arith 7.82, functions 26.78, decoder 22.59, dispatcher 3.44, mixed 6.46, closed 7.83, region 3.10). The run overlapped a pull-request CI build on the same runner pool, and arith and functions both exceed their v0.13.0 ranges, so this is recorded as noisy evidence, not a 9% regression |
| 2026-12-06 | v0.13.0 release commit: nested literal table folding, numeric and positional handler keys, dialect constructor field order and the Luau shortest-tie fix; the recursive table model reaches the immutable constructor path, not the flow pass | run 47586321792 on 0e3f835: 5-run medians sum to 71.38 ms with every workload verified (arith 5.74, functions 19.29, decoder 23.53, dispatcher 3.95, mixed 8.37, closed 7.10, region 3.41). 6.0% below the v0.12.0 run, but `decoder` alone spans 16.33-39.18 ms across its five repetitions and `mixed` 6.97-9.36 ms, so the spread is runner variance and no speed claim is made |
| 2026-12-05 | v0.12.0 release commit: nested handler closures, verbatim return-site copies, protected decoder calls and the widened compile-time decoding surface; no benchmark workload enters these proofs | run 47536216419 on 713f1f5: 5-run medians sum to 75.92 ms with every workload verified (arith 7.67, functions 25.16, decoder 22.49, dispatcher 3.37, mixed 6.47, closed 7.71, region 3.04). Within 0.5% of the v0.11.0 run (76.28 ms); the spread is runner variance and no speed claim is made |
| 2026-12-05 | v0.11.0 release commit: effectful dispatcher transitions, state-read soundness fixes, handler `continue`/`goto` hardening and the literal-table preparation | run 47499284756 on 296c01b: 5-run medians sum to 76.28 ms with every workload verified (arith 7.65, functions 26.10, decoder 21.88, dispatcher 3.35, mixed 6.46, closed 7.85, region 3.00). A second 5-run benchmark of the same commit (47497689248) measured 146.37 ms (arith 14.49, functions 59.04, decoder 37.24, dispatcher 8.44, mixed 9.48, closed 11.37, region 6.31). Both runs report identical change counts and verify every workload, so the difference is runner variance and no speed claim is made |
| 2026-12-05 | v0.10.0 release commit: table results from pure decoders, dispatcher state reads, handler `continue` and `goto`, and the randomized snapshot state-read family; no benchmark workload enters these proofs | run 47485274011 on 2c06dda: 5-run medians sum to 101.00 ms with every workload verified (arith 9.47, functions 33.12, decoder 29.44, dispatcher 4.78, mixed 8.85, closed 11.20, region 4.14). Within 1.4% of run 47467256505 (99.60 ms) on the v0.9.0 line; the increase is concentrated in `closed` (+1.39 ms), a workload that never enters the changed passes, while `functions` and `arith` got faster, so the spread is runner variance and no speed claim is made |
| 2026-12-05 | v0.9.0 release commit: order-independent table construction, its closed-region replay, handler fields installed from a local function and the randomized construction family; no benchmark workload enters the new proof | run 47467256505 on d337eb5: 5-run medians sum to 99.60 ms with every workload verified (arith 9.58, functions 33.52, decoder 29.11, dispatcher 4.61, mixed 8.73, closed 9.81, region 4.24). Within 0.1% of run 47417730918 (99.70 ms) on the v0.7.0 release line; `functions` is 0.5 ms slower and `closed` 1.5 ms faster than the v0.8.0 line; no workload exercises the construction proof and both workloads predate it, so the spread is runner variance and no speed claim is made |
| 2026-12-05 | v0.8.0 release commit: assignment-built and captured handler tables, vararg and explicit-self expansion, upvalue refresh and wrapper-free straight-line copy; no benchmark workload enters the handler pass | run 47449648039 on 7b6f1ff: 5-run medians sum to 100.95 ms with every workload verified (arith 9.72, functions 32.98, decoder 29.23, dispatcher 4.61, mixed 8.96, closed 11.36, region 4.09). Within 1.3% of run 47417730918 (99.70 ms) on the v0.7.0 release line; the difference is concentrated in `closed` and `mixed`, which never enter the handler pass, so the spread is runner variance and no speed claim is made |
| 2026-12-04 | v0.7.0 release commit: handler upvalue support, arity fixes, `_ENV` guard, upvalue-write and randomized dispatch tests | run 47417730918 on 0169b73: 5-run medians sum to 99.70 ms with every workload verified (arith 9.71, functions 32.83, decoder 29.22, dispatcher 4.48, mixed 8.50, closed 10.88, region 4.07). Within 0.5% of run 47396447673 (99.16 ms) on the same code line, so the added tests and guards did not change the measured cost. The 59.40 ms run 47387504965 was a faster runner: two later runs of the same line agree with each other, not with it, and no cross-runner speed claim is made |
| 2026-12-04 | v0.7.0 final code: oversized handler return lists stay unexpanded and handler bodies with loops are copied; no benchmark workload enters the handler pass | run 47396447673 on df76f65: 5-run medians sum to 99.16 ms with every workload verified (arith 9.49, functions 33.21, decoder 28.91, dispatcher 4.54, mixed 8.52, closed 9.82, region 4.65). A second run of nearly identical code (47392733882 on 1bc2eb1) measured 107.22 ms. Every workload is 1.6-1.9x slower than run 47387504965 on 9ab5f8b, including `arith`, which never enters the changed pass, so the spread is runner variance; no speed claim is made from a cross-run difference |
| 2026-12-04 | v0.7.0 release line: dispatch-table handler summary, default-arm dispatcher recovery, per-asset release digest, workspace failure locator, reference `pairs` lookup | run 47387504965 on 9ab5f8b: 5-run medians sum to 59.40 ms with every workload verified (arith 5.86, functions 20.81, decoder 16.84, dispatcher 2.58, mixed 4.93, closed 6.03, region 2.35). This is a fresh benchmark-runner baseline after the handler pass, not a controlled A/B; the next release line uses it as the reference and a controlled comparison is required before claiming a speed change |
| 2026-12-04 | v0.6.0 release line: closed-region evaluation, flow-sensitive table folding, API authentication and cooperative cancellation | controlled same-runner A/B against the v0.5.0 tree (run 47320223525, three alternating rounds): sum of per-workload medians 73.05 ms -> 75.38 ms (+3.2%). `functions` 24.51 ms -> 25.92 ms (+1.41 ms, +5.8%) accounts for most of the increase; the other six workloads add 0.92 ms together (`dispatcher` 3.27 -> 3.44 ms, `closed` 7.33 -> 7.48 ms, `arith` unchanged at 7.32 -> 7.28 ms). The release run on a faster runner measured 61.18 ms aggregate, so cross-run numbers use the same-runner comparison, never the absolute spread |
| 2026-12-03 | v0.5.0 release line: nested helper inlining, table folding, reference-accurate diagnostics, planned-capability matrix | 5-run medians 7.15 ms (arith), 23.29 ms (functions), aggregate 69.33 ms with every workload verified; the closed loop now unrolls structurally (2,403 rewrites) instead of folding only through whole-program execution |
| 2026-12-02 | Executable `getfenv`/`setfenv` function environments | within run-to-run noise: 5-run medians 7.92 ms (arith), 27.09 ms (functions), aggregate 72.34 ms with every workload verified; native-call frame bookkeeping adds one reference clone per call |
| 2026-12-02 | Scope-aware library dialect inference | no measurable regression on any workload: 5-run medians 8.63 ms (arith), 26.49 ms (functions), aggregate 72.94 ms with every workload verified |
| 2026-12-01 | Reference Lua differential corpus widened to 16 families | 3,000 randomized programs match Lua 5.4.6 byte for byte, including `string.pack`, `utf8`, pattern captures, `__index` chains and integer/float edge cases |
| 2026-12-01 | Dialect detection reads the parsed tree and core reuses that chunk | the second full parse per run is gone; medians refreshed to 9.43 ms (arith) and 26.57 ms (functions), every workload still verified |
| 2026-12-01 | Sandbox releases `_G` and inherited chunk environments on teardown | a 45,000-case sweep no longer retains every run: 5,000 cases per family peak at 57-829 MB (was 23 GB) |
| 2026-12-01 | Immutable table-field loop induction (R7) | a `while`/`repeat` counter in a confined constructor table unrolls; `q2c_midloop_table` folds 263 bytes to 27 with 31 changes |
| 2026-12-01 | Order-independent `pairs` reductions (R6) | a certified integer fold over a confined table folds in whole-program and prefix evaluation; `h1`/`h2`/`pr14` now collapse to literal returns |
| 2026-12-01 | Closure-table dispatch and goto-aware prefixes (R2/R3) | direct `ops[k]()` calls and handler tables fold; a goto that stays inside the prefix no longer blocks it |
| 2026-12-01 | Grammar-directed printer fuzzing (1500 cases) | two printer defects fixed: a negated negative literal printed as a `--` comment, and a Lua-mode if-expression did not re-print to a fixed point |
| 2026-12-01 | Exact mixed int/float folding and Lua modulo | no measurable effect on the six workloads; the corner cases are covered by `baka-transform` tests |
| 2026-12-01 | Unflatten refuses a dispatcher whose state table escapes | adds one value scan per statement; the dispatcher median stays at 3.15 ms |
| 2026-11-30 | Pure Lua callbacks in library folding | `string.gsub` with a self-contained replacement function folds; the `gap-p4` probe reduces to `return "HELLO"` |
| 2026-11-30 | Bounded while-loop unrolling | a literal-counter `while` loop is unrolled like a numeric `for`; the `gap-p2` bytecode interpreter now folds to `return 24` under `--no-whole-program` |
| 2026-11-30 | Handler-table dispatchers are linearised and their dead closures pruned | `gap-p1`/`gap3-h1`/`gap2-g3` now print `return 13`; the reachability scan keeps capture lists from blocking constant folding; the structural randomized suite covers 42 more cases |
| 2026-11-30 | Pure library calls now fold without requiring a literal table argument | `string.find`/`char`/`sub` chains and `table.concat` over literal arrays fold structurally, fixing the base64 decoder probe |
| 2026-11-30 | Whole-program evaluation added for closed, pure chunks | the `closed` workload folds a 400-iteration loop to one literal in 0.16 ms of transform time; the purity proof adds a fixed sub-millisecond scan to every run |
| 2026-11-30 | Decoder evaluation ignores dead upvalues | decoders fold after their captured literal table has been folded |
| 2026-11-30 | Compile-time evaluation calls the lowered function directly instead of printing and reparsing it | functions workload 794 ms -> 16 ms (49x); decoder transform 8.1 ms -> 4.4 ms |
| 2026-11-30 | Dispatcher recovery accepts a default `else break` and inherits initialisations into `do` blocks | dispatcher workload 0 -> 148 rewrites, 3.4 ms -> 2.6 ms |
| 2026-11-30 | Dialect detection weighted by syntax instead of substrings | plain Lua no longer reported as Luau |

## Interpreting the numbers

- Throughput is bytes of input per second for one complete pipeline pass. It is
  intentionally end-to-end and includes verification; transformation-only
  throughput is higher.
- Small inputs are verification-bound. Large inputs are parser- and
  transform-bound.
- The benchmark does not measure the HTTP layer. API overhead is dominated by
  JSON serialization and is measured separately by the HTTP integration tests.

## Randomized correctness score

The randomized suite generates semantics-preserving obfuscation from a seed and
requires: verified status, decoder removed, dispatcher removed, and identical
observable output. The default suite runs 495 cases in parallel inside
`cargo test`, spread over 17 families. The capability claim was stress-verified
with `BAKA_FUZZ_CASES=10000` per family, one family per process, for the families
that existed on 2026-12-01; the 5,000-case sweep peaked at 829 MB for the largest
family. Current default result: 495/495 cases across 17 families -
dispatcher (default break, break branch, do-wrapped, snapshot table state,
per-iteration snapshot state reads, direct table state, string/boolean states,
goto loops, guard dispatchers, nested guards, handler tables), pure and effectful
transition helpers, bounded while bytecode interpreters (including extended pure
bodies), repeat/until counters, ordered ipairs arrays, long library-driven
payload builders, gsub function callbacks, payload, buffer, dead-table and
literal-library-table shapes. The suite is part of `cargo test`.
