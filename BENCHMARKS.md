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
| Binary | BAKA.exe, 16.0 MB (BAKA-dev.exe, 16.3 MB) |

Reproduce with:

```powershell
cargo build --release -p baka-cli
.\\target\\release\\BAKA.exe bench --runs 5
.\\target\\release\\BAKA.exe bench --runs 1 --json
```

## Workloads

| Name | Bytes | What it exercises |
| --- | --- | --- |
| arith | 11,535 | 400 constant-propagated arithmetic statements (2,002 rewrites) |
| functions | 13,105 | 120 single-return helpers, 120 calls, inlining + folding |
| decoder | 2,041 | 60 encoded strings through a pure decoder closure |
| dispatcher | 2,932 | 48-state literal dispatcher with a default break |
| mixed | 6,042 | 40 blocks of branches, loops and assignments |
| closed | 76 | one 400-iteration loop, foldable only by executing the whole chunk |
| prefix | 105 | a decoder table built before an unknown host global, foldable by prefix evaluation |

## Results (5 runs, median)

| Workload | Median | Min | Max | Changes | Throughput | Status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| arith | 10.01 ms | 9.31 ms | 10.87 ms | 2,002 | 1.15 MB/s | verified |
| functions | 30.49 ms | 26.49 ms | 31.88 ms | 602 | 0.43 MB/s | verified |
| decoder | 21.79 ms | 21.53 ms | 26.92 ms | 124 | 0.09 MB/s | verified |
| dispatcher | 3.83 ms | 3.29 ms | 4.79 ms | 149 | 0.77 MB/s | verified |
| mixed | 7.69 ms | 6.84 ms | 8.57 ms | 1,002 | 0.79 MB/s | verified |
| closed | 3.31 ms | 3.20 ms | 4.54 ms | 1 | 0.02 MB/s | verified |
| prefix | 3.21 ms | 2.83 ms | 3.71 ms | 3 | 0.03 MB/s | verified |

Aggregate: 35,836 bytes in 80.35 ms, 0.45 MB/s per full pipeline pass including
verification. Every workload verified. The `closed` and `prefix` workloads are
tiny but verification-bound: the sandbox runs the original loop and the literal
output for every profile.

## Stage breakdown (1 run)

| Workload | Parse | Analyze | Transform | Codegen | Verify | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| arith | 1.01 | 0.87 | 4.55 | 0.02 | 3.25 | 10.53 |
| functions | 1.20 | 1.39 | 14.61 | 2.39 | 14.58 | 35.05 |
| decoder | 0.25 | 0.04 | 5.14 | 0.04 | 19.53 | 25.21 |
| dispatcher | 0.19 | 0.06 | 0.54 | 0.02 | 2.52 | 3.49 |
| mixed | 0.53 | 0.39 | 4.37 | 0.08 | 3.82 | 9.61 |
| closed | 0.02 | 0.00 | 0.24 | 0.01 | 2.76 | 3.08 |
| prefix | 0.06 | 0.01 | 0.53 | 0.02 | 2.92 | 3.58 |

Milliseconds. Verification dominates small inputs because it executes up to 10
sandbox runs (5 profiles for the original and the output, plus determinism
checks). Transform dominates the helper workload because 120 calls are inlined.

## Regression history

| Date | Change | Effect |
| --- | --- | --- |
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
observable output. The default suite runs 309 cases in parallel inside
`cargo test`; the current capability claim is additionally stress-verified with
`BAKA_FUZZ_CASES=5000` for every family, one family per process, where the
largest peak working set was 829 MB and every family passed. Current default
result: 309/309 cases across nine families -
dispatcher (default break, break branch, do-wrapped, snapshot table state, direct
table state, string/boolean states, goto loops, guard dispatchers, nested guards,
handler tables), bounded while bytecode interpreters (including extended pure
bodies), repeat/until counters, ordered ipairs arrays, long library-driven payload
builders, gsub function callbacks, payload, buffer, dead-table and
literal-library-table shapes. The suite is part of `cargo test`.
