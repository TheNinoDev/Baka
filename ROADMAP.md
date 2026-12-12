# ROADMAP.md

Status of BAKA against the product goal: an exceptional, universal Lua/Luau
semantic recovery engine that runs entirely locally.

Legend: DONE = implemented and tested; PARTIAL = implemented with documented
limits; NEXT = planned and actionable; PLANNED = specified, scheduled and not
implemented yet, so the input is preserved unchanged; RESEARCH = a question
inside a planned milestone that still needs investigation before its design is
fixed.

## Current state (v0.17.0)

| Area | Status | Evidence |
| --- | --- | --- |
| Lua 5.1-5.4 + Luau parsing | DONE | `baka-parser` tests, union grammar |
| Dialect inference | DONE | unambiguous syntax, scope-aware global/member scans, pragmas, dialect-shaped library surface; ambiguous names documented |
| Structured MIR with explicit evaluation order | DONE | `baka-ir` tests; assignment prefixes left to right, stores per dialect (Lua right to left, Luau left to right), with a Lua 5.4 oracle case |
| Constant propagation and folding | DONE | pipeline tests, nested literal table paths and dense-array lengths, nested construction-prefix merges, `arith` benchmark |
| Structural simplification | DONE | counted `while` to numeric `for` with any nonzero literal step, including early returns, constant branches, empty statements, redundant truncation, goto and label cleanup; pipeline tests |
| Flow-sensitive table folding | PARTIAL | recursive nested tables from constructors, literal-key writes and mutating statements at any modelled depth, `__index` prototype reads, computed-key and type-asserted hand-out taint, pipeline flow tests |
| Pure decoder evaluation | PARTIAL | sandboxed closure proof, synchronous callbacks, whitelist, fresh literal table results, stored factory table identity probe, protected `pcall` folds, fresh library table constructors with literal and constructor arguments, nested literal table arguments, deterministic `tostring`/`string.format` folds, per-field copies of an immutable module table, direct calls through a literal field path and global-free closure evaluation beside a replaced library |
| Whole-program evaluation | PARTIAL | closed pure programs, return values and output replay, including a literal metatable on a returned table; order-independent folds and table construction from a literal seed, named or inline |
| Closed-region evaluation | DONE | every deterministic region between host dependencies folds to literal locals and replays table construction, including a fresh literal metatable and reading it back with `getmetatable`; jumps, live values and neutral locals are proven; `region` benchmark |
| Dynamic text loading (`load`/`loadstring`) | PARTIAL | closures, globals, recursion, cross-chunk callbacks, reader functions, mode and environment selection, a `string.dump` round-trip through `load` with fresh upvalues and an applied environment |
| Function environments (`getfenv`/`setfenv`, `_ENV`) | PARTIAL | live closures, levels with native call frames, thread environment, `__index` chains, Lua 5.2+ lexical `_ENV` and implicit chunk-cell rebinding with loaded-chunk upvalue persistence; a Luau `_ENV` name stays ordinary in a Lua target (the binding is renamed and the global prints as `_ENV._ENV`); C-function environments refused |
| Luau generalized iteration | DONE | raw table traversal and `__iter` in the runtime |
| Flattened dispatcher recovery | PARTIAL | int/string/bool/nil state, two-variable control-flag loops, affine states over an invariant base including a state declared beside its counters, table cells, literal and helper-valued transition maps, shared updates, default-arm updates, state reads inside recovered arms, same-state conditional updates, forked conditional updates with nested fork paths and returning sides, nested choice trees with returning, breaking and exiting leaves including a split exit inside a leaf, self-cycles met while following a fork path, nested cycles that reach the fork through a chain of other arms and leave through a return or the loop exit, cycles that return to an earlier trace state, cyclic forks recovered as a loop with a proven back edge over a scalar or a table-cell state, cell loop tests, binary-search range dispatch trees over a scalar or a cell, multi-target state seeds, returning leaves, handler tables, field-installed handler tables, goto loops, forward goto exits, trailing guards, guarded fork updates and range switches, nested guards, pure literal transition helpers, effectful transition helpers for scalar and cell dispatchers with preserved extra arguments, helper dispatchers, a leaf whose trailing nested test returns from every path |
| VM handler summary expansion | PARTIAL | stable literal handler tables and `setmetatable` seeds, self binding, argument order, parameter names, name, integer and positional handler keys, plain `t[key](...)` dispatch without a self argument, nested handler chains with a depth bound, uniform return arity or a verbatim body copy at a direct return site, loop bodies with an early-return flag, visible upvalues with a `_ENV` binding guard, free globals refused under a lexical `_ENV`, self-leak fixed point, fixed extra argument lists for a vararg handler, explicit-self call sites, tables filled by consecutive function-sugar stores, captured tables in modules without environment/debug introspection or `_G`/`_ENV` indexing, handler fields installed from a single-definition local function, a `continue` inside a handler loop, `goto`/labels in a handler with one tail return, and handler upvalues that name an enclosing local the call-site closure does not capture |
| Pure helper inlining | PARTIAL | single- and multi-return helpers, truncating and expanding call sites, droppable extra returns, movable arguments, nested expansion, statement-safe replacement, in-place single-return closures |
| Dead code elimination | DONE | pipeline tests; occurrence-based reachability shared by the library, environment, whole-program and handler certificates, with unread table fields modelled |
| Bounded loop unrolling | PARTIAL | numeric for, literal-counter while and repeat/until (local or confined table field), ordered ipairs arrays, 16 iterations, 512 for pure local bodies, final counter preserved |
| Behavioral risk assessment | DONE | API-path capability inventory (an initialiser and a bare declaration stored once before every read), endpoints, deterministic score; `baka-analysis` risk tests |
| Optional readable local names | DONE | explicit Renamer tab and `POST /api/v1/rename` over an embedded SmolLM2 (AI builds), a local GGUF, GROQ, OpenRouter or a custom endpoint; hints are sanitised and collision-checked, and naming never runs during reconstruction ([policy](AI_USAGE.md)) |
| Runtime environment log | DONE | `run --trace`, `/run` trace options and the workspace Runtime tab record calls, global/table writes, nil table reads, the terminating error, stdlib calls, output, yields and `load`/`loadstring` chunks with source lines |
| Dynamic loader evidence | DONE | a bounded probe at the end of reconstruction executes the original and reports runtime-built chunks as `dynamic` evidence without changing the verified output |
| Loaded-code reconstruction | PARTIAL | depth 0-4 below the input and 16 reconstructed chunks per request; every captured chunk is reconstructed and verified as its own program beside its text, a loader inside a chunk is probed again one stage per level, `game.PlaceId` and `game.GameId` are configurable for the probe and differential verification, and truncated or failed chunks keep their text untouched |
| Differential verification | DONE | `baka-verify` tests, fixed-point printer check, simulation-aware verdicts |
| Sandboxed runtime | DONE | `baka-runtime` tests, limits; a call in return position is a proper tail call, so tail recursion reaches the step budget instead of the depth limit, and the depth limit itself raises the reference catchable `stack overflow` |
| Reference-runtime differential fidelity | DONE | Lua: 23 curated programs and a grammar-directed randomized generator over 16 families, byte-identical output against Lua 5.4.5 and 5.4.6, stress-verified at 3000 cases. Luau: 24 curated cases and the randomized family against the pinned 0.749 release, both run in CI (the reference binary is optional and the step warns when it cannot be fetched) |
| Luau `buffer` library | DONE | 53 runtime tests, buffer pipeline and randomized cases |
| Roblox simulation | PARTIAL | instances/signals/tasks/vectors, empty geometry |
| CLI | DONE | 8 user commands and 4 developer commands, file output, aliases, exit codes, benchmark suite |
| Headless API | DONE | 22 HTTP integration tests, bounded request and job pools, optional bearer token and cooperative cancellation |
| Embedded workspace | DONE | served from the binary, API-driven |
| Self-update | DONE | fixed GitHub release channel, published SHA-256 required, atomic replace with rollback, cached checks, CLI and workspace flows |
| Portable single executable | DONE | 16.7 MB release binary with the workspace and manifest inside |
| Randomized obfuscation regression suite | DONE | eighteen generated families (dispatchers, state machines, loops, decoders, table-returning decoders, table construction and inverse maps, buffers, payloads, helper-routed and helper-dispatcher transitions, truncated, expanded and nested multi-return helpers, handler upvalues, vararg handlers, function-sugar handler tables, captured handler tables, explicit-self handler chains and mixed Lua/Luau syntax), default 531 cases, stress-verified at 10000 cases per family |
| Adversarial differential suite | DONE | grammar-directed programs with an ordered event log, four-way source/MIR/reprint/deobfuscation comparison, pass-coverage floor, raising-error hazards |
| Printer round-trip fuzzing | DONE | 1500 grammar-directed cases per run, 20 000-case stress run, 50 `luac -p` checks on plain-Lua output |
| VM bytecode interpretation recovery | PARTIAL | closed deterministic VMs fold to their primitive result without an opcode table; a bounded `while` over a literal byte stream, including a `while true` body that states its exit as a leading guard or a one-test choice that breaks or returns, is specialised into the arms it executes (`vm-lifting`), with a Lua integer or Luau number counter bound above or below, as a local or in one literal cell of a confined table, a literal table stream, direct or through a literal-key path of constructors, whose tables hold literal keys and values with no repeat and no escape, an element read through one pure local decoder (straight-line or proven pure with loops and stores) whose captures are proven literals, a numeric `for` header with literal start, limit and step, and a dispatch through a proven literal handler table is copied one handler per opcode, while runtime-dependent state remains planned |
| Coroutine suspension | DONE | stackful fibers: yield parks the body, resume continues it, status is running/normal/suspended/dead |
| Native desktop window | DONE | Rune window drawn on the GPU with the engine in process; no webview or loopback server on the Windows desktop |
| Android package | DONE | Tauri package hosting the same workspace in the system WebView; standard and CPU-model AI APKs, tracked project, emulator smoke test |

## Next milestones

### M2 - randomized and adversarial testing (IN PROGRESS)

- A grammar-directed adversarial generator emits programs whose observable
  behaviour depends on substitution order, captured writes, short-circuit
  evaluation, truncation and expansion, dead-binding side effects and
  loop-carried state. Every case runs four ways (source, structural MIR,
  structural reprint, full deobfuscation reprint) and the ordered print log must
  match. Raising shapes require the same error kind and message.
- The parser/printer grammar fuzzing is in place; metatables and varargs are
  covered by the randomized family generator, and the handler families exercise
  captured upvalue reads and writes. Mixed Lua/Luau syntax in one generated
  chunk is covered below; the remaining extension is coroutine scheduling
  inside one generated program.
- The differential generator covers string pattern captures, `__index` chains
  and numeric edge cases (division and modulo by zero, shift counts at the
  integer limit, `math.tointeger` boundaries, signed zero and infinity).
- Mixed Lua/Luau syntax in one generated chunk is covered: labels and `goto`
  coexist with type annotations, compound assignment, `continue`,
  if-expressions and interpolated strings, and the closed chunk folds as one
  unit. Still open: coroutine scheduling in the generated programs.
- The random state families also generate a binary-search jump table: the
  dispatch state is split by `<=` tests and every leaf stores its successor, so
  the range-tree reader is exercised by the same end-to-end round trip as the
  equality chains, with a randomized visit order per seed. A second variant
  keeps that state in a scalar local declared next to unrelated locals and
  leaves through an explicit zero arm.
- Track a per-capability score in `BENCHMARKS.md` so regressions are visible.

### M3 - VM instruction lifting (IN PROGRESS)

Goal: recover the semantics of a bytecode interpreter without an opcode table and
emit equivalent readable source. The `vm-lifting` capability is partial, not an
exclusion: the matrix states exactly which loop shapes are specialised today.

Implemented today: a closed interpreter that decodes a byte string and returns a
primitive is executed once by whole-program evaluation and replaced by that
primitive. A bounded `while` loop whose counter, bound and opcode stream are
literal is specialised into the arms it actually executes: the opcode read folds
for every iteration, the selected arm is copied with its counter and opcode reads
replaced by that iteration's literals, and the counter is left at the value the
loop would produce. The counter may live in one literal cell of a confined table
(`local st = {1}; while st[1] <= #code` with `local pc = st[1]` in the body);
the table may not escape, every index through it must name a literal key, and
every store to the cell must be a terminal advance the lift reproduces. The
opcode stream may itself be a literal table declared in the same block
(`local code = {2, 1, 0}; local op = code[pc]`), either directly or through a
literal-key path of constructors (`local vm = { code = {...} }; local op =
vm.code[pc]`): one root binding, nested constructors with literal keys and
values and no repeated key, no rebinding and no write under the root, every
table on the path an index base or a `#` operand and never a value, and a dense
array whenever a `#stream` bound folds. A computed-key read drops the nested
fields it could select, and a dropped field stays opaque instead of reading as
nil. An element read through one pure local decoder (`local op =
dec(code[pc])`) folds per iteration when the decoder captures only proven
literal locals and either keeps a straight-line body of locals and one return
inside the closed constant domain, or passes a sandbox purity proof that lets a
loop, a store or a branch run with its literal arguments and captures bound
under a shared step budget;
the opcode read, the dispatch conditions and the counter advance are evaluated
away, so a decoder call inside a copied arm stays a call. The counter may be a Lua integer or an integral Luau number, and
the comparison may bound an increasing counter above or a decreasing one below. A `while true`
body may state the same bound as a leading `if <exit> then break end` guard, as
a one-test choice between the dispatch and the exit, or as either spelling with
a `return` exit; the lift re-emits that `return` after the copied arms because
it leaves the enclosing function, while a `break` exit falls through to the
statements after the loop. A `repeat ... until <exit>` loop binds the same
bound in its trailing test, so that comparison is negated and the lift proves
the first iteration is in range. A numeric `for pc = 1, #code, 4 do ... end`
loop states the bound and the advance in its header: with a literal start, limit
and step (negative steps count down) the lift reconstructs the comparison and
the implicit advance, and emits the selected arms without a counter store
because the loop variable is not visible after the loop. The advance may also be shared after the
dispatch (`... if op < 3 then ... end; pc = pc + 1`), with the tree nested and
a leaf that breaks or returns skipping the tail. A function with a goto or
label is never lifted, and
a module that indexes `_G` or `_ENV` or
names `load`, `loadstring`, `loadfile`, `dofile`, `require` or
`package` is refused because the literal libraries are no longer provable.
The dispatch may also go through a proven literal handler table,
`local handler = ops[<key>]`: the table has one constructor (or an empty
constructor followed by consecutive literal-key closure stores), the variable is
referenced nowhere else in the module beyond that construction and the one
read, and the optional nil guard is removed because every executed key is
proven present. A repeated constructor key is refused because Lua leaves its
final value implementation-defined. Each handler is copied into the arm its
opcode selects and its single tail return becomes the next counter value when
it folds to a literal; a returned local is followed to its single declaration,
so a handler that advances through a temporary still folds.
Separately, a method call through a provably stable literal handler table is
expanded to the exact handler body (the `vm-handler-summary` capability),
which exposes a dispatch loop's steps without decoding them; a handler with its
own loops is copied with an early-return flag. The randomized suite builds a
random opcode map and embeds it in while, repeat, table-cell, handler-table,
nested-function and reverse-slot shapes, so the recovery does not depend on a
known instruction set. A second half of the suite disables the whole-chunk and
closed-region folds, so the lift alone has to remove the loop, report exactly
the program's instruction count and return the value computed in Rust.

Remaining work:

1. Lift an interpreter whose opcode read or state depends on runtime input.
2. Verify the lifted program against the interpreter on generated inputs beyond
   the differential profiles.

Rejection is always safe: a loop whose proof fails stays exactly as written.

### M4 - runtime fidelity (IN PROGRESS)

Done: the executed library surface follows the detected dialect (Lua, Luau or
the union for an undetected chunk), `os.date` validates Windows' specifier set,
`tostring` honours a numeric `__tostring` and a string `__name`, protected
calls type-check their handler, and `table.insert`/`table.remove` follow the
Lua or Luau position rules. `debug.getmetatable`/`debug.setmetatable` read and
replace the per-type metatable of any value, `math.noise` reproduces Luau's
Perlin field bit for bit, `math.frexp`/`ldexp` are portable and exact across
the subnormal range, `math.clamp` matches Luau's NaN behaviour, `string.format`
implements Luau's `%*` and the reference's C-library scan (an unused flag is
ignored, `%s` is a C string once a modifier is present, a string of 100 bytes
or more is appended whole without a precision, width and precision take at most
two digits, and a precision suppresses zero padding), `os.time` validates and
normalizes a date table per dialect (including Luau's own `os_timegm` and its
pre-epoch `nil`), `math.randomseed` follows the dialect's arity, return
values and generator (Lua's xoshiro256**, Luau's PCG32), `os.date` zero-pads
`%U` and `%W`, and Roblox `utf8.graphemes`/nfcnormalize/`nfdnormalize` use
real grapheme clusters and canonical normalization.
Closures expose their shared upvalue cells through `debug.getupvalue`,
`debug.setupvalue`, `debug.upvalueid` and `debug.upvaluejoin`; the Lua surface
gains the four entry points while Luau keeps its smaller `debug` library.
A caught string error now carries the reference `short_src:line:` prefix:
`error` and `assert` follow their level rules across C frames, a runtime
operation is positioned at its failing line, a loaded chunk keeps its own name,
and `debug.getinfo`/`debug.info` resolve a function against its own chunk.
The root main frame reports no function handle because it runs from the
lowered body; every frame entered through a call carries one.
Dialect inference treats the `math` names Luau inherits from Lua 5.1/5.2
(`atan2`, `frexp`, `ldexp`, `log10`, `cosh`, `sinh`, `tanh`, `pow`) as neutral
evidence instead of proof of Luau. Differential probes of the reference
interpreters also exposed the table-library, sort, gsub and fmod gaps that are
now fixed. A Lua-dialect library argument error now names the function the way
the reference does: the local or field at a direct call site, the
module-qualified name for a call made indirectly through `pcall`, the method
name with the receiver excluded from the argument number, and `no value` for an
argument that was never passed. A Luau-dialect diagnostic follows its own
reference instead: `invalid argument #N to '<short>' (X expected, got Y)` for
a value and `missing argument #N to '<short>' (X expected)` when a type check
hit a slot that was never filled, with the receiver counted, the library prefix
dropped, a plain range or option error kept `invalid` for an absent slot, a
bare `missing argument #N` where the check is omitted, and the dialect's own
`string.format` option text, `os.date` message, `utf8` range checks and
`math.random` numbering. The remaining differences are documented host
spellings (NaN text, timezone, addresses, the host `mktime` range and the
identity text of an object).
Differential verification no longer compares a raw address: a printed table,
function, thread, buffer or userdata is replaced by the ordinal of the object
in that run, so identity relationships are checked without a guaranteed
mismatch, and the determinism rerun of a program that prints an object no
longer reports the address churn as nondeterminism.

A yield across a native library callback now raises the reference C-boundary
error and leaves the coroutine dead instead of parking the callback, while
`pcall` and `xpcall` stay yieldable and the `xpcall` message handler does not.
A yield inside a Luau VM-invoked metamethod is refused the same way (`__call`
is dispatched like an ordinary call and stays yieldable), and the Lua dialect
keeps Lua's ability to yield through its own metamethods.

The table library and `ipairs` in Lua mode now follow `__len`/`__index`/
`__newindex`; Lua's `pairs` honours `__pairs` on every value type, reads it
through `luaL_getmetafield` and pushes the builtin `next` instead of the
global, while Luau keeps its raw slots. `table.sort` uses the
language's own `<` so `__lt` applies, `gsub` replacement tables follow
`__index` in both dialects, and a missing `math.fmod` operand raises a
catchable argument error instead of panicking the worker.

Next:

- Userdata environments remain unsupported; ordinary closure upvalues are
  exposed through the four `debug` entry points.
- Remaining Roblox surface: animation and physics beyond their documented
  deterministic results.
- Remaining string-library edge cases; `string.pack` / `string.unpack` are done.
- Optional deterministic seed control in the API for reproducibility.

### M5 - product polish (IN PROGRESS)

Done: the workspace reports progress as percent plus a smoothed ETA; the
desktop window has its own chrome and no console in release; settings cover
General, AI providers and About; the Runtime tab exposes the environment log and
captured chunks; the Renamer is a separate explicit action in AI builds; the
fetch dialog extracts a URL from pasted text and always cancels; the API has
cooperative job cancellation, a 600-second default request limit, and an
optional bearer token (the workspace prompts once and keeps it in
`sessionStorage`). The workspace can upload the visible input or output to
pastefy.app as an unlisted paste, and Report opens the GitHub obfuscation form
prefilled with the run summary, diagnostics and optional input/output paste
links.

Next:

- UI: full keyboard navigation for diagnostics, explicit capability badges,
  and a dedicated side-by-side diff mode.
- Packaging: Linux and macOS release builds (Android is done).
- Documentation: generated API schema, screenshots in the README.

## Completed milestones

### v0.17.0 dispatch-shape release

- A dispatcher arm may contain its own `repeat`, `while` or `for` with a
  `break` or `continue`; the control statement stays bound to the nested loop,
  so only a jump outside every nested loop keeps the dispatcher.
- A state stored and tested as an offset from an invariant local
  (`local base = c[22] - 65371; local state = 24 + base; while state ~= 26 + base`)
  is rebased to absolute values when every use is a comparison with `base + k`
  or a whole-variable store of one; a written base, a captured or outliving
  state, a value use or a jump keeps the loop.
- A loop that tests a control flag while its arms advance a separate state local
  is traced: a trailing falsy store into the flag ends the trace and the flag
  disappears with the loop.
- A trailing conditional update whose paths store different next states, meet a
  second fork, or return from the enclosing function is emitted as one branch
  and the trace continues from the merge state.
- A fork whose one side returns to the fork's own state is recovered as a
  `while` loop: the repeating side becomes the body, the fork condition the
  header, and the leaving side follows the loop. A bound computed at run time
  and a counter read inside the lap stay live; a fork whose both sides repeat
  keeps the dispatcher.
- An arm may read the state as a value or a table key; every read is replaced
  with the literal state the visit carried.
- A numeric-`for` dispatch loop is lifted, a closure invoked in place is
  inlined, a literal instruction stream held in the loop's constructor is
  decoded, the Windows window runs natively on Rune, and the workspace ships an
  Android package, one-click sharing and issue reporting and a logarithmic
  step-budget slider.

### v0.16.0 capability release

- A literal bytecode dispatch loop is specialised into the arms it executes:
  the counter, bound and opcode stream are read from the program's own literals,
  the selected arm is copied with that iteration's counter and opcode reads
  replaced, and the counter ends at the value the original loop would produce.
  The instruction set is never named, and a runtime-dependent read or an
  unmodelled jump leaves the loop alone.
- Handler-table dispatch loops are linearised when the table is a proven literal
  map with one construction and one dynamic read, and every handler is a plain
  single-return closure whose advance folds. A captured literal stream, a guard
  that is proven present and a handler that returns a local are covered.
- A `repeat ... until pc > #code` VM is lifted as the negated comparison of a
  `while`, including the one-body execution of a counter that already fails the
  test, and a chunk whose only loop is a `repeat` is analysed at all.
- A guarded `while true` loop whose leading guard or one-test choice exits by
  `break` or `return` is lifted like a condition-first loop, including a
  decreasing counter and an exit arm that returns from the enclosing function.
- A dispatcher may reach its arms through a binary-search tree of ordered
  comparisons over a scalar or a cell, and a range leaf resolves its next state
  against the visit that reaches it; a leaf may end by storing, breaking or
  returning. A state declared next to unrelated locals seeds from its own slot.
- A closed region reads back a fresh literal metatable through `getmetatable`,
  so a prototype read folds instead of ending the region.
- A closed region replays a live local whose only definition is a global read as
  that same read, so a captured standard function such as `type`, `pairs` or
  `getmetatable` no longer ends the region: no statement the region accepts can
  assign a global, so the replayed read yields the value the probe saw.

### v0.15.2 patch release

- `os.time` now validates and normalizes its date table per dialect. Lua reads
  `year`, `month`, `day`, `hour`, `min` and `sec` through `__index`,
  requires the first three, reports a non-integral field and an out-of-bound
  field with the reference wording, and writes the normalized fields back
  through `__newindex`. Luau reads `sec` through `year`, truncates with a
  C `int` cast, and reproduces its own `os_timegm`, including the `nil`
  result for a day before the epoch.
- `math.randomseed` follows the dialect: Lua returns both seed halves and
  rejects a value without an exact integer representation; Luau takes one
  integer and returns nothing.
- `os.date` zero-pads `%U` and `%W`, and the Luau `string.format` scanner
  follows the reference C-library pass for flags, C-string `%s`, long strings,
  digit limits and zero padding under a precision.

### v0.15.1 patch release

- A Luau-dialect library argument error now uses the reference wording: a type
  check reports `invalid argument #N to '<short>' (X expected, got Y)` for a
  value and `missing argument #N to '<short>' (X expected)` for a slot that
  was never filled, while a plain range or option error stays `invalid` even
  for an absent slot. The function is named without its library prefix, a
  method's receiver is counted, and `string.format`, `tonumber`, `tostring`
  and `pcall` produce the bare missing-argument form. The dialect's
  `string.format` option text, `os.date` message, `utf8` ranges and
  `math.random` numbering match too.
- Missing-argument checks that were absent are modelled in both dialects:
  `tonumber()`, `tostring()`, `setmetatable({})` and the coroutine thread
  checks now raise the reference error.
- `math.random` follows the reference shapes: a single zero is a full-width
  integer under Lua and an empty interval under Luau, and a third argument is
  `wrong number of arguments` in both.
- Curated Lua and Luau reference cases compare the caught messages byte for
  byte, and the Lua suite is now 23 programs.

### v0.15.0 capability release

- A dispatch table of single-use closures installed into a literal-key field of
  a fresh local table (`local env = {}; env.handlers = {...}; while state ~= 0
  do env.handlers[state]() end`) is linearised in place. The install must be an
  unconditional statement of the same body, the root an empty constructor with
  a single write, the install and dispatch its only two mentions, and no jump
  may skip the install; a conditional, repeated, aliased, escaped, computed-key
  or root-mentioning shape is preserved.
- Verification gained a per-profile wall-clock budget: `verify_case_ms` on the
  engine options and the API, `--verify-case-ms` on the CLI, and a persisted
  workspace field, so a heavy payload can be given more than the old fixed four
  seconds without raising the step budget.
- Lua-dialect library argument diagnostics name the direct local or field, the
  module-qualified name reached through `pcall`, and the method name with the
  receiver excluded from the argument number; a missing argument reads `no
  value`, while user text raised through `error` or `assert` is never renamed.
- Reference probes fixed `gsub` `%1` whole-match substitution, `__name` naming
  in comparison and operator errors, `math.min`/`math.max` ordering through
  the language's own `<`, and Luau's trailing empty `gmatch`/`gsub` match.

### v0.14.1 patch release

- A cleared table field keeps the dead slot the reference keeps until a
  rehash, so a `pairs` or Luau generalized-iteration walk that drains a work
  queue no longer raises `invalid key to 'next'`; a key that never existed
  still raises, and the length operator counts trailing cleared slots as one
  border.
- Calls whose reference implementation ignores trailing arguments apply their
  fixed operation: `table.remove(t, 1, 2)`, `rawset(t, k, v, x)`,
  `setmetatable(t, mt, x)`, `table.sort(t, nil)`, `rawget(t, k, x)` and
  `rawlen(t, x)`.
- A returned or live table with a literal metatable is replayed as
  `setmetatable(<constructor>, <constructor>)`; a shared, cyclic, weak or
  non-literal metatable still refuses. Closed-region evaluation accepts the
  narrow `setmetatable(fresh_table, fresh_literal_metatable)` statement.
- Verification renders the metatable's own contents, so an output whose literal
  `__index` prototype changed is a mismatch instead of a match on presence.

### v0.14.0 capability release

- A constructor held in a cell is tracked as a nested table at any literal-key
  depth: a nested store, `table.insert`, `table.remove`, `table.sort`,
  `table.move` and `rawset` update the nested cells, so a later read folds the
  value they produced.
- A nested table handed out as a value makes only its own cell unknown. A
  computed-key read taints every nested first-level cell, a table holding a
  nested table has its first-level cells tainted when passed to `table.unpack`,
  and a member that retains its argument (`select`, `table.pack`,
  `table.create`) escapes the binding.
- A prototype provider keeps only literal cells, so a nested table reached
  through an `__index` chain is never folded or written through, and a
  prototype local reached through a proxy drops that owner instead of handing
  out a second reference.
- `table.move` drops a protected table whose source range is not fully raw and
  a table whose moved cell holds a nested table, because the moved table is one
  object at both cells.
- A Luau type assertion names the same table, so a read, a store, `rawset` and
  `setmetatable` behind `t.a :: any` update the nested model, and
  `(t.a :: any)[1] = 9` parses as a valid assignment target.

### v0.13.0 capability release

- A constructor may hold another constructor: a nested literal read such as
  `vm.code[1]`, the length of a dense nested array and a missing nested key
  fold while the binding never escapes. A write or a read that hands a nested
  table out taints the first-level cell it can reach, so its siblings keep
  folding, while passing or returning the binding by value disables the root.
- A table declared empty and filled immediately merges a straight-line prefix of
  literal-key stores of literal-only values into its constructor, at any nested
  path whose intermediate cells are constructors written in place. A path
  through a missing or non-table cell, a key that collides with a positional
  field and a store of nil keep the store where it is.
- A dispatch table may key its handlers by any literal: positional constructor
  entries take the consecutive integer keys Lua assigns them, `ops[1] = ...`
  stores directly after the declaration are collected, and a plain
  `ops[1](vm)` call is expanded without binding the table as a receiver.
- A plain handler call with a foreign first argument cancels the handler's self
  proof, and a dispatch table whose final positional entry is a call or a vararg
  is refused.
- The sandbox assigns constructor fields in the dialect's order: PUC Lua buffers
  list fields and flushes a batch of at most 50 before the following field,
  Luau assigns in source order, and a keyed nil field removes the key.
- The Luau differential suite runs in CI against the pinned 0.749 release, and
  the shortest-decimal tie it found is fixed with Ryu's even-digit rounding.

### v0.12.1 patch release

- The fetch client pins the addresses it validated for every hop, so the HTTP
  library cannot resolve the host a second time and a DNS-rebinding window
  between the check and the dial is closed.
- The request's `max_steps` now bounds whole-program evaluation, every
  closed-region probe and the verification profiles, not only `run`.
- A copied handler body that already ends in a `return` no longer gains a second
  one, and a folded block that always exits keeps its wrapper unless it ends
  the enclosing block. Both shapes produced invalid Lua when dead-code removal
  was disabled.
- The randomized suite gained a mixed Lua/Luau family: labels and `goto`
  coexist with type annotations, compound assignment, `continue`,
  if-expressions and interpolated strings in one closed chunk.

### v0.12.0 capability release

- A closure created inside a dispatch handler is copied with its own frame: its
  locals are cloned, a reference to a handler local follows the copy, and an
  enclosing binding is kept only when the call site names the same variable. A
  closure that captures the receiver refuses the handler.
- At a direct `return vm:step(...)` site whose handler paths disagree about
  return arity, the body is copied verbatim; every copied return returns from
  the caller, so the dispatch call no longer survives when the arity is
  unknown. This reaches a handler whose tail calls one of its own closures.
- `pcall` and `xpcall` around a certified decoder fold, fresh library tables
  accept inline literal constructor arguments, decoders may use deterministic
  `tostring`/`string.format`, and stored factories and table results replay
  with exact holes, sparse keys and identity guards.

### v0.11.0 capability release

- An effectful transition helper is a closure that maps its first parameter to
  a literal state through a flat comparison chain but may write captured locals,
  call functions and contain nested control flow. A scalar dispatcher or a
  table-cell dispatcher now recovers through it: the call stays in the
  iteration position of the original update, receives the literal state as its
  first argument and passes every other argument unchanged. A helper captured
  by the state, returning a computed state or returning conditionally keeps the
  loop.
- The dispatcher trace now refuses state sequences the original loop never
  takes: a trailing guard runs after the default arm, a repeat condition is
  tested after the body so the default arm still runs on the first iteration,
  jumps and labels drop pending cell stores, a literal cell store is seeded
  only by a fresh literal constructor that never escaped, and a default arm
  update composes with the shared update after the branch chain.

### v0.10.0 capability release

- A certified pure closure or immediate factory call whose result is a fully
  literal, fresh table is rebuilt as a table constructor, so a decoder that
  returns a lookup table folds through the reads that follow it; shared,
  holed, cyclic and metatable-bearing results stay in place.
- A recovered dispatcher arm may read the dispatched state as a value or a
  table key. Each read is replaced with the literal state the trace reached
  that arm with, and a default arm's trailing update is evaluated against that
  state.
- A copied handler may use `continue`, which binds to a loop inside the body,
  and `goto` or labels when the body has exactly one return as its last root
  statement; copied labels are renamed with a module-fresh name.

### v0.9.0 capability release

- A pair/next/generalized-iteration loop that fills a fresh table with one distinct key per entry and a value that depends only on the entry is now sanctioned by whole-program evaluation. The inverse-map form `out[v] = k` additionally requires distinct literal seed values and an unmodified seed table, and the filled table may only be indexed or appear directly in the final return value list.
- Closed-region evaluation admits the same construction loops, so an impure chunk recovers a lookup or inverse map before a host boundary without whole-program evaluation.
- A handler field whose value names a local variable is resolved when that variable has exactly one write and the write is a closure literal, covering both constructor and assignment forms of `local function step(self, ...)`.

### v0.8.0 capability release

- A dispatch table built by consecutive `function vm:step()` or
  `vm.step = function()` stores directly after `local vm = {}` is now a
  handler table; a later overwrite, computed-key write or any other write to a
  handler name drops it, and a function with a goto or label is refused because
  it could jump over the stores.
- A handler table captured by a closure is expanded when the module uses no
  environment or debug introspection and never indexes `_G` or `_ENV`; a
  handler upvalue may name a parameter or root-block local of an enclosing
  function that the call-site closure does not capture itself.
- A vararg handler is copied when the call supplies a fixed number of extra
  arguments; each is evaluated once in order into its own temporary and the
  vararg follows Lua's expansion rule. The explicit `vm.step(vm, state)`
  spelling resolves exactly like `vm:step(state)`.
- Every handler round rebuilds each function's upvalue list in first-reference
  order, so a copied handler that removes the last use of a binding no longer
  pins the dead dispatch table as captured and `debug.getupvalue` keeps its
  order. Only an ancestor binding counts as an upvalue.
- A handler with exactly one tail return is copied without the once-only
  `repeat ... until true` wrapper and result flag.

### v0.7.0 capability release

- A provably stable literal dispatch table now exposes its handler bodies at
  their call sites, follows handler-to-handler chains inside a copy and expands
  a `return vm:step(...)` site when the handler's return arity is uniform, or
  copies the body verbatim when it is not.
  Table escape, handler-field reads or writes, dynamic self indexes, nested
  closures, varargs, unsafe `error` levels, shadowed globals and environment
  tampering refuse the site, while a handler body with loops keeps the original
  early-return order through an internal flag.
- A flattened dispatcher whose default `else` arm stores the next state is
  traced as the last handler, so a loop guarded by a host read stays readable.
- Release archives are verified through the SHA-256 digest GitHub publishes for
  each asset; a missing or non-SHA-256 digest is refused before installation.
- The workspace shows the sandbox failure line, column and traceback, and
  `pairs` honours `__pairs` through the reference `luaL_getmetafield` lookup.

### v0.6.0 capability release

- Closed-region evaluation replaces closed-prefix evaluation: every
  deterministic region between host dependencies is executed and replayed, with
  jumps, live values and neutral locals proven before the region runs.
- Flow-sensitive table folding understands `__index` prototypes,
  `table.move`/`insert`/`remove`/`sort` and `rawget`/`rawset`/`rawlen`, and
  removes dead table setup after the last read.
- Literal `load` environments, string method and receiver folding, factory
  closures, vararg helpers, literal `gmatch` unrolling and table-field
  multi-return extend deterministic reconstruction.
- The headless API gained optional bearer authentication, a request time limit
  and cooperative job cancellation; hosted stdin is modelled for verification;
  analysis counts capabilities in dispatch tables and groups equal opaque
  branches.

### v0.5.0 capability release

- Nested pure helpers and handler return forms, partial literal tables,
  flow-sensitive table aliases and 512-iteration pure payload loops extend
  deterministic reconstruction.
- The sandbox implements Luau vectors and Lua closure-upvalue introspection,
  reports the reference index origin, the failing line and column and a
  traceback, keeps the newest environment-log events and reports text built by a
  runtime loader.
- The workspace opens local files, shows smoothed progress, exposes the full
  pipeline and verification in Settings, and can load a captured loader chunk.
- AI builds enable the GPU backend by default and rename only through the
  explicit Renamer action, using an embedded model, a local GGUF or a hosted
  provider.

### Post-0.4.0 recovery

- A helper that returns several expressions is inlined where Lua adjusts the
  call to one value (a single assignment target, an operand, a parenthesised
  call) when every dropped return is a pure read that cannot raise. When every
  parameter occurs at most once across the return list, the whole list is
  spliced into a trailing assignment target list, a return list, a call's final
  argument, a trailing table list field or a generic-for expression list. The
  final spliced expression keeps the expanding adjustment, so a nested
  multi-return helper does not lose its remaining results. The randomized
  structural family gained truncated, expanded and nested helper shapes.
- A helper call used as a statement is rewritten only when the substitution is
  still a call statement; the inliner never emits a bare value on a line.
- A closure with no parameter and a body of exactly one return is replaced by
  that expression when it is invoked in place, even when it captures. The
  expression moves to the call site, the visible bindings are the same and the
  number of values is unchanged, so a guard literal hidden behind
  `(function() return 62005 end)()` folds without executing anything.
- A dispatcher whose next state is computed by a helper that is itself a second
  literal dispatcher is reconstructed. The helper may be a `while true` branch
  chain returning a literal, a loop that rewrites its parameter through a
  literal branch chain to a literal exit state and returns it, or the same loop
  reading a fresh local literal transition map. The outer trace simulates the
  helper for each concrete state; a missing branch or map key, a cycle, a
  computed update or a non-literal exit test refuses the recovery. The
  randomized structural family gained all three shapes.

### Foundation (v0.1.0)

- Workspace with 13 crates and a single release profile.
- Hand-written lexer/parser for the Lua/Luau union.
- Structured MIR and lowering with explicit multiple-return semantics.
- Conservative transform pipeline with real change accounting.
- Precedence-aware printer for Lua and Luau.
- Sandboxed MIR interpreter with Lua libraries and Roblox simulation.
- Differential verifier with printer fixed-point check and fallback.
- Hardened HTTP(S) fetch with SSRF and size protection.
- Shared diagnostics with stable codes and caret snippets.
- Engine orchestration, honest capability matrix and report schema.
- Headless API with background jobs and server-sent events.
- Embedded monochrome workspace and a nine-command CLI.
- Built-in benchmark suite and this documentation set.

### Semantic evaluation (v0.2.0)

- Whole-program evaluation of closed pure chunks to literal results and replayed
  output, with an explicit refusal set and differential verification. A returned
  table is rebuilt as a literal constructor when its contents are literal and its
  geometry and identity are exact; shared, cyclic, holed and metatable-bearing
  tables are refused. A `pairs`, `next` or Luau generalized-iteration loop that
  folds a fresh local table into one integer accumulator with a commutative
  integer operation is proven order-independent and sanctioned, as is a loop
  that fills a fresh local table with one distinct key per entry, including the
  inverse-map form when the seed values are distinct literals. The subject may
  also be a literal constructor written directly at the loop; every other
  direct iteration stays refused. String conversion of a primitive is folded
  under a certificate that aborts on any object rendering, so no address text is
  captured even indirectly.
- Closed-prefix evaluation of impure chunks: the longest statement sequence that
  touches only its own locals executes alone, and its live locals, library
  aliases and printed output are rebuilt as literals, so an inline decoder before
  a host dependency folds without whole-program purity. A handler table that only
  receives validated pure closures can be dispatched through, prefix-internal
  goto/labels execute, `assert(load(<literal>))` is unwrapped, and an
  order-independent construction loop recovers its lookup or inverse map.
- Real text loading: loaded chunks can define closures, globals and recursive
  functions, and can call closures from the host chunk.
- Luau generalized iteration in the analysis runtime.
- A real Luau `buffer` value with bounds-checked byte, string, bit-field and
  fixed-width integer/float access; buffer-backed decoders fold through captured
  library aliases, including randomized payloads.
- Alias-aware compile-time evaluation: captured pristine library aliases resolve
  to the sandbox library, banned calls follow aliases, and library mutation is
  decided by reachability instead of any global write.
- Bounded numeric-loop unrolling with capture, escape and trip-count proofs, and
  single-value `string.byte` folding for top-level decoder expressions.

### Structural recovery (v0.2.0)

- Handler-table dispatchers are linearised when every handler closure is
  single-use; unreachable handler bodies and capture lists are pruned so the
  linearised code folds.
- Backward-goto loops become structured loops, a forward `goto` to a label
  directly after its loop is the loop's own exit and is traced like a
  `break`, while-true dispatchers with a
  trailing exit test are treated as guards, and redundant nested state guards
  are resolved.
- Dead literal tables and their pure stores are removed after table folding.
- Pure standard-library calls over literal arguments (including fully literal
  tables) are executed in the sandbox and folded, covering `table.concat`,
  `string.gsub` maps and `string.find`/`char`/`sub` chains.
- A pure Lua callback supplied to a pure library call is executed by the
  sandbox, so `string.gsub` with a self-contained replacement function folds.
- A `while` loop with a proven literal counter, literal bound and one increment
  is unrolled, so literal bytecode interpreter loops fold without whole-program
  evaluation. The counter may also be a literal field of a confined local
  constructor table (`while state.i < n do state.i = state.i + 1 ...`); every
  index through that table must name a literal key and the table must not be
  captured, passed or replaced. A `repeat/until` loop uses the same proof with
  the condition tested after the body, including the mandatory first iteration.
- A body that writes no global and only calls proven pure library members may
  use a 512-iteration budget. This folds payload builders that call
  `string.char`, `math.floor` or an aliased library across a long loop; a body
  with unknown calls, mutating library members or global writes stays at 16 to
  avoid expanding observable loops.
- A `for ... in ipairs` loop over a literal or frozen local array is expanded
  per element, so ordered payload tables fold without whole-program evaluation.
- The randomized suite grew to 309 cases across nine generator families,
  including repeat/until counters, table-field induction, backward-goto loops,
  ordered ipairs arrays, generalized-iteration sums and long library-driven
  payload builders.

### Product polish (v0.3.0)

- Double-clicking `BAKA.exe` opens the workspace in a native Tauri window; the
  same window is available as `BAKA ui`. The workspace is never sent to a
  browser, and the API listens on an ephemeral loopback port chosen by the OS.
- One engine, two artefacts: `BAKA.exe` carries the user commands
  (`deobfuscate`, `analyze`, `run`, `fetch`, `ui`, `guide`) and `BAKA-dev.exe`
  adds `verify`, `serve`, `capabilities` and `bench` behind the `dev` feature.
- `deobfuscate` writes `<stem>.deobf.<lua|luau>` next to the input by default,
  switches to stdout for stdin, `--text`, `--url`, `--stdout` and `-o -`, and
  accepts `-o FILE` for an explicit destination.
- Short aliases (`deobf`, `info`, `exec`, `get`, `app`), a `guide` command and
  a rewritten help header make the CLI self-explanatory.
- The executable embeds an application manifest (Common Controls 6,
  per-monitor DPI awareness, Windows 10/11) and its window icon. Tauri's
  dialogs import `TaskDialogIndirect`, which only the version 6 library
  exports; without the manifest the loader terminated the process with
  `0xC0000139` before `main`.
- The Lua pattern `+` quantifier now consumes one mandatory repetition before
  expanding, matching the reference implementation in `lstrlib.c`; a runtime
  regression test covers a quantifier that must match a non-empty run.

## Failure backlog

These are known, reproduced weaknesses. Each entry should gain a test before a
fix is attempted, and the test must stay in the suite afterwards.

| ID | Symptom | Status |
| --- | --- | --- |
| F-001 | Dispatcher wrapped in `do ... end` was not recovered | fixed: initialisations are inherited into do/if blocks |
| F-002 | Dispatcher terminating through a default `else break` was not recovered | fixed: default branch is traced as a stop |
| F-003 | Plain Lua containing `local function` was labelled Luau | fixed: syntax-weighted dialect detection |
| F-004 | Decoder evaluation reprinted and reparsed each call (794 ms for 120 calls) | fixed: direct MIR invocation, 16 ms |
| F-005 | `repeat/until` dispatchers | fixed: traced like while dispatchers |
| F-006 | Dispatcher state updated arithmetically (`pc = pc + 1`) | fixed: arithmetic transitions are evaluated symbolically |
| F-007 | Table constants are not propagated | fixed: single-assignment literal tables are folded |
| F-008 | `yield` does not suspend | fixed: a stackful fiber parks the body and passes values both ways; `status` tracks `running`, `normal`, `suspended` and `dead`, `running` returns the innermost thread, `close` discards a suspended body and reports a stored failure once, and every context shares globals, upvalue cells and the sandbox budget. A yield from the main thread raises, and a yield across a native library callback raises the reference C-boundary error and leaves the thread dead; pcall and xpcall stay yieldable and the xpcall message handler does not |
| F-009 | VM bytecode is not lifted | open (partially fixed: M3, `vm-lifting`): closed deterministic VMs fold to their primitive result, and a bounded loop over a literal byte stream is specialised into its executed arms, with a local counter or one literal cell of a confined table, including a stream reached through nested literal constructor fields (`vm.code[pc]`) and an element read through one pure local decoder (straight-line or sandboxed under a purity proof) (`dec(vm.code[pc])`), and a dispatch through a proven literal handler table; runtime-dependent opcode reads remain planned |
| F-010 | Loaded chunks cannot use a custom environment | fixed: `load(..., env)` swaps a table environment per chunk |
| F-014 | `_ENV` is not synthesised as an upvalue | fixed: `local _ENV` redirects free names, an implicit `_ENV = t` rebinds a chunk cell that earlier closures captured, and a loaded chunk keeps its cell across calls; Luau keeps `_ENV` ordinary |
| F-011 | Direct table iteration refuses whole-program folding | open by design: iteration order is unspecified; an order-independent integer fold over a confined table is certified by its `Int` result in whole-program, prefix and helper-call evaluation, including `pairs`, `next` and Luau generalized iteration, while every other direct-iteration shape stays refused |
| F-013 | A second table dispatcher sharing a state table is refused | fixed: read accounting is per loop and a literal cell store re-establishes the state |
| F-015 | A repeat/until dispatcher could execute the exit state's branch | fixed: the until test is evaluated after the body, before the next branch |
| F-012 | `string.pack` / `string.unpack` are missing | fixed: the Lua 5.4 packing format language is implemented and tested |
| F-016 | Luau buffers are native-endian, so a multi-byte fixture is not bit-stable across architectures | open by design: this matches Luau; documented in the capability matrix |
| F-017 | Flow-sensitive table folding folded a cell read in a `while` condition even though the body wrote that cell, so the loop became infinite | fixed: loop-written tables are dropped before the condition is folded |
| F-018 | Dispatchers with string/boolean state, a literal transition map, a shared trailing update, a cell loop-exit test or one dispatch branch were not recovered | fixed: state is a generalized literal, transition maps and shared updates are traced, and cell tests are recognized |
| F-020 | Handler-table dispatchers were linearised but the state chain survived because the dead handler closures kept their captures pinned | fixed: reachability-pruned capture lists and dead closure bodies |
| F-021 | A pure library call only folded when an argument was a literal table | fixed: a whitelisted pure member folds over any literal arguments |
| F-022 | Removing an unused local whose only value was a numeric expression printed an invalid statement | fixed: only call expressions become expression statements |
| F-025 | A closed bytecode interpreter was never evaluated because its dispatch loop ended in `else error("bad opcode")`, and `error` was treated as an unknown global | fixed: `error` is an abort global; a run that actually reaches it never folds |
| F-026 | A function containing a callback closure (the common `s:gsub(".", function(c) ... end)` decoder) could not be evaluated at all | fixed: a closure is allowed in immediate-call and synchronous library-callback position, its body is checked recursively, and a method receiver on a parameter must be a literal string at the fold site |
| F-023 | A table-backed dispatcher was unflattened although its state table had escaped to a call or an alias before the loop, so the rewrite returned a different value | fixed: a value-use scan drops every tracked cell of an escaped table |
| F-024 | `pcall(os.execute, ...)` was not reported as a process capability because only callee paths were classified | fixed: resolved paths in call argument position are classified too |
| F-019 | A conditional cell update was still refused after the condition was provably constant | fixed by pass order: constant propagation simplifies the update first; a genuinely dynamic update stays refused |
| F-027 | A prefix that leaves a closure or a table reachable from a second live local is not folded | open by design: closures and shared table identity are not serialisable |
| F-030 | A prefix could not call a handler stored in a local closure table, so a dispatch-table VM stayed intact before a host dependency | fixed: a table whose single constructor and later writes only hold validated pure closures is a dispatch table; a non-closure write or a plain-value use demotes it |
| F-031 | A prefix ended at the first goto or label, so a goto-driven dispatcher was never executed | fixed: jumps inside the prefix execute; a jump that crosses the replacement boundary refuses the rewrite |
| F-032 | `assert(load(<literal source>))` was not recognised as a load candidate, so a decoder wrapped in assert kept its dynamic load | fixed: a one-argument global assert around a literal load/loadstring is unwrapped |
| F-033 | A computed flat table result kept the whole program unfolded | fixed: whole-program replay serialises literal tables recursively; shared, cyclic, holed and metatable-bearing tables stay refused |
| F-034 | A whole program was refused because one `pairs` loop accumulated a scalar, even though the result is the same in every iteration order | fixed: a fresh local table folded into one integer accumulator with `+`, `*`, `&`, `\|`, `~` is proven order-independent and sanctioned for whole-program evaluation, certified by the runtime `Int` type; every other `pairs`/`next` use stays banned |
| F-035 | A loop whose induction variable lived in a table field (`while state.i < 4 do state.i = state.i + 1 ...`) never unrolled, so a VM with table-held registers kept its interpreter | fixed: `unroll` tracks integer fields of a confined local constructor, proves the field's initial value and literal increment, substitutes reads and preserves the final field value; capture, escape, computed keys and whole-table replacement refuse the rewrite |
| F-036 | A loop written as `::top:: ... if x < n then goto top end` survived every pass because the exit test is the trailing statement, not a leading guard | fixed: `unroll` recognises a uniquely defined and uniquely targeted backward-goto loop, proves its literal counter and increment, and emits the body once per iteration with the final counter value preserved; a duplicate reference, nested control flow or `return`/`break`/`continue` inside the region refuses the rewrite |
| F-037 | A closed decoder that calls `tostring` or `string.format` on a number was refused by whole-program evaluation because both calls were banned outright | fixed: both run under a stable-string certificate that aborts on any table, function, thread, userdata or buffer rendering, so only deterministic primitive text can be replayed; a value derived indirectly from an object rendering is covered too |
| F-038 | A Luau script whose only dialect marker was `\|=`, `&=`, `<<=` or `>>=` was executed with Lua iterator-call semantics | fixed: the bitwise and shift compound assignments are Luau-only markers, so the runtime selects generalized iteration and Luau number handling |
| F-039 | A lazy capture in front of a failing pattern element stayed closed while the matcher backtracked, so `(.-)` inside `^%s*(.-)%s*$` raised `invalid pattern capture` | fixed: the capture is reopened when the continuation fails, mirroring Lua's `end_capture`; runtime tests and the Lua 5.4 oracle cover lazy, nested and backtracked captures |
| F-040 | `<=` and `>=` negated the `__lt` result and ignored `__le` unless `__lt` was absent, which is the opposite of Lua's rule | fixed: `__le` is preferred, the `__lt` fallback negates the swapped comparison, and the reversed operators swap operands first |
| F-057 | A dispatcher whose default `else` arm stored the next state (`else s = 3 end` before an exit test) was never recovered, so the loop survived whenever a host read kept whole-program evaluation out | fixed: a default arm that ends in a state update is traced as the last handler, and the update is evaluated against the state the trace reached the arm with |
| F-041 | Strings had no metatable value: `getmetatable("abc")` was nil, a missing field indexed the library directly, and `getmetatable("").__index` edits were invisible | fixed: one shared live string metatable with `__index = string`, exposed by `getmetatable`, used by every string index and honouring `__metatable` |
| F-029 | A folded infinity printed as `1/0`, which re-parses as an expression, so the printer fixed point failed and `math.huge` stayed unverified | fixed: infinity prints as `1e9999`, and NaN is never folded because it has no literal spelling |
| F-045 | `%a` printed a denormalised subnormal and accepted modifiers; `%#.0e`/`%#.0g` dropped the radix point | fixed: Lua's own hex normalisation, modifier refusal and alternate-point rule, covered by the Lua 5.4 oracle |
| F-046 | Compile-time `string.format` used a partial duplicate of the runtime builtin, so correct folds with precision or alternate forms were computed differently and rejected by verification | fixed: both paths share `format_values`; previously rejected conversions now fold and verify |
| F-044 | `%.d` and `%.f` treated a bare precision as absent, so zero integers kept a digit and floats used six decimals; an unknown conversion dropped its flags from the error text | fixed: a precision with no digits is explicit zero, and the invalid-conversion message prints the whole specification; the Lua 5.4 oracle covers both |
| F-042 | A closure binding that was defined twice folded every call through the last definition, so a call before the reassignment ran the later body | fixed: `closure_of_var` only keeps bindings with exactly one definition; the call graph and call folding see no target for a reassigned variable |
| F-043 | A closure stored in a local constructor table (`local f = t.f`) was not resolved, so the call stayed unfurled although the field is immutable | fixed: a table that is never captured, replaced or used as a value contributes its literal-key closure fields as bindings; a field write, escape or computed key refuses the analysis |
| F-028 | A prefix ended at the first `pairs` loop, so a decoder that iterated a literal map kept its interpreter | partially fixed: unspecified order still refuses `pairs`, but `ipairs` (including an alias) over a literal array, `string.gmatch` over a provably string subject and local `table.insert`/`remove`/`move`/`sort` builders now fold |
| F-047 | A dispatcher whose transition was routed through a pure helper closure (`s = next_of(s)`) stayed a loop, because only literal, arithmetic and table transitions were traced | fixed: a single-definition closure with one parameter, no captures and a body that only matches that parameter against literals and returns literals is a transition function; extra parameters, upvalues, global comparisons and computed returns refuse |
| F-048 | The sandbox installed the global table as its own `_G` field, a strong reference cycle: every interpreter retained its whole standard library (about 7 MB per debug run), so a parallel 45,000-case fuzz run grew past 23 GB and aborted | fixed: the interpreter removes `_G` from its global table on drop; `_G` is the live global table for the whole run, and a run that leaves script-created cycles (a local function capturing its own cell) still retains those objects because the runtime has no collector |
| F-049 | A `load`/`loadstring` chunk stored the caller's global table as its environment, so a local closure that kept the chunk alive after the run also kept the whole standard library alive (about 0.8 MB per combined-payload debug case; the 5000-case family was killed at 2.8 GB) | fixed: a chunk that inherits the root environment stores a marker and resolves the interpreter's root table at call time; an explicit `load` env table remains strongly referenced like Lua's `_ENV` |
| F-050 | A dispatcher whose next state was computed by a helper that is itself a literal dispatcher stayed a loop: only a flat comparison chain was accepted as a transition helper | fixed: a `while true` returning branch chain, a parameter-rewriting loop with a literal exit test and the same loop over a fresh local literal map are simulated for each concrete state; missing branches or map keys, cycles, computed updates and non-literal exit tests refuse |
| F-051 | Expanding a multi-return helper rewrote its final returned expression with the single-value rule when that expression was itself another multi-return call, so all but the first nested result disappeared | fixed: spliced values before the last are truncated to one, while the last keeps the expanding adjustment; covered by a pipeline case and a randomized structural variant |
| F-052 | Inlining moved a local argument into the helper body even when a closure captured that local, so a call inside the body could reassign it before the substituted read and change the result | fixed: an argument is movable only when it is a literal, closure, table of those or an uncaptured local; covered by a captured-write pipeline case |
| F-053 | A script using `setfenv`/`getfenv` (the common obfuscator environment preamble) was reported unverified because environment mutation was refused as unsupported | fixed: closures carry the environment they inherit, `setfenv(1, t)` re-targets the calling function and returns it, `setfenv(0, t)` replaces the thread environment, stack levels count native frames, and reads honour `__index`; `_ENV` remains F-014 and C-function environments stay refused by contract |
| F-054 | A nested `load` inherited the caller's custom environment, and a reader function was refused, so Lua 5.4 loader programs fell back to an unverified reprint | fixed: `load` without a fourth argument uses the global environment, `loadstring` uses the thread environment, reader functions concatenate until nil or an empty string, numbers convert to source text, reader failures become nil plus the message, and the mode checks both chunk kinds; an explicit nil environment installs a nil `_ENV` and raises on the first global access |
| F-055 | A capability stored in a literal dispatch table was not counted, so a VM with `[70] = setfenv` scored as if it could not change its environment | fixed: literal table values are resolved and classified; a path that is only tested and a reassigned alias still do not count |
| F-056 | A single-line VM produced one identical `opaque-predicate` finding per provable branch | fixed: equal verdicts on one line are grouped with an occurrence count |
| F-058 | A dispatch-table interpreter kept `vm:step(...)` calls behind table lookups, so its handler bodies stayed hidden even when whole-program evaluation could not run | fixed: a provably stable literal handler table and a `setmetatable({...}, {}):method()` seed resolve method calls; a safe handler body is copied with self bound through a named local, arguments evaluated once, parameter names preserved and returns adjusted; a copied body is expanded again so handler-to-handler chains are followed within a depth bound, and a `return vm:step(...)` site is expanded when the handler's return arity is uniform on every path, or copied verbatim when it is not; a handler body may contain loops, and a return inside one writes a result flag that exits every enclosing loop; handler-to-handler calls feed a self-leak fixed point; table escape, writes or reads of handler names, upvalues that are not visible at the call site, a dynamically sized extra argument list for a vararg handler, dynamic self indexes, unsafe `error` levels, shadowing globals and a free global under a lexical `_ENV` refuse the site; a closure created by a handler is copied by cloning its own frame and remapping its captures, while a closure that captures the receiver refuses the handler |
| F-059 | A dispatch handler declared with `...` was never copied, so a vararg VM step kept its table call | fixed: a vararg handler is copied when every extra argument has a fixed position, each value is evaluated once into its own temporary, and `...` follows Lua's expansion rule; a trailing call or vararg at the site keeps the dispatch call, a `return ...` keeps a return site, and a vararg handler without a named first parameter is never copied because its receiver arrives through `...` |
| F-060 | A dispatcher that called a handler with the explicit `vm.step(vm, ...)` spelling kept its table lookup because only method calls were recognised | fixed: a plain call that reads a literal handler field and passes the same stable table as its first argument is expanded like a method call; the field read is proven to be the handler and the table is not used as a value, a handler-to-handler chain and the return-arity fixed point follow the explicit form too, and a different first argument refuses the site |
| F-061 | A dispatch table built as `local vm = {}` with `function vm:step()` stores was invisible to handler summary, which only read one constructor | fixed: a table declared empty takes handlers from consecutive field stores immediately after the declaration, so no use can observe a partial table; a later overwrite, a computed-key write or any other write to a handler name drops it, and a function with a goto or label is refused because it can jump over the stores |
| F-063 | A dispatcher branch or default arm that read the state (`out[state] = x`, `acc = acc + state`, `names[state]`) kept the loop, because every read outside the dispatch conditions was treated as an observation of a live state | fixed: each read inside a recovered arm is replaced with the literal state the trace reached that arm with; a write or a capture still refuses, and the variable keeps its final value when it is read after the loop |
| F-064 | A handler spliced verbatim at a return site appended a bare `return` after a copied top-level `return`, producing invalid Lua; dead-code removal hid it in the default pipeline | fixed: the closing return is emitted only when the copied body falls off its end, and a regression test reparses the output with DCE disabled |
| F-065 | Simplifying a folded block that always exits spliced its statements into the enclosing block even when more statements followed, leaving a return in the middle of a block and unparsable source | fixed: an exiting block is unwrapped only when it is the last statement of its enclosing block, and the unreachable tail is left to dead-code removal |
| F-062 | A handler table captured by a dispatch loop closure was refused outright, so a VM whose interpreter ran through a local function stayed unexpanded | fixed: a captured table is tracked when the module uses no environment or debug introspection and never indexes `_G` or `_ENV`; the reachable closure bodies are scanned like every other function, and a `debug`, `getfenv`, `setfenv`, `_G` or `_ENV` reference (including `_G.debug`, `_ENV.debug`, `_G.getfenv` and `_G.setfenv`) keeps the refusal because `debug.setupvalue` or `debug.upvaluejoin` could rebind the upvalue cell without a visible write |
| F-066 | A nested table built by flow (`local vm = {}; vm.code = { ... }`) is not folded, so a VM that fills its code vector after declaring its state table keeps every later read | partial: a straight-line prefix of literal-key stores of literal-only values merges into the constructor at any literal-key path whose intermediate cells are constructors, so both `vm.code = { ... }` and `vm.code[1] = ...` are recognised; a computed key, a call value, a path through a missing or non-table cell or an intervening statement stops the merge, and the flow-sensitive pass still keeps a flat cell model, so a nested table mutated after a non-literal build stays opaque |
| F-067 | A state update written as a multiple assignment (`pc, x = 5, value`) was refused, so a dispatcher that kept a payload in the same statement stayed a loop | fixed: the state target is consumed, the remaining targets are emitted at the same position inside their `do ... end` wrapper with state reads substituted, and an extra discarded value, a duplicate state target or a state value fed by anything but the state keeps the loop |
| F-068 | A Luau if-expression with two or more `elseif` branches failed to parse, so an obfuscator that emitted a chained choice never reached the engine | fixed: the branch tail is parsed recursively into nested if-expressions, every branch keeps lazy evaluation, the chain draws from the general nesting budget, and a single `else` remains required |
| F-069 | An index, field, method or call suffix crossed a statement boundary after a function literal, so `end (x)[1] = 2` parsed as a call on the closure and failed at `=` | fixed: a suffix applies only to a name, a parenthesised expression or a chain built from one; a type assertion remains valid on any expression, while a call after one still needs parentheses |
| F-070 | A trailing conditional update whose paths store different next states kept the dispatcher | fixed: both paths are traced, the branch is emitted once, and they rejoin at the first state the second path reaches or leave the loop at one shared exit state; a trailing `state = cond and A or B` is the same fork when `A` is a truthy literal |
| F-071 | A forked dispatch update is still preserved when a path cycles through another state | partial: a split exit at the dispatch tree is recovered, with each side writing its own final state when a later read observes it and nothing when the state is dead after the loop, a fork met while following a path may split the same way (each nested side writes its own value and the path ends there), a split inside a nested state choice is recovered the same way and a choice leaf may stop at the loop exit or by a break, writing the state it stopped at only when a later read observes it, a side that stores the state a fork was met in rebuilds that arm and its test as a loop in the position the path reached it (a top-level declaration in that arm is hoisted before the loop, while a captured, nested or `_ENV` declaration, or a merge into the enclosing trace after a hoist, keeps the dispatcher), a side that stores a state the trace already visited moves the visits in between into a `repeat` or `while true` lap that exits at the other side's state (a declaration in a lap stays in the loop body, no hoist is needed, so a captured or nested declaration and a `repeat ... until` dispatcher are covered too), a cell-state cycle now becomes a loop like a scalar one, a nested fork whose repeating side reaches the fork through a fixed chain of other arms rebuilds the chain as the lap and emits the leaving side's chain and return after the loop (a chain that meets another fork still keeps the dispatcher), and a cycle that closes through the storing side of a return fork becomes a `while true` whose only exit is that return; a trailing guard no longer refuses: it is cut before the dispatch region is read, so a guarded dispatcher with a forked update or a range switch collapses like an ordinary one; a cycle that closes after a branch or another cycle was emitted, or whose stored state the loop already exits at, still keeps the dispatcher |
| F-072 | A fork path that reached a second fork kept the whole dispatcher | fixed: the second choice is traced on both sides and emitted as a nested branch at the position the first path reached it, the shared state it reaches continues the trace, and its two sides may leave the loop at the same state; a nested fork whose sides leave at different states is recovered as its own split exit (see F-071) |
| F-073 | A trailing fork whose one side returned from the enclosing function kept the whole dispatcher | fixed: the return is emitted on its side of the branch after that side's effects, with every state read replaced by the visit's literal, and the trace continues from the state the other side stores; a returning side that writes the state, jumps, contains another return, or is met while tracing a fork path still keeps the loop |
| F-074 | A loop that tested a control flag while its arms advanced a separate state local kept the whole dispatcher | fixed: a trailing falsy store into the flag ends the trace and the flag is removed with the loop; a flag read by an arm, captured by a closure or stored anywhere but as the trailing falsy statement of its block still keeps the loop |
| F-075 | A nested fork met on an outer else path kept the whole dispatcher when its merge was a state the then path also visited | fixed: the merge arm is emitted by the main trace and is no longer recorded as emitted by the nested path |
| F-076 | A dispatcher arm that contained its own loop with a `break` or `continue` kept the whole dispatcher | fixed: a loop-control statement inside a loop nested in the arm stays bound to that loop and no longer refuses the arm, so a decode or retry loop inside a handler is copied with it; a `break` or `continue` outside every nested loop, or a `goto` or label anywhere in the arm, still keeps the dispatcher |
| F-077 | A dispatcher whose state was stored and tested as an offset from a runtime base local kept the whole loop | fixed: when the base is invariant and every state use is a comparison with `base + k` or a store of one, the loop is rebased to absolute values and recovered; a written base, a captured state, a read after the loop or a value use still keeps the loop |
| F-078 | A dispatcher arm whose next state was selected by a nested `if`/`elseif` tree kept the whole loop | fixed: every path of the tree is traced from the state it stores and emitted in its own branch, with the whole dispatcher collapsing when every leaf returns from the enclosing function; a leaf that breaks, a cell dispatcher or a path that cycles still keeps the loop |
| F-079 | A recovered cycle reprinted an arm-local declaration inside the loop, so the header, the repeating effects and the exit observed the first lap's value | fixed: the repeated visit's top-level declarations are hoisted into the enclosing block, both copies are rewritten into assignments, and one binding serves the loop header, the per-lap effects and the exit; a captured local, a `_ENV` local or a declaration in a nested block keeps the dispatcher |
| F-080 | A bounded counter loop written as `while i <= n do ... i = i + 1 end` stayed a `while` when its body could return, because `unroll` refuses any loop whose counter escape it cannot place, so a decode loop with an early return was never canonicalised | fixed: `simplify` rewrites the loop to `for i = start, n do ... end` when the counter has one block-local binding, a pure integer start and limit, exactly one trailing increment and no other write, `continue`, `goto` or label in the body, and no read or write outside the loop; a captured counter, an unsplittable multi-target initializer, a non-integer Lua counter, a Lua integer limit at `i64::MAX`, or a Luau start or limit outside `[-2^53, 2^53 - 1]` keeps the `while` |
| F-081 | A binding declared bare and stored once (`local run` then `run = os.execute`) was not resolved, so a hidden shell call scored zero | fixed: a store that follows the declaration in the same block resolves the alias when no intervening statement reads or writes the binding and the function has no goto or label; a store after a read, a conditional or repeated store, a second store and a captured binding stay unknown |
| F-082 | A Luau chunk that declared `_ENV` or wrote a global of that name was converted to Lua with the load-bearing spelling, so an ordinary local became the environment and a global store silently rebound it; a Luau `_ENV = t` store was refused at lowering | fixed: a Lua target renames the Luau binding and prints a Luau global of that name as `_ENV._ENV`, a Lua source keeps its spelling, and a Luau `_ENV = t` lowers to a global place |
| F-083 | The sandbox stored multiple assignment targets left to right in both dialects, so a Lua chunk with a repeated target folded to the wrong value and verified against its own order | fixed: the sandbox stores targets right to left in Lua and left to right in Luau, matching the reference compilers; runtime, pipeline and reference-oracle tests cover it |
| F-084 | The folder parsed `tonumber` text with Rust's grammar and folded `math.fmod` as a float, so `"nan"`/`"inf"` were accepted, `"0x1p4"` became the integer 16, an integer fmod printed `2.0` and `math.fmod(1, 0)` folded instead of raising; a NaN result became a `(0/0)` literal that broke the printer fixed point | fixed: numerals go through the sandbox parser shared with the runtime, non-numeral text folds to nil, `math.fmod` keeps the integer overload and refuses an integer zero divisor, and every NaN-producing fold keeps the call; const-eval, pipeline, engine, host-reference and Lua 5.4 conformance tests cover it |
| F-085 | A Lua 5.4 local attribute (`<const>`/`<close>`) counted as Luau syntax evidence, so the chunk ran with Luau number semantics and printed `1` for the literal `1.0` | fixed: attribute syntax selects the Lua dialect; a `<close>` local remains an honest lowering refusal until `__close` is modelled |
| F-086 | A Luau chunk used the Lua number grammar and a writable library: `tonumber` rejected `inf`, `nan` and hexadecimal floats, wrapped a base conversion into a signed integer and refused a numeric first argument, `table.freeze` accepted an already frozen table, `table.clone` kept the frozen flag, every library table was writable, and argument checks used Lua wording or the wrong order | fixed: runtime and folder share a C-grammar Luau numeral parser and a wrapping digit accumulator that accept the `0x` prefix for base sixteen, a Luau run freezes every library table and the shared string metatable (a second freeze and every write through one raise, a clone is writable, and a protected metatable blocks `freeze` and `clone`), and `type`, `typeof`, `getmetatable`, `assert`, `select`, `rawlen`, `setfenv`, `rawset`, `setmetatable` and the buffer accessors report the reference wording; `_G` stays writable for Roblox; runtime tests and the Luau reference suite cover it |
| F-087 | A hexadecimal literal below the subnormal boundary was flushed to zero, `tonumber` rounded the digits twice, and neither the Lua/Luau hexadecimal conversion nor `math.log(x, 2)` distinguished its dialect | fixed: `baka_parser::number` reproduces Lua 5.4's `lua_strx2number` for the lexer and the Lua `tonumber`, the Luau `tonumber` uses the correctly rounded conversion, and `math.log(x, 2)` takes the reference's platform expression (Windows Lua `log(x)/log(2)`, Luau `log2` on every platform); parser, runtime, engine and reference-oracle tests cover it |
| F-088 | A NaN printed as `-nan` on every host and `%010f`/`%010g`/`%010e` zero-padded infinity and NaN, so a program that printed a non-finite value agreed with no oracle | fixed: the sandbox spells a NaN the way the host C library does (`-nan(ind)`, `nan(snan)`, `nan`, upper in `%E`/`%G`) and pads a non-finite conversion with spaces even under the zero flag, in both the Lua and Luau formatters; runtime tests cover it |
| F-089 | A Luau interpolated string with `{{` was accepted and rewritten, although Luau refuses the doubled brace and asks for `\{` | fixed: the interpolation lexer reports the reference wording before parsing the contents, and a parser test covers the rejected doubled form, the documented escape and a nested table expression |
| F-090 | A `getfenv()` alias of the global environment was not followed, so a decoder that read its library through the returned table stayed opaque | fixed: the zero-argument call resolves as `_G` for a literal library member and a chain through a library table, while any `setfenv` and any level argument keep the conservative refusal; constant-evaluation tests cover the alias, the chain, a second write and a write through it |
| F-091 | The pristine proof inspected only write targets, so a library table or environment table passed to an unknown function, stored in a constructor, assigned to a global or returned could have a member replaced and a later library call still folded against the stock table; a `setfenv` named through an alias was missed | fixed: every value that names a library table or the environment must be a tracked alias or a direct member read, and a call argument, table field, global assignment or return of one refuses folding; `getfenv` and `setfenv` are resolved through aliases, so an indirect environment call is seen; constant-evaluation tests cover each escape |
| F-092 | `io.write` and `io.stdout` were absent, so the sandbox had no byte stream and a program that wrote without a newline or interleaved `print` with `io.write` could not be run or compared | fixed: the sandbox captures exact stdout bytes (bounded by a fatal 16 MiB output budget), `io.write` and `io.stdout:write` use the reference string/number conversion and argument errors while preserving a partial write, `io.stdout` is a stable userdata with `write`, `flush` and `close`, and differential verification compares the bytes and includes them in the outcome key; runtime and engine tests cover interleaving, number text, method-name errors and the closed-file error |
| F-093 | A range-tree leaf that left the enclosing function from both sides of a nested test kept the whole dispatcher, although every path ended the same way | fixed: a trailing `if`/`elseif` chain whose every branch returns is treated as the arm's own exit, the branch is kept at its position and the trace stops, while a branch that breaks still keeps the loop |
| F-094 | `_G` and a zero-argument `getfenv()` were refused by every structural gate even when the module only read a stock library through the returned table, so a decoder that spelled `string` through the global table stayed opaque in whole-program and closed-region evaluation | fixed: one root-environment certificate proves the module never replaces or mutates the environment, never calls `setfenv` (also through an alias), never binds or reads `_ENV`, never installs or reads a metatable through it, never passes or stores the table, and uses `getfenv` only as a zero-argument read; whole-program, closed-region, VM lifting, handler recovery, constant propagation and call evaluation consume it, while a level argument, `debug`, a dynamic `_G` key, a write rooted at the environment or a loader with a custom environment keeps the old refusal; transform and engine tests cover each escape with its positive control |
| F-095 | A fork side that performed work and stored no state kept the whole dispatcher, although it implicitly kept the state the fork was met in and re-entered the same arm | fixed: such a side becomes the lap of a self-cycle (its effects run once per iteration while the other side's target continues after the loop) for a scalar state and a literal table cell, and a side that calls a function keeps the dispatcher because the call could write the state through an upvalue that no later store overwrites |
| F-096 | A returning fork met while following a fork path kept the whole dispatcher | fixed: the return stays on its side at the position the original evaluated it and the path continues from the state the other side stores, and a storing side that re-enters a visit of the same path closes the region from that visit into a `while true` lap whose only exit is that return (scalar and cell state); a storing side that re-enters a state the enclosing trace emitted keeps the dispatcher |
| F-097 | A decoder that read a shared module table stayed uncalled because a capture had to be fully literal or a bare alias, even when the table only held literals plus the closures that read them | fixed: a table whose single definition is a constructor plus consecutive literal-key stores is frozen when every other use is a literal-key read, a length read or a read-only library argument; a capture copies exactly the fields the evaluated worklist observes, so `M.k` and `M.t[1]` are available while an unread closure field is not copied; a direct call through a literal field path resolves the closure stored there; a bare or dynamic-key use, a needed closure or unknown field, a write after the prefix and two captured names of one table refuse the capture |
| F-098 | A decoy closure that nothing could call still blocked every proof: a dispatch table with an unread handler that mentioned `_G`, or an unread local closure that wrote a library, kept whole-program, closed-region, handler and library evaluation refused | fixed: reachability is proven per closure occurrence, starting at the main chunk and never entering an unread one; a closure bound to a local no expression reads, or stored directly in a field no expression reads of a local table whose constructor and contiguous literal-key stores form a confined prefix, is dead, and the library, environment, whole-program, closed-region, handler, VM-lift and constant-propagation certificates skip its body. A bare or dynamic-key table use, a store after the prefix, a table declared under two captured names, a `goto` or label in the function, a `debug` mention in a body that can run and any environment access in a body that can run (`_G`, `_ENV` or `getfenv` reads, `setfenv`, `load`, `loadstring` or `dofile` calls) keep every body live. Engine and unit tests cover the folding decoy, the escaping table and the debug refusal |
| F-099 | A tail-recursive function hit the sandbox stack-depth limit after 180 frames, so a valid Lua/Luau decoder or whole program could not be executed and every fold that needed it stayed unproven | fixed: a call in return position is a proper tail call; the callee and arguments are evaluated in the caller and the frame is replaced when the target is a closure of the same chunk, including a `__call` handler of a table or userdata, while a call whose result the caller consumes still counts against `max_depth`; a parenthesised or Luau type-asserted call stays ordinary because it truncates to one value, and a target in another chunk or a native function is entered through the ordinary path. Runtime tests cover direct, mutual, method and callable-table tail recursion, a protected tail call, truncation and a trailing multi-return argument, and an engine test folds a 1000-iteration tail-recursive sum past the old limit |
| F-100 | The sandbox call-depth limit was a fatal budget error, so `pcall` and `xpcall` could not catch it and a program that overflowed deep inside a protected loader aborted the whole run, although Lua and Luau raise a catchable `stack overflow` there | fixed: the depth gate raises a catchable `stack overflow` error with the budget kind (settled with the reference position prefix), unwinding restores the depth budget, an uncaught overflow still reports the budget status, and `coroutine.resume` reports the reference `C stack overflow` for a resumer chain at the shared limit instead of aborting; runtime tests cover `pcall`, `xpcall`, a later call at the restored depth, a fiber body that overflows and a recursive resume chain |
| F-101 | The automatic differential budget was a fixed five million steps, so a 500 KB payload decoder exhausted it on both sides of every profile and the reconstruction stayed unverified with a `budget` verdict, although the same program completes in about 145 million steps | fixed: the automatic budget grants 512 steps per source byte above the five-million floor and below the existing 500-million ceiling, the per-run wall-clock limit is derived at 8,000 steps per millisecond, and verification, `run` and the dynamic loader probe use it; an explicit `max_steps` or `verify_case_ms` still pins the requested value and the speculative whole-program and closed-region probes keep the fixed default; unit tests pin the floor, the scale, the ceiling and the explicit-value path |
| F-102 | A flattened helper that initialised its state in one declaration or assignment with its counters (`local B, J, I, b = base - 0x45, 0, 0, 1`) kept the loop, because the affine rebase accepted only a statement that bound exactly one variable | fixed: the rebase reads the state from the loop condition, finds the slot that initialises it among the statement's variables or targets, and rewrites only that slot, so a state declared beside its counters is rebased and recovered; a state missing from the statement, a base stored by the same assignment, a captured or outliving state, a written base and a value use still keep the loop; pass tests cover a shared declaration, a shared assignment and the base-rewriting refusal |
| F-103 | The pristine proof read only unconditional aliases and exact index chains, so `local E = _G or {}` followed by a write through `E`, or a store rooted at `(_G or {}).math`, could replace a library member while a later library call still folded against the sandbox's stock table | fixed: a logical choice, a Luau if-expression, a truncation, a type assertion and a literal index of such a selection resolve as a may-path, and a value that may be a library table or the environment is refused in every binding, escape and store position; the may-path is never used to fold a call, so a conditional alias stays unresolved; pass tests cover a bound selection, an inline selected receiver chain and a global-free closure that still folds beside it |

## How to use this file

When starting a session, read the current state and the failure backlog, pick the
highest-impact open item, add a failing test, implement the general fix, run the
full suite and benchmark, then update this table and `CHANGELOG.md`.

