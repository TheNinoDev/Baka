# AGENTS.md

Operating rules and orientation for anyone (human or agent) changing BAKA.

## What this project is

BAKA is a local, portable semantic recovery engine for obfuscated Lua and Luau.
It parses the source into a structured IR, proves facts about it, applies only
rewrites whose preconditions hold, prints readable source and then verifies the
result by executing the original and the output side by side in a sandbox.

It ships as a single BAKA.exe with three front ends that share one engine:

- desktop: `BAKA ui` opens the bundled workspace in its own native window;
- headless: `BAKA serve` exposes the JSON API;
- terminal: `BAKA deobfuscate | analyze | verify | run | fetch | bench`.

No network service, language model or cloud API is involved in reconstruction
(see [AI_USAGE.md](AI_USAGE.md) for the optional local naming hint).

## Hard rules

1. **Never execute untrusted code outside the sandbox.** The runtime has step,
   memory and output limits, no filesystem, no process and no network access.
2. **Never fake a result.** If a rewrite cannot be proven safe, keep the input.
   If verification fails, return the faithful reprint and set `ok = false`.
3. **No obfuscator signatures.** Detection and recovery must work from syntax,
   data flow and literal values, not from names, string fingerprints or hashes.
4. **No sample-specific fixes.** A test case may motivate a general rule; it may
   never be special-cased in the engine.
5. **Conservative rewrite order.** A transform runs only when its precondition
   is proven on the MIR. Rejection is always safe; acceptance is not.
6. **Honest capability claims.** `crates/baka-core/src/capabilities.rs` is the
   single source of truth for what the engine can and cannot do. Update it with
   the code, not after it.
7. **Portability.** The release artefact is one executable with embedded assets.
   Do not add runtime dependencies on Node, Python, a JIT or a bundled browser
   engine. The desktop window uses the operating system webview through Tauri
   (WebView2 on Windows); the engine remains fully usable without it through
   the CLI and the headless API.

## Repository map

| Crate | Responsibility |
| --- | --- |
| `baka-parser` | lexer, union Lua 5.1-5.4 / Luau parser, AST, dialect detection |
| `baka-ir` | structured MIR types and AST to MIR lowering |
| `baka-analysis` | facts (defs/reads/capture), call graph, metrics, findings, walk helpers |
| `baka-transform` | constant propagation, folding, flow-sensitive table folding, inlining, loop unrolling, decoder evaluation, dispatcher recovery, closed-prefix evaluation, DCE, whole-program evaluation |
| `baka-codegen` | precedence-aware printer with Lua/Luau dialects and output modes |
| `baka-rename` | optional local-model naming hints for already-reconstructed locals ([policy](AI_USAGE.md)) |
| `baka-verify` | reparse, re-lower, printer fixed point, sandboxed differential execution |
| `baka-runtime` | limited MIR interpreter, standard library (including Luau buffer), Roblox simulation |
| `baka-fetch` | hardened HTTP(S) fetching (blocking, called from worker threads) |
| `baka-diagnostics` | shared diagnostic type, ordering, rendering with caret snippets |
| `baka-core` | engine orchestration, report schema, capabilities, engine tests |
| `baka-api` | axum router, job store, server-sent events, embedded workspace assets |
| `baka-cli` | argument parsing, terminal output, launcher, benchmark suite |
| `baka-desktop` | Tauri window that hosts the workspace against a loopback API |
| `baka-ui` | static HTML/CSS/JS compiled into the binary |

Dependency direction is acyclic: parser -> ir -> analysis -> transform -> codegen
-> verify -> core -> api/cli. `baka-rename` is an optional side step between
transform and codegen. The runtime depends on ir and parser only.

## Pipeline

1. **Input preparation** - size limit, binary rejection, BOM and shebang handling.
2. **Parse** - lexer and recursive-descent parser for the Lua/Luau union.
3. **Lower** - resolve every name to a globally unique `VarId` or `FuncId`,
   materialise evaluation order and multiple-return truncation.
4. **Analyze** - facts and metrics before any rewrite.
5. **Transform** - fixpoint over the enabled structural passes, with a round
   budget. Every pass reports real change counts; a pass that changes nothing is
   not counted. An impure main chunk first folds its longest deterministic
   prefix into literal locals and replayed output (`closed_prefix`), then a
   closed, pure main chunk is folded once to its primitive returned values and
   replayed output (`whole_program`).
6. **Name** - optional `baka-rename` step: when a local model is configured or
   the binary embeds one, ask it for a readable name for each obfuscated local
   and store the accepted suggestion as a printer hint. Off in normal builds;
   the AI release archives enable it. It never changes the MIR before
   verification and never affects the differential result. See
   [AI_USAGE.md](AI_USAGE.md).
7. **Print** - precedence-aware, dialect-aware emission.
8. **Verify** - reparse the output, re-lower it, print to a fixed point and run
   original and output under deterministic profiles in the sandbox.
9. **Report** - status, timings, diagnostics, notes and (optionally) analysis.

## Semantics invariants

- Evaluation order is explicit in the MIR: receiver before arguments, arguments
  left to right, assignment target prefixes before values, values before stores.
- In an expression list, only the last call keeps all its returns; earlier calls
  are truncated to one value (`Expr::Truncate`). The lowering does this, not the
  printer.
- Closure capture is resolved at lowering time; a captured local is never
  treated as a copy.
- Compound assignment to an index lowers through synthetic temporaries so the
  receiver and key are evaluated exactly once.
- Numbers are modelled as `Literal::Int(i64)` or `Literal::Num(f64)`. Integer
  formatting follows Lua 5.3+ when the value is an integer; division produces a
  float. This approximation is documented in `ENGINE_CAPABILITIES.md`.
- `goto` and labels are preserved; Luau `continue` is lowered to a goto at the
  end of the loop body.
- A Luau if-expression is lowered to an immediately invoked closure, which
  preserves short-circuiting and single evaluation.

## How to work in this repository

Build and check:

```powershell
cargo build --release -p baka-cli
cargo check --workspace
```

Run all tests. The harness may suppress cargo's test output, so the reliable
evidence is the exit code, or run the built test executables directly:

```powershell
cargo test --workspace --no-run
# then run target\\debug\\deps\\<name>.exe
```

The engine-level suite is `crates/baka-core/tests/engine.rs` and the randomized
obfuscation suite is `crates/baka-core/tests/randomized.rs`. Both are expected to
stay green; a failure there is a semantic regression, not a formatting change.

Benchmarks:

```powershell
cargo build --release -p baka-cli
.\\target\\release\\BAKA.exe bench --runs 5
.\\target\\release\\BAKA.exe bench --runs 5 --json
```

## GitHub issues and releases

GitHub is the external work queue: <https://github.com/TheNinoDev/Baka>.

- Check open issues at the start of every work session and again after every
  completed task, with `gh issue list -R TheNinoDev/Baka --state open`.
- Treat an issue as actionable when it is assigned to `TheNinoDev`, was opened
  by `TheNinoDev`, or carries a maintainer-verified label such as `verified`,
  `confirmed` or `accepted`. Implement the fix or the requested task; never
  dismiss a real report as a limitation without checking it against the
  engine.
- When the work is implemented, tested and pushed, close the issue with
  `gh issue close <number> -R TheNinoDev/Baka --comment "<what changed, tests,
  commit or release>"`. An issue is done only when the change is on `main`; it
  is not done because the report was read.
- Never close an issue for work that was not done. If an issue cannot be fixed,
  leave it open and record the limitation in `ROADMAP.md` and
  `ENGINE_CAPABILITIES.md`.
- Keep the published repository current: every release state gets a GitHub
  release with curated notes from `CHANGELOG.md`, the checksummed Windows
  archive and a matching tag. Follow `RELEASING.md`.

## Adding a transform

A new pass must:

1. State its precondition in the module doc comment.
2. Prove that precondition on the MIR (facts, literal checks, whitelists).
3. Refuse on any doubt: goto/labels, closures, metamethods, aliasing, unknown
   globals, table iteration order.
4. Return a change counter that reflects actual rewrites.
5. Add a positive test (rewrite happens) and a refusal test (rewrite does not).
6. Pass the adversarial cases: multi-return, varargs, error order, captures.

## Adding a runtime library function

- It must be deterministic for a given sandbox seed and inputs.
- Time, randomness, host IO and real network stay unsupported or simulated and
  must be recorded with `note_simulated` rather than silently invented.
- Never whitelist a new function for compile-time evaluation unless it is pure,
  deterministic and independent of table iteration order.

## Known limitations (kept current)

- VM bytecode interpretation is detected, not lifted. See `ROADMAP.md`.
- Coroutines are eager: `yield` records a simulation note instead of suspending.
- `load`/`loadstring` accept UTF-8 text only. `load` also accepts a reader
  function (pieces are concatenated until nil or an empty string) and the
  `mode` argument; a table environment is applied, `load` without one uses the
  global environment, `loadstring` uses the thread environment, and a non-table
  or explicit nil environment is refused. Binary chunks, `loadfile` and
  `dofile` are refused, and loading is bounded to 64 chunks per run with nesting
  limited by the sandbox stack depth.
- `require` returns an empty table with an unsupported note.
  `getfenv`/`setfenv` model per-function and thread environments over live
  closures, and Lua 5.2+ `_ENV` is a lexical binding: `local _ENV` redirects
  free names, an implicit `_ENV = t` rebinds the shared chunk cell, and a loaded
  chunk keeps that cell as a real upvalue across calls. Luau has no implicit
  `_ENV`. Changing the environment of a C function is refused.
- Whole-program evaluation refuses direct table iteration because Lua and Luau
  leave iteration order unspecified.
- Verification is path-based evidence, not a formal proof.
- Roblox raycasts, terrain and physics return documented empty results.
- Luau `buffer` values use native byte order and truncating integer writes,
  matching Luau; allocation is capped by the sandbox string budget.
- The desktop window requires the system WebView2 runtime on Windows. Without
  it, `BAKA ui` reports the missing runtime and the CLI and headless API remain
  fully functional.

## Definition of done

A change is done when the workspace compiles without warnings, every test binary
passes, a representative obfuscated sample is reconstructed and verified, the
capability matrix and docs match the new behaviour, and performance did not
regress on `BAKA bench`.
