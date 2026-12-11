# ARCHITECTURE.md

BAKA is a semantic recovery engine for Lua and Luau. This document describes how
the pieces fit together and where the proof obligations live.

## Design in one paragraph

Parse the union of Lua 5.1-5.4 and Luau into an AST, lower it to a structured
MIR with globally unique variables and functions, compute conservative facts,
apply semantics-preserving rewrites to a fixpoint, print readable code and
verify the printed code against the original by sandboxed differential
execution. Nothing in the pipeline pattern-matches an obfuscator. Recovery comes
from literal values, data flow and control-flow shape.

## Crate graph

```text
baka-parser ──> baka-ir ──> baka-analysis ──> baka-transform ──> baka-codegen
                    │                                │                  │
                    ├──────────────> baka-runtime <─┴──> baka-verify <──┘
                    │                                   │
baka-diagnostics <──┴───────────────────────────────────┴──> baka-core
                                                                 │
                                                        baka-api ─┴─ baka-cli
                                                            │
                                                        baka-ui (assets)
```

`baka-desktop` sits beside `baka-cli`: on a non-Android desktop it draws the
workspace with Rune and calls the engine crates in process, with no server or
webview; on Android it starts an ephemeral loopback server and hosts the HTML
workspace in the system Android WebView. The Android build compiles the crate as
a shared library that the generated JNI launcher loads.
`baka-update` is a leaf crate used by `baka-api` and `baka-cli`; it reads the
fixed GitHub release channel and never touches the engine or the sandbox.
`baka-rename` is an optional side crate used by `baka-core` only for the
explicit naming action: it can ask an embedded/local GGUF model or a hosted
provider for readable names of already-reconstructed locals and stores accepted
suggestions as printer hints. It is absent from normal builds; the AI release
archives embed SmolLM2 and unlock the Renamer tab. It depends on `baka-ir`,
`baka-analysis` and `baka-codegen`, is never called by `deobfuscate`, `analyze`,
`verify` or `run`, and cannot change the verifier's result. The complete policy
is in [AI_USAGE.md](AI_USAGE.md).

## Parser

- Hand-written lexer. Tokens carry byte spans. Long brackets, Lua 5.1 short
  escapes, Luau interpolated strings and numeric forms (hex, floats, binary integer literals)
  are handled at this layer.
- Recursive-descent parser for the union grammar: type annotations, generics,
  compound assignment, `continue`, if-expressions, type assertions (`::`),
  goto/labels, varargs, method declarations, table constructors.
- `::` is ambiguous between a Luau type assertion and a Lua label. The parser
  looks ahead for the label shape `::name::` at statement boundaries before
  treating it as an assertion.
- Only a name or a parenthesised expression (and a chain built from one) may
  carry an index, field, method or call suffix; literals, table constructors,
  closures and if-expressions must be parenthesised. A type assertion is the
  exception and may follow any expression. Without this boundary a function
  literal's `end` would swallow the next statement's assignment target.
- Nesting depth is bounded; excessively deep input is rejected with a located
  error instead of overflowing the stack.
- Dialect detection is heuristic and only affects the default output dialect.
  Strong evidence (pragmas, Luau-only syntax) outweighs weak evidence (Roblox
  API usage); plain Lua with `local function` is not mistaken for Luau.

## MIR

The MIR is structured, not SSA-flattened. It preserves loops, branches and block
structure while making names, evaluation order and returns explicit.

- Every local, parameter and upvalue has a unique `VarId`; every function has a
  unique `FuncId`. Shadowing is resolved away.
- Globals stay `Expr::Global` so their dynamic lookup semantics are preserved.
- `Place` distinguishes variable assignment from index assignment.
- Expression lists model Lua's multiple-return adjustment explicitly.
- Closures are `Expr::Closure(FuncId)`; the function table owns the bodies.
- Source spans are kept on statements and expressions for diagnostics.

## Analysis

`baka-analysis` computes:

- per-variable definition and read counts, captured/captured-write flags;
- the closure bound to each variable (`closure_of_var`);
- per-function call sites and a call graph;
- program metrics (statements, expressions, branches, loops, cyclomatic
  complexity, literal inventory, an obfuscation score);
- findings: suspicious literal entropy, decoder-shaped functions, dispatcher
  shapes, dynamic loading and similar behavioural signals;
- a behavioral capability inventory: resolved API paths for process, network,
  filesystem, dynamic code, environment, Roblox and anti-analysis capabilities,
  literal URLs and webhook endpoints, and a deterministic 0-100 breadth score
  (capability breadth, never a verdict of intent).

Facts are conservative; every transform re-checks the exact property it needs
instead of trusting a global summary.

## Transform passes

All passes live in `baka-transform` and are applied in a fixpoint loop. Each
returns a change count; the loop stops when a full round changes nothing, or at
the configured round budget.

| Pass | Precondition | Effect |
| --- | --- | --- |
| `constprop` | single definition, no capture, no intervening write, branch refinement | substitutes known literals |
| `simplify` | operands are literals / algebraic identity | folds arithmetic, comparison, concat, bitwise, boolean short-circuit |
| `tableflow` | a single-definition literal table that never escapes; every read is a literal-key read, `#t`, `table.concat`, `rawget`/`rawlen` or a computed-key read, and every write a literal-key store or a modelled `setmetatable`, `rawset`, `table.insert`/`remove`/`sort`/`move` on a literal-key path; branch and loop states agree or contribute only unknown cells | substitutes literal-key reads, array lengths, `table.concat`, `rawget` and `rawlen` from the tracked contents, and makes a cell unknown when a hand-out, a computed key, an unmodelled write or a disagreeing join can expose it |
| `evalcalls` | captures are literals or pristine library aliases, no nested closures, no global writes, no banned calls, literal/table arguments, no reachable library mutation; a pure standard-library call has literal, fully literal-table or pure-callback arguments | executes the named closure or IIFE through `baka_runtime::call_module_function`, or a whitelisted library member through `call_library_function`/`call_library_function_with_callbacks`, and inlines the primitive values (the first value when truncated, every value in a trailing list position) |
| `inline` | single-return closure, never used as a value, each parameter used at most once, no closure inside | substitutes the call |
| `closed_region` | the main chunk is not fully closed and a statement sequence forms a closed region: every statement before it is environment-neutral (a checked pure statement, or a host read whose result is discarded or held in a local the region never reads), and the region has no global or library write, only known deterministic globals and foldable library calls, literal `load` sources, no `getmetatable`, no `setmetatable` outside `setmetatable(fresh_table, literal_metatable)`, no `rawset` outside a fresh region table, no uncertified direct table iteration (`pairs`, `next` or Luau generalized iteration may fold only under the order-independence proof; `ipairs` and `string.gmatch` are order-defined), array mutators only on a fresh local table, no type alias, no vararg, goto/labels only when the jump stays inside the region, and every closure body validates recursively | executes that region alone with a synthetic return of the locals the suffix can read, then replaces it by literal `print` calls for captured output and one `local` declaration holding the serialised values (primitives, literal tables with unique identity, a literal metatable reattached with `setmetatable`, or library paths); refuses if the rewrite would not change anything; a later fixpoint round can fold another region after the same host statement |
| `unflatten` | literal dispatcher over an int/string/boolean/nil local or table cell, selected by an equality chain or a binary-search range tree, or a backward-goto loop, or a handler table of single-use closures; a two-variable loop that tests a control flag while the arms advance a separate state local is the same shape, with a trailing falsy store into the flag as the exit and the flag read only by the condition; a state stored as an offset from an invariant base local is rebased to absolute values first when every use is a comparison or store of the offset and the base is neither written in the loop nor captured; all reads are dispatch conditions, finite transition set, no control flow that escapes the dispatcher (a `break` or `continue` inside a loop nested in an arm stays bound to that loop); an effect helper maps its first parameter to a literal state and is kept in the recovered sequence | traces the state order and emits straight-line code, promoting a trailing exit test to a guard, resolving redundant nested state guards and stopping at a returning leaf |
| `unroll` | numeric `for` with integer literal bounds, `for ... in ipairs` over a frozen literal array, `while` with a literal-initialised counter and literal comparison bound, `repeat/until` with a post-body counter test, or a uniquely labelled backward-goto loop whose trailing back edge tests the same kind of counter; one increment anywhere in the body (or a leading exit guard in a `while true` body); trip count <= 16 (<= 128 when the body writes no global and only calls proven pure library members), no other counter write, no escaping break/continue/goto, no captured loop or body local | emits one copy per iteration with the loop variable substituted (an ipairs copy binds its value literal in a fresh scope); a while, repeat or goto copy also carries the increment so the final counter value is preserved |
| `dce` | unreachable after return/goto/break, unused pure binding, pure expression statement, dead literal table, unreachable closure body | removes the statement, table and stores, or closure body and capture list |
| `whole_program` | main chunk is closed: no unknown globals, main-chunk varargs, unknown loads, uncertified direct table iteration, library or global writes or impure calls; a certified reduction may use `pairs`, `next` or generalized iteration; every literal loaded source parses and is recursively pure | executes the chunk once with the stable-string certificate and replaces the body with its returned literal values, including literal tables, and one literal `print` per captured output line |

The unflatten pass accepts a dedicated `break` branch, a default `else
break` branch, a single dispatch branch with a terminating default, and a
dispatcher nested in `do ... end`. The state is an integer, string, boolean or nil
local, or a fresh local literal table with one fixed cell. A table cell is read
through a per-iteration snapshot local, tested directly in the conditions, or
used as the loop's exit test (`while t[1] ~= 0` / `until t[1] == 0`). Reads
are counted against the snapshot (when present), the condition tests and the
recognised updates, so any other observation of the table rejects the trace.

A next state may be a literal, an arithmetic step on the same state, a copy of
another cell whose value is still its proven literal initialiser, a lookup in a
fresh literal transition map (`state = next[state]`), or a shared update kept
after the branch chain instead of repeated in every branch. A tree of ordered
comparisons is walked against the traced state, and a range leaf resolves its
next state against the visit that reaches it; a leaf may instead return from
the enclosing function, which ends the recovered sequence. The initial state may
be one literal target of a declaration that also defines unrelated locals, and a
state update may share its multiple assignment with other targets (`pc, x =
next, value`), which are emitted at the same position with state reads
substituted; such an update may then only read the state or its snapshot. It may
also come from an effect helper collected from the module: a closure that maps
its first parameter to a literal state through a flat comparison chain, but may
write captured locals, call functions and contain nested control flow. The
recovered sequence keeps the call with the literal state as its first argument
and passes every other argument unchanged, so its effects run in the original
iteration position; a helper that captures the dispatcher state is refused. A
dispatch table of closures is linearised when every handler is a fresh closure
stored only in that table and called only by the dispatcher, so no closure
identity escapes.
A closure supplied as an argument to a pure library call (for example a
`string.gsub` replacement function) can be materialised as a runtime callback
when it passes the decoder purity proof; its literal captures are installed in a
fresh root frame. A backward goto whose only edges leave the body or return to
its label becomes a `while true` loop with a `break`, and a while-true
dispatcher whose exit test trails the branch chain is treated as a guarded
loop. A transition map is refused when it is captured, mutated, or read anywhere
except the consumed updates; a missing key is `nil`, which ends a truthiness
loop. The pass inherits provably-initialised state into do/if blocks but not
into loop bodies, where the initialisation may be stale on the next iteration.

A dispatcher rewrite removes the handler table but leaves the handler closures
in the module as dead entries. Dead-code elimination prunes their bodies and
capture lists after each structural round; constant propagation ignores captures
of functions that no reachable `Expr::Closure` can create. This matters because
the linearised copy of a handler body would otherwise stay pinned by a capture
list that no longer corresponds to a creation site.

Whole-program evaluation runs once after the structural fixpoint. It re-proves
purity on the final MIR, executes the closed main chunk in the sandbox and
replaces the body with the literal returned values, including reconstructed
tables with a literal metatable reattached as an explicit `setmetatable`, and
one literal `print` per captured output line. Output that looks like
an address or a runtime diagnostics marker, replay that would be larger than the
program's own expression count, results containing functions or threads, errors,
budget exhaustion and any simulated or unsupported call are refused, and the
structural output is kept. Because Lua and Luau leave table iteration order
unspecified, an uncertified direct iteration refuses the fold; a loop that
reduces a confined literal table into one integer accumulator is sanctioned
under the `Int` certificate, for `pairs`, `next` and Luau generalized iteration
alike. `tostring` and `string.format` are admitted only with the stable-string
certificate: any object rendering aborts the run, so address text cannot enter a
replayed value even indirectly.

## Code generation

- A precedence table drives parenthesisation; the printer never relies on
  accidental association.
- Output modes: `faithful` (minimal normalisation), `clean` (readable default),
  `aggressive` (compact) and `analysis` (annotated for review).
- Dialects: Lua or Luau. Choosing plain Lua rejects Luau-only constructs instead
  of printing invalid code. `MatchInput` resolves to the detected dialect.
- Local names are sanitised against reserved words and collisions.
- A newline is not a statement boundary in Lua. Before a statement whose first
  token is `(`, the previous statement ends with `;`, so it cannot reparse as
  a call continuation of the previous expression.
- `continue` is emitted as a goto to a label at the end of the loop body.
- Luau if-expressions are emitted as immediately invoked closures in Lua mode.

## Verification

`baka-verify` proves what can be proven cheaply and reports the rest honestly:

1. Reparse the generated source. A parse failure is a hard failure.
2. Lower it again and print it to a fixed point. A difference means the printer
   is not stable for this program, which is reported.
3. Execute original and output in fresh sandboxes under a fixed set of
   deterministic vararg profiles.
4. Compare status, returns, captured output and normalized error messages.
5. Execute the original twice to detect nondeterminism.

Verdicts: `Verified`, `Unverified` (no decisive evidence either way),
`Mismatch` (a concrete behavioural difference) and `Failed` (output is broken).
The report labels the method and scope explicitly: path-based evidence, not a
formal equivalence proof.

If verification returns `Mismatch` or `Failed` and `fallback_on_mismatch` is on,
`baka-core` returns a faithful reprint of the input, sets `fallback_used` and
`ok = false`. A broken rewrite is never presented as success.

## Testing

CI runs `cargo test --workspace --locked` on every push to `main` and every pull
request; a green GitHub Actions run is the only accepted evidence. The
per-crate unit and integration suites include the transform pipeline, the
randomized obfuscation families and the engine-level differential suite. The
runtime also carries an optional Lua oracle:
`crates/baka-runtime/tests/lua_oracle.rs` runs every snippet in
`tests/data/lua_conformance.lua.txt` under a real Lua 5.4 executable and under
the sandbox and requires identical stdout. It is skipped and passes when no Lua
binary is available; `BAKA_LUA` points it at a specific interpreter. The Luau
differential suite (`luau_reference.rs`) works the same way with `BAKA_LUAU`.
Library error wording is not part of the Lua contract, so the corpus compares
outcomes and values rather than message text.

## Runtime

- Executes MIR directly: each function is compiled to a pc-indexed operation list
  with a reference-counted local cell per slot.
- Closures capture the defining frame, so upvalues are shared as in Lua.
- Limits: steps, wall-clock budget, output lines, table/string sizes and a task
  queue budget. Exceeding one yields `BudgetExceeded` or `Timeout`.
- Standard library covers base, string (including patterns and pack/unpack),
  table, math, os (deterministic subset), io (no host access), coroutine
  (stackful fibers), utf8, bit32, the Luau buffer library and a limited debug
  library.
- Buffers are a first-class `Value::Buffer(Rc<RefCell<Vec<u8>>>)` with
  Luau-compatible zero-based offsets, bounds errors, truncating integer writes,
  IEEE-754 floats and native byte order. Allocation is capped by the sandbox
  string budget, and a buffer has reference identity rather than value identity.
- Vectors are a first-class Luau value: three `f32` components behind a builtin
  metatable with component-wise arithmetic, `type`/`typeof` = `"vector"`,
  component equality (so `rawequal`, `==`, `table.find` and table keys compare
  by value), and the reference argument/index/compare/concat errors. The
  library and the type are absent from the Lua surface, like `buffer`.
- Roblox: deterministic `Instance` world with stable identity, properties,
  signals, tasks, vectors, CFrames, JSON, and honest empty results for
  raycasts/terrain/geometry. Unknown members return nil with a simulation note.
- Compile-time evaluation uses `call_module_function`, which invokes a lowered
  function directly instead of printing and reparsing a call. A captured
  pristine library alias is bound to the sandbox's own library table through
  `Interp::global_path`; a reassigned alias, a non-library alias or a banned
  member path such as `math.random` refuses the fold.
- `load` and `loadstring` parse and lower UTF-8 text into a `LoadedChunk`. The
  chunk owns its module and compiled operations, and every function value that
  can reach the chunk keeps both alive, so no memory is leaked and a returned
  function stays self-contained. The compiled operations borrow the module,
  which the same record owns. A closure created inside a loaded chunk carries
  an `Rc` to that chunk, so it remains executable after the call that created
  it returns.
- One interpreter owns the sandbox. Before calling a function from another
  module, it switches module, source map, dialect, global environment and chunk
  context, then restores them. A loaded chunk created with a table environment
  resolves its globals against that table; a chunk created without one inherits
  the caller's current environment, so nested loads do not silently escape it.
  Callbacks passed between the root chunk and loaded code run against the
  module that defined them, while the string library, RNG, identity counters
  and the remaining step budget stay shared.
- Luau generalized iteration uses raw next-key traversal for plain tables and
  the `__iter` metamethod when present. Iteration order is never treated as
  specified, so it cannot justify a compile-time fold.

## Fetching

`baka-fetch` is blocking and is always called from a worker thread. It validates
the URL, resolves and rejects private, loopback, link-local, multicast, CGNAT,
benchmark and reserved addresses, follows redirects manually with revalidation
per hop, caps the body, requires UTF-8 (with a reported Latin-1 fallback) and
rejects binary content.

## API and workspace

- `baka-api` exposes `/api/v1` endpoints and serves the embedded workspace from
  the same binary. Heavy work runs on `spawn_blocking`.
- Long jobs are plain worker threads in `jobs.rs`; progress events are retained,
  so late subscribers and pollers see the same history.
- `GET /api/v1/jobs/{id}/events` streams `progress` events and one terminal
  `result` or `failed` event.
- `GET /api/v1/update` reports the latest release and `POST /api/v1/update/apply`
  installs it, then restarts the same front end. The apply route requires a
  loopback peer, a same-origin request (loopback name or `BAKA_ALLOWED_HOST`), a
  JSON content type and the install lock; it refuses concurrent installs.
- The browser workspace is static HTML/CSS/JS compiled with `include_str!`. It
  never talks to a third party; the only requests it makes are to the local
  engine, which in turn may ask GitHub for release metadata when the update
  check runs.
- On a non-Android desktop the window is not a browser page. `baka-desktop`
  renders its views with Rune and calls `baka-core` and the surrounding engine
  crates directly on worker threads, so no loopback server, local HTTP hop or
  webview sits between the UI and the engine. Closing the window ends the
  process.
- On Android the server starts inside `setup`, once the application cache
  directory is known. `BAKA_MODEL_CACHE` points the rename backend there,
  because the process temporary directory is not writable on the platform; the
  embedded model is extracted into the cache on the first naming request. The
  page loads the workspace through `http://127.0.0.1:{port}/` and a network
  security config permits cleartext only for `localhost` and `127.0.0.1`.
  No window control host is attached, so `/health` reports
  `features.desktop = false` and the workspace hides its title bar.
- `/health` reports `features.renamer` from either embedded-model feature and
  `features.mobile` is a compile-time constant for the Android and iOS targets.
  On a packaged build `/update` and `/update/apply` return
  `409 update/unsupported`; the workspace keeps its update controls hidden and
  says that updates are installed as a newer package.
- The Android launcher adds a `BakaAndroid.save` JavaScript bridge because the
  WebView has no download manager for Blob URLs. It writes the workspace exports
  to `Downloads/BAKA` through MediaStore on Android 10+ and to the app-specific
  external directory on older releases; no storage permission is required.
  The page still uses the anchor download everywhere else.

## CLI

The user build exposes `deobfuscate`, `analyze`, `run`, `fetch`, `ui`,
`version`, `update` and `guide`. The `dev` feature adds `verify`, `serve`,
`capabilities` and `bench` for the `BAKA-dev.exe` artefact. Exit codes: 0
success (verified), 1 failure, 2 unverified output, 3 usage/input error.

## Self-update

`baka-update` is independent of the engine. It reads
`https://api.github.com/repos/TheNinoDev/Baka/releases/latest`, accepts only the
portable `BAKA-vX.Y.Z-win64.zip` asset from that exact tag, verifies the
archive against the SHA-256 digest GitHub publishes for that asset, and
extracts exactly one `BAKA.exe` member that must start with the DOS executable
signature. Asset URLs must equal the canonical URLs for the release tag, not
merely sit under the repository. The image is flushed to disk, the running image is renamed
to `BAKA.exe.old`, the verified image is moved into place with retries, and the
old name is restored if the switch fails. A `.update` marker is written last;
the next start removes `.old` only after the front end is actually running: a
one-shot command has parsed its arguments, the desktop window has been created,
or the server listener is bound. An interrupted switch leaves the previous image
at `BAKA.exe.old` and writes `BAKA.exe.recover.cmd`, which promotes the verified
`.new` image or restores `.old` when a crash left no executable at all. Installs
hold an on-disk `BAKA.exe.lock`, which serialises a CLI update and a running
server; a lock older than fifteen minutes is treated as stale. Once a restart is
committed the process refuses another install, and a server-owned watcher exits
even if the requesting client disconnected. Development builds refuse to install
a release.

Checks are cached for six hours, including failures, so interactive commands do
not wait on the network repeatedly. `BAKA version`, `BAKA --version` and every
other interactive command print a one-line suggestion; `BAKA version` reuses a
cached success but retries a cached failure, so a machine that was offline
refreshes as soon as it is asked again. `BAKA update` installs after confirmation
(`--check` and `--json` only report). The desktop window checks at startup and
the About dialog installs the verified image in process through `baka-update`;
the HTTP API exposes the same check and install, and a restarted server rebinds
its port. The new process starts with the old command line, so a double-clicked
window reopens as `BAKA ui`. It reports that its command line parsed before the
parent exits; a child that fails or never reports is killed, and the parent stays
alive with an honest restart error. A packaged Android build refuses the update
routes entirely: the only supported update is installing a newer APK, which the
operating system verifies against the same signing key.

## Packaging

`cargo build --release` produces a single `BAKA.exe` with the assets and the
engine inside. The default release profile uses thin LTO, one codegen unit and
stripped symbols. A build script embeds the application manifest (Common
Controls 6, per-monitor DPI awareness, Windows 10/11). Rune loads
`TaskDialogIndirect` dynamically for its native message dialogs and falls back
to `MessageBoxW` when ComCtl32 v6 is unavailable, so the manifest selects the
native dialog rather than preventing a loader failure.

The executable links the Microsoft C runtime (`VCRUNTIME140`), which ships with
Windows or the Visual C++ redistributable. The desktop window is drawn by Rune
on the GPU and needs no webview; the Android package uses the system WebView.
No Node, Python, browser engine or separate asset directory is involved; the
CLI and headless API need no window at all. The binary is currently built and
benchmarked on Windows; the source is platform-neutral and Linux/macOS builds
are a packaging task, not an architectural one.

The Android package is built by `cargo tauri android build` from the same crate
with `crate-type = ["staticlib", "cdylib", "rlib"]`. The generated project under
`crates/baka-desktop/gen/android` is tracked: the manifest, cleartext policy,
launcher icons, edge-to-edge activity and Gradle signing configuration are
source, and `tauri.build.gradle.kts` plus `tauri.properties` remain generated.
Two Rust targets are produced, `aarch64-linux-android` and
`x86_64-linux-android`; the standard APK is universal, the AI APK is split per
ABI because the embedded GGUF makes the library very large. The AI flavour
enables `slm-embedded-cpu`, which selects the same embedded model but builds
llama.cpp on the CPU: Android has no Vulkan shader toolchain in the build image
and no phone GPU can host the whole model. Windows AI builds keep the GPU
feature unchanged. Release signing reads `keystore.properties` from the
generated project root; without it the release APK is unsigned and CI uses a
debug-signed build for the emulator smoke test.
