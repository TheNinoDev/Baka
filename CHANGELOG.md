# CHANGELOG.md

All notable changes to BAKA. The format follows Keep a Changelog; versions use
semantic versioning once the engine leaves 0.x.

## [Unreleased]

### Added

- **A decoder with a loop, a store or a branch is folded in the sandbox**:
  `local function dec(x) local y = 0 while y < x do y = y + 1 end return y end`
  now folds per iteration. A body that is not the straight-line form must pass
  a purity proof (no unknown global, no mutating or nondeterministic library
  call, no metatable read, no write outside the function's own locals and the
  tables it builds, no nested closure), then runs in the MIR interpreter with
  its literal arguments and captured literals bound under a step budget shared
  by every decoder call of the pass. Only a completed run with one primitive
  return folds; an infinite loop, a multi-value return, a simulation note or a
  non-primitive result leaves the call. A handler table keyed by such a decoder
  (`ops[dec(code[pc])]`) lifts as well.
- **A decoded read is folded outside the opcode**: a handler table indexed by
  `dec(code[pc])`, a dispatch condition such as `if dec(op) == 1 then` and a
  counter advance such as `pc = inc(pc)` now evaluate through the same pure
  decoder proof, so the read may appear inside a larger expression. A decoder
  call in a copied arm is still kept.
- **A decoder body may declare locals first**: `local function dec(x) local y
  = x + 1 return y % 4 end` now folds per iteration, provided every declared
  value folds once the parameters, the captures and the previous declarations
  are bound. An assignment or a call statement in the body takes the sandbox
  path instead; a declared value outside the closed domain or a declaration
  whose trailing names would take further returns of a call still leaves the
  loop.
- **A decoder may close over a proven literal**: `local key = 3; local
  function dec(x) return (x * 7 + key) % 4 end` now folds per iteration. A
  captured cell is substituted only when the whole module proves it has one
  write and that write is a literal; a key written by a later statement or by
  another closure, or a captured table, still leaves the loop.
- **A decoded stream element is lifted**: an interpreter often decodes each
  opcode through a pure local helper (`local function dec(x) return (x * 7 + 3)
  % 4 end; local op = dec(code[pc])`). The lifter now evaluates that call per
  iteration when the helper is a local declaration's only write, captures
  nothing, is not vararg, and returns exactly one expression with no nested
  closure. Every argument must fold to a literal and the body must fold
  entirely through the closed constant domain or the sandbox purity proof
  described above; an unknown global, an unproven capture or a dynamic argument
  leaves the loop. The opcode read, the dispatch
  conditions and the counter advance are evaluated away, so a decoder call
  inside a copied arm stays a call.
- **A nested literal stream is lifted**: an interpreter that keeps its opcode
  vector in a constructor field (`local vm = { code = {...} }; local op =
  vm.code[pc]`) now lifts like a top-level `code[pc]`. The proof walks the
  literal path and requires every table on it to be a constructor of literals or
  further such constructors with no repeated key, no write below the root and no
  value alias of a nested table; a computed-key read drops only the table
  fields it could select, which stay opaque rather than folding to nil. A
  vector filled by
  `vm.code = {...}` is merged into the constructor by the table pass first, so
  the loop lifts on the next round, and a sibling field such as `vm.tag` stays
  readable.
- **A nested dispatcher cycle through another arm is rebuilt**: a flattened
  dispatcher often meets a second fork while following one side of an outer
  fork. When one side of that fork jumps through a fixed chain of arms and
  returns to the fork's own state, the second fork is now the loop header: the
  chain becomes the lap body, the visit closes every lap, and the leaving side's
  effects, chain and `return` are emitted after the loop. The direct self-store
  keeps its existing `repeat`/`while true` form. A chain that meets another
  fork, or a leaving side that never terminates, still keeps the dispatcher.

- **A dispatch call used as a callee is expanded**: `(vm:step(...))(...)`
  and the unparenthesised `vm:step(...)(...)` used to stay a dispatch even
  though the handler was proven, because only a statement-level sink was
  recognised. A callee is evaluated before the argument list, so the handler
  body is now copied before the statement and the statement calls the local
  that holds its single result. The loader shape
  `(setmetatable({...}, {}):method())(...)` expands without an intermediate
  local, and the callee consumes one value exactly as the original call did, so
  a handler that returns several values is truncated there. A computed
  assignment target (whose prefix runs before the value) and every argument,
  operand, table-field or multi-value position keep the dispatch, because
  hoisting the handler there would reorder its effects.

- **A pure closure still evaluates when a library is replaced**: a program that
  writes a library table or reads its environment through a `getfenv` level
  argument used to disable every compile-time evaluation. Library folds stay
  disabled because the sandbox starts from pristine tables, but a closure that
  names no global at all is a pure function of its literal arguments and
  immutable captures, so it now evaluates anyway: a global-free IIFE folds to a
  literal table and an arithmetic decoder folds to its result. A closure that
  reads a library member directly or through a capture, calls a method (every
  method resolves through a shared metatable), or reaches an iterator helper
  stays in place.

- **`string.dump` round-trips through `load`**: a Lua closure can be
  serialised and loaded back instead of raising `unsupported`. The sandbox has
  no bytecode compiler, so the chunk is a synthetic Lua 5.4 header plus a
  prototype handle local to the run: it starts with the escape byte an
  integrity check expects, is stable for one prototype within a run, distinct
  prototypes serialise differently, and `load` restores the prototype with
  fresh upvalues and the requested environment. Dumping a C function raises
  the reference `unable to dump given function`, a foreign binary chunk stays
  refused, and Luau keeps `string.dump` absent.

- **A proper tail call replaces its frame**: `return f(...)`,
  `return obj:m(...)` and `return t(...)` through a `__call` handler now run
  as proper tail calls, exactly as Lua 5.1-5.4 and Luau specify. The callee,
  the receiver and the arguments are still evaluated in reference order in
  the calling frame, but a call to a closure of the same chunk replaces that
  frame instead of nesting another, so a tail-recursive decoder, loader, VM
  dispatch chain or callable-table loop is bounded by the step budget rather
  than the 180-frame depth limit. A call whose result the caller consumes
  still counts against the limit; `return (f())` and a Luau type assertion
  stay ordinary calls because they truncate the result to one value, and a
  tail call into another loaded chunk or a native function is entered
  through the ordinary path as one nested call. Whole-program, closed-region
  and decoder proofs now reach tail-recursive programs they previously could
  not execute, and differential verification runs both sides through the same
  replacement.

- **A body nothing can call no longer blocks a fold proof**: reachability is
  decided per closure occurrence. A closure bound to a local that no expression
  reads, or stored directly in a field that no expression reads of a local
  table whose constructor and literal-key stores form a confined prefix, cannot
  run, so every library and environment certificate skips its body. A decoy
  handler that only mentions `_G` therefore no longer stops a dispatch table
  from folding, and a decoy local no longer blocks whole-program purity. A bare
  or dynamic-key use of the table, a store after the construction prefix, a
  `goto` in the function, a live mention of `debug` (a mention inside a body
  proven dead is unobservable) and any read, rebind or load of the environment
  in a body that can run keep every body live, because a dynamically indexed
  environment can select `debug`; verification still compares the rewritten
  program with the input.

- **A decoder captures only the fields of an immutable module table it reads**:
  a local table built by a constructor plus consecutive literal-key stores is
  frozen when every other use in the module is a literal-key read, a length
  read or a read-only library argument. A call through one of its fields now
  receives exactly the fields the evaluated worklist observes, so
  `local M = {}; M.k = 17; M.decode = function(x) return x + M.k end;
  return M.decode(5)` folds even though the same table also holds the
  `M.decode` closure itself. A bare or dynamic-key use, a needed field that
  holds a closure or an unknown value, a store after the construction prefix
  and two captured names of one table refuse the capture; a direct call
  through a literal field path resolves the closure stored there.

- **A dispatcher leaf that returns on every path of a nested test is recovered**:
  a compiled switch arm may call into the interpreter and leave the function
  from both sides of a test over the result. The arm's trailing `if`/`elseif`
  chain now ends the trace like a bare `return`, with the branch kept at its
  position; a branch that breaks instead still keeps the dispatcher. A
  range-tree test covers the split and a nested split whose condition is
  derived from the visit state.

- **An independent host oracle for reconstructions**: a curated corpus of
  deterministic Lua programs is reconstructed, then the input and the printed
  output are both executed by a real Lua 5.4 and must agree on stdout, stderr
  and exit status. The engine's own verifier runs the sandbox on both sides, so
  a fold that agrees with a wrong sandbox and disagrees with the reference
  compiler passed unnoticed; this suite is what catches that class. It skips,
  and says so, when no Lua 5.4 executable is available.

### Changed

- **`math.random` reproduces the reference generator**: the sandbox used one
  private xorshift stream for both dialects, so a seeded program printed values
  no reference interpreter produces and a reconstruction could only be checked
  against itself. Lua 5.4 now keeps the reference's xoshiro256** state
  (`setseed`, the 16 discarded priming draws and the rejection projection) and
  Luau keeps its PCG32 state (`pcg32_seed`, the two-word double and the 32.32
  multiply), including Luau's `interval is too large` refusal. Seeded sequences
  match Lua 5.4.5 and Luau 0.749 value for value, and tests pin the first draws
  of both dialects. A rejected Lua call still consumes its draw before the
  argument error, exactly like the reference, while a rejected Luau interval
  consumes nothing.

- **Printed object identities are compared by relationship, not address**: a
  program that printed a table, function, thread, buffer or userdata used to be
  unverified because two runs never share a process address, and the
  determinism rerun reported the address churn as nondeterminism. The verifier
  now replaces each identity token with the ordinal of the first time that
  object was rendered in the same run: a repeated object keeps one number
  while two distinct objects stay distinct, so the relationships the program
  can observe are compared exactly. `%p` output keeps its runtime simulation
  note and `tostring` still shows a real address in the program's own output.

- **Coroutines really suspend and resume on a stackful fiber**:
  `coroutine.yield` parks the running body and returns its arguments through
  `resume`; the next `resume` hands its arguments back as the result of
  `yield`, and a body that returns or raises leaves the thread `dead`. Every
  coroutine shares the sandbox with its resumer: globals, captured upvalue
  cells, the step/deadline/cancel budget, captured output, the Roblox world
  and the random stream are the same objects. `status` reports `running`,
  `normal`, `suspended` or `dead`, `running` returns the innermost executing
  thread (with the Lua `ismain` flag, the thread alone in Luau),
  `isyieldable` follows the dialect, `resume` returns `true, ...` or
  `false, error`, `wrap` re-raises the body error, and `close` discards a
  suspended body without running the rest, runs a registered finalizer once
  and reports a failed body's stored error once. A suspended body is dropped
  at the end of the run, never completed, and a yield from the main thread
  raises `attempt to yield from outside a coroutine`. A yield inside a
  native library callback (a `table.sort` comparator, a `gsub` replacement,
  a metamethod reached from a host routine) raises the reference C-boundary
  error and leaves the thread dead instead of parking the callback, while
  `pcall` and `xpcall` stay yieldable and the `xpcall` message handler
  does not. In Luau a yield inside any VM-invoked metamethod (`__index`,
  `__newindex`, arithmetic, comparison, `__concat`, `__len`, `__unm`,
  bitwise, `__iter`) is refused with Luau's metamethod/C-call wording;
  `__call` and every metamethod in the Lua dialect stay yieldable.

- **A coroutine can no longer overflow its sandbox stack**: every resume runs
  its body in a fresh execution context, so the call-depth gate could not see
  the resumer chain, and the body ran on corosensei's 1 MiB default stack
  instead of the margin the gate needs. A self-resuming chain grew without a
  logical bound and a deeply recursing body faulted the process. The suspended
  resumer frames are counted in the shared budget now, so a recursive resume
  chain ends with `stack depth limit exceeded`, and each fiber reserves native
  stack for the permitted call depth, so a deep body reports the same budget
  error as the main chunk.

- **A root-environment certificate unlocks `_G` reads**: `_G` and a
  zero-argument `getfenv()` used to be refused by every structural gate even
  when the module only read a stock library through the returned table. One
  shared certificate now proves the module never replaces or mutates the
  environment or a library root, never calls `setfenv` (also through an
  alias), never binds or reads `_ENV`, never installs or reads a metatable
  through the environment, never passes or stores the table, and uses
  `getfenv` only as a zero-argument read. Whole-program evaluation,
  closed-region evaluation, VM lifting, handler recovery, constant propagation
  and call evaluation consume the same fact. A level argument, `debug`, a
  dynamic `_G` key, a `getmetatable`/`setmetatable` on the environment, a
  loader with a custom environment and any write rooted at the environment or
  a library root keep the old refusal.

- **A cycle through an earlier state becomes a loop**: a fork side that stores
  a state the trace already visited closes a loop over the visits in between.
  The region is moved into the loop body instead of being reprinted, so a lap
  that declares a captured or nested local keeps a fresh binding on every lap
  without hoisting, and a `repeat ... until` dispatcher, which the reprinting
  cycle reader refuses, is rebuilt in the same order. With no effects on
  either side the loop is a `repeat ... until`; otherwise the leaving side's
  effects run before the break and the repeating side's effects close the lap
  inside a `while true`. The trace continues from the leaving side's state. A
  cycle that closes after a branch or another cycle was emitted, or whose
  stored state the loop already exits at, keeps the dispatcher.
- **A self-cycle met on a fork path becomes a loop**: when a fork reached while
  following another fork's path stores the state the fork was met in on one
  side, that side re-enters the same arm. The arm and its test are now rebuilt
  as a loop in the position the path reached it: the arm's statements move
  into the loop body and the other side's effects and target arm continue
  after it. With no effects on either side the loop is a `repeat ... until`;
  an effect stays on its own path inside a `while true`. A cycle that returns
  through a different state, or to a state an enclosing path already emitted,
  still keeps the dispatcher. A top-level declaration in the arm is hoisted
  before the loop and assigned on every lap, so a binding the visit's prefix
  declared keeps its scope; a captured, nested or `_ENV`
  declaration keeps the dispatcher, as does a path that merges into the
  enclosing trace after a hoist: the binding would be out of scope there.
- **A fork side that keeps the state is recovered as a loop**: an arm may do
  its work and store nothing, which leaves the dispatcher at the state the fork
  was entered with, so the next iteration re-enters the same arm. That side now
  becomes the lap of a self-cycle instead of refusing the whole dispatcher; the
  other side's target arm continues after the loop, and both a scalar local and
  a literal table cell are covered. The side must be call-free, because a call
  could write the state through an upvalue and no later store would overwrite
  it before the next test.
- **A return fork met on a fork path is placed or closes its lap**: a
  trailing `if` whose one side returns from the enclosing function and whose
  other side stores the next state used to keep the whole dispatcher when the
  path reached it. The return now stays on its side at the position the
  original evaluated it, with every state read replaced by the visit's literal,
  and the path continues from the state the storing side reaches. When that
  state is one the path already visited, the region from that visit becomes the
  lap of a `while true` whose only exit is the return, so the dispatcher
  collapses to the loop it always was. A storing side that re-enters a state the
  enclosing trace emitted still keeps the dispatcher.
- **A nested state choice ends at the loop exit**: a leaf of a recovered
  choice may now stop at the loop exit or by a break instead of returning from
  the enclosing function. The branch replaces the loop, so falling out of it
  continues where the stop did; when a later read observes the state, the leaf
  writes the value the path stopped at. A fork met inside a choice leaf may
  also leave the loop at two different states: each nested side writes its own
  value, the leaf ends at the split, and the choice collapses like a top-level
  fork. A leaf that runs back into an already emitted state still keeps the
  dispatcher.
- **A guarded dispatcher's forked update is unflattened**: the trailing exit
  guard of a `while true` dispatcher is now cut before the dispatch region is
  read, exactly like the equality reader already cut it, so a forked state
  update or a binary-search range switch under a guard collapses instead of
  keeping the loop. The guard's exit test is applied to the state every visit
  and every fork side stores: a side that leaves the loop ends the trace, a
  side that continues is dispatched like any other, and a fork whose sides
  leave at different states writes each side's own value. Only the guard
  statement itself has to trail the dispatch; a guard with an `else` branch and
  a cycle that returns through another state still keep the dispatcher.
- **A nested split exit inside a recovered fork is unflattened**: when a path
  of a recovered fork meets a second fork whose two sides leave the loop at
  different states, each nested side now writes its own final state (or
  nothing when nothing reads the state after the loop) exactly like a
  top-level fork, and the enclosing path ends where the branch ends. A
  flattened dispatcher whose outer choice contains a second choice that leaves
  at two states now collapses to nested branches instead of keeping the loop.
- **A call through a frozen module table field is folded**: a field of a local
  table that is installed by its constructor or by the consecutive
  single-target literal-key stores directly after its declaration now names
  the stored closure. A direct `t.field(args)` call and a
  `local f = t.field` alias both resolve through it, so
  `local M = {}; M.f = function(x) return x + 1 end; sink(M.f(41))` reduces
  to `sink(42)`. The table must have one definition, be captured by no
  closure, never be used as a value and only be read through literal keys; a
  later field write, a computed key, a read that interrupts the store prefix,
  a goto or label, a positional/keyed collision or an expanding constructor
  tail keeps the call.
- **A counted `while` loop becomes a numeric `for`**: a loop of the form
  `local i = 1` (or a later `i = 1` store with statements in between that
  do not touch the counter and contain no goto or label at their own level)
  followed by `while i <= N do ... i = i + S end` is rewritten to
  `for i = 1, N, S do ... end`, and the descending form
  `while i >= N ... i = i - S` becomes `for i = start, N, -S do ... end`.
  The body may return, break or read the counter, so this also covers the
  bounded decode loops that `unroll` refuses because of an early return. The
  rewrite requires a single block-local binding, a pure integer start, limit
  and nonzero step (an integral Luau number is accepted because Luau has one
  number type, a Lua float and a Luau negative zero are not), exactly one
  trailing advance whose direction faces the condition, no other write,
  `continue`, `goto` or label in the body, and no read or write of the counter
  anywhere else in the block; a `goto` or label between the start store and
  the loop at their own level, a condition of an enclosing `repeat` that reads
  the counter, or a start store that assigns the counter in more than one
  target slot also refuses. The range must advance without wrapping in both
  forms: the limit plus one advance must stay representable, so a Lua limit of
  `i64::MAX` with step one keeps the `while`, which wraps and continues where a
  `for` stops, and a Luau start, limit or step outside `[-2^53, 2^53 - 1]`
  keeps it because every value the rewrite emits is an exact double. A
  closure that captures the counter, a multi-target
  initializer that cannot be split without moving a value, or a declaration
  slot whose value cannot be dropped keeps the `while`.
- **A dispatcher arm that chooses its next state through a nested
  condition tree is recovered**: when an arm ends in an `if`/`elseif`
  chain whose every path stores a state, each path is traced from the
  state it stores and emitted in its own branch, so a flattened switch
  whose first arm selects among several further handlers collapses. The
  form is accepted only when every leaf leaves the enclosing function; a
  leaf that breaks keeps the loop.
- **A dispatcher that leaves its loop through a forward `goto` is
  recovered**: when an exit arm jumps to a label directly after the loop,
  the jump leaves the loop exactly where a `break` would, so the trace
  consumes the exit and the flattened chain collapses to straight-line
  code. A jump whose label is anywhere else skips a statement a `break`
  would run and keeps the loop.
- **A transition map written as a table of helpers is followed**: a shared
  update such as `state = step[state](state)`, where `step` is a fresh
  literal table of single-return closures, now resolves like a literal map
  and the dispatcher collapses to straight-line code. The table must have
  one construction, one read in the whole module and no index write; a
  written table keeps the loop, and a missing entry refuses the visit.
- **A cycle that closes through the storing side of a return fork is
  recovered**: when one side of a trailing conditional update returns from
  the function and the storing side runs one or more arms before it
  re-enters the fork, the dispatcher becomes a `while true` whose only exit
  is that return. The state stores disappear with the flattened tree and the
  lap keeps its payload work, so a bound that is only known at run time stays
  a run-time test. The randomized return-cycle generator covers random
  starts, steps, factors and bounds.
- **A counted cycle whose dispatcher state lives in a table cell is
  recovered**: the same back-edge fork that already became a loop for a scalar
  state now rebuilds the cell dispatcher as a loop too. The repeating side's
  store into the cell disappears with the flattened tree, a later read of the
  cell still receives the state the loop leaves behind, and the randomized
  cell-cycle generator covers random steps, bounds and payload words.
- **A fork that leaves the loop at two different states is recovered**: when
  both paths of a trailing conditional update stop the dispatcher with their
  own state, the recovered branch writes each side's value when a later read
  observes it, and writes nothing when the state is dead after the loop. A fork
  met while following another path still keeps the loop until that path can
  carry two exit states.
- **A `while true` body may test its exit before the dispatch**: a leading
  `if pc == 0 then break end` runs in the position of a loop header, so the
  loop is traced like `while pc ~= 0` and the guard is removed with the
  dispatcher instead of keeping the loop.
- **A counted dispatcher cycle becomes a loop instead of keeping the
  dispatcher**: when one side of a trailing conditional update returns to the
  state the fork was met at and the other side leaves the loop, the repeating
  side is emitted as the body of a `while` loop with the fork condition as its
  header. The cycle is not unrolled, so a bound that is only known at run time
  stays a run-time test and a counter read inside the lap keeps its per-lap
  value. A fork whose both sides repeat the same state keeps the dispatcher.
- The randomized state-family suite grows a counted-cycle generator, so every
  future change is checked against random lap counts, bounds and payload words
  instead of the committed shapes only.
- **A `getfenv()` alias resolves like `_G`**: `local G = getfenv()` now binds
  the global environment for a literal library call (`G.string.sub(...)`,
  including a chain through a library table) exactly like `local G = _G`. Only
  the zero-argument call is resolved: any `setfenv` already disables the
  pristine proof, and a level argument can name an environment the chunk does
  not own, so both keep the call.
- **A library table or the environment must stay a direct member read**: the
  pristine proof only inspected write targets, so `local S = string` followed
  by `mutate(S)` or `local t = { S }` still certified the library as stock,
  and a later `S.member(...)` folded against a table the program could have
  replaced. Passing the table to a call, storing it in a constructor, assigning
  it to a global or returning it now refuses folding, and `local sf = setfenv;
  sf(1, {})` is caught through the alias too. Constant-evaluation tests cover
  every escape.
- **Calls through a `_G` alias fold like the direct form**: a single-assignment
  `local D = _G` now resolves a literal library member (`D.string.char`) to
  the same pristine path as `_G.string.char`, including a chain such as
  `local S = D.string`. A second write, a replaced `_G` or a write through
  the alias to a library member keeps the call, and the alias itself is never
  bound as a library capture because the sandbox's `_G` is not the host's.

- **A flattened state declared beside its counters is rebased**: the affine
  rebase accepted only an initialisation that bound exactly one variable, so a
  helper loop written as `local B, J, I, b = base - 0x45, 0, 0, 1` kept its
  dispatcher even though every state use was an offset from the same base. The
  pass now reads the state from the loop condition, finds the slot that
  initialises it in a shared declaration or assignment, and rewrites only that
  slot; the sibling counters keep their values. A base stored by the same
  assignment is refused, because the offset was read before the store, as are
  the existing refusals for a captured or outliving state, a written base and a
  value use.

### Fixed

- **A library selected through `or` cannot hide a mutation**: the pristine
  proof followed only an unconditional alias (`local S = string`,
  `local E = _G`) and its exact index chains, so `local E = _G or {}`
  followed by a write through `E`, or a store rooted at
  `(_G or {}).math`, could replace a library member while a later library
  call still folded against the sandbox's stock table. A value that may name a
  library table or the environment through `and`/`or`, a Luau
  if-expression, a truncation, a type assertion or an index of such a
  selection is now refused in every binding, escape and store position, and a
  store through it disables library folding. The selection is a refusal fact
  only, never a fold path, so a conditional alias is still not resolved as a
  call target; a global-free closure beside the selection still evaluates.

- **The call-stack limit is a catchable `stack overflow`**: the sandbox used
  to raise a fatal budget error at its 180-frame call-depth limit, so
  `pcall` and `xpcall` could not catch it and a program that overflowed deep
  inside a protected loader aborted the whole run. Lua and Luau raise a
  catchable runtime error there; the sandbox now raises `stack overflow`,
  settled with the reference `short_src:line:` prefix, and the unwinding
  restores the depth budget so a later call still runs. An uncaught overflow
  keeps the budget report status, and every run that reaches the limit records
  a simulated note so compile-time folding never relies on the sandbox limit.
  A recursive `coroutine.resume` chain stops with the reference
  `C stack overflow` instead of aborting, so its caller can fall back. Runtime
  tests cover `pcall`, `xpcall`, the restored depth, a fiber body that overflows
  and a recursive resume chain.

- **A large Luau type alias was skipped in quadratic time**: a `type Name =`
  body is consumed token by token, and the skip asked a line lookup that walks
  from the start of the file for every token, so a schema with tens of
  thousands of fields took seconds to parse. The skip now scans only the bytes
  between two consecutive tokens and asks whether that gap contains a newline,
  which is the only line fact it needs, so the whole alias is consumed in one
  linear pass. A parser test parses a 20,000-field alias within a generous
  bound and keeps the assignment and return that follow it.
- **The table-alias fact scan grew superlinearly with the function count**:
  freezing a local table tested every function body in the module for every
  candidate, even though an accepted table is never captured and only the
  function that declares it can name it. The stability check now walks that
  body alone. A generated module of 8,000 small functions took 60 s to
  analyze before the change. An analysis test keeps the scan linear within a
  generous bound.

- **A long returned string could panic the `run` report**: the report caps a
  returned string at 4096 bytes with a byte slice, which panics when the offset
  falls inside a multi-byte character. The cap now walks back to the nearest
  character boundary, so `BAKA run` reports a long UTF-8 value instead of
  aborting. An engine test covers the boundary.
- **`io.write` was unsupported and stdout had no byte identity**: the sandbox
  captured only `print` lines, so `io.write`, `io.stdout:write`, the
  `print`/`io.write` interleaving and the reference argument errors could not be
  executed or compared. The runtime now captures exact stdout bytes (bounded by
  a fatal 16 MiB output budget), keeps `io.stdout` as a stable `userdata` with
  `write`, `flush` and `close`, converts numbers with the reference `%.14g`
  rule without invoking `__tostring`, preserves a partial write before a bad
  argument, and derives the display lines from the captured stream.
  Differential verification compares the bytes and includes them in the outcome
  key; runtime and engine tests cover interleaving, the numeric text, the
  method-name error wording and the closed-file error.

- **A caught error message lost the reference's source position**: a string
  raised with `error`, `assert` or a failing operation reached `pcall`,
  `xpcall`, `coroutine.resume`, `coroutine.wrap` and `load` without the
  reference's `short_src:line: ` prefix. The sandbox now computes the chunk
  identity with `luaO_chunkid` for both dialects (a `@file` name loses its
  marker and keeps its tail, a `=literal` keeps its text, plain source becomes
  `[string "..."]`, truncated at 59 bytes for Lua and 255 for Luau) and
  prefixes only a string error object, exactly like `lua_error`: nil, false, a
  PUC Lua number and a table keep their identity. `error` and `assert` follow
  their level rules across C frames, so `pcall(error, "x")` is unprefixed
  while level two names the frame above `pcall`; Luau converts a positive-level
  number to text and words `assert`'s bad message as an invalid argument. A
  runtime operation is positioned at its failing line, a library argument error
  at its Lua caller, and `load` and `loadstring` report their own chunk name
  and line for syntax and lowering failures. `coroutine.wrap` rethrows the
  already positioned object without prefixing it twice. `debug.getinfo` and
  `debug.info` now resolve a function's own chunk and source map, report the
  raw source next to the printable `short_src`, and use the definition line for
  a function value and the current line for a frame; a level past the top
  reports nil in Lua and no values in Luau, and a negative Luau level is
  rejected. Differential verification pins root-chunk lines to zero because a
  rewrite may move a statement, while a loaded chunk keeps its real line.

- **A hexadecimal subnormal literal was flushed to zero**: the lexer scaled the
  significand by `2^exp` with `f64::powi`, which is already zero for
  `exp <= -1075`, so `0x2p-1075` printed `0.0` and
  `0x2p-1075 == 0x1p-1074` became false where the reference says true. The
  lexer and the Lua `tonumber` now convert a hexadecimal float exactly as Lua
  5.4's `lua_strx2number` does: at most 30 significant digits are accumulated,
  every further digit and the fraction fold into the binary exponent, and the
  value is scaled once. That is not always the correctly rounded value — the
  reference's own conversion is not — but it matches the oracle, so a 34-digit
  literal is `2^132` even though the perfect conversion would add another bit.
  Luau is a separate grammar whose source rejects a hexadecimal float; its
  `tonumber` keeps the reference's correctly rounded conversion, checked
  against Luau 0.749 on random literals.
- **A NaN and an infinity printed and padded differently from the reference**:
  the sandbox spelled every NaN `-nan`/`nan`, while the C library behind `%f`,
  `%e`, `%g` and `tostring` prints the indefinite NaN `0/0` produces as
  `-nan(ind)`, a signaling NaN as `nan(snan)`, and every other quiet NaN as
  `nan`; `%E` and `%G` uppercase the whole token. `%010f`, `%010g` and
  `%010e` also zero-padded infinity and NaN (`0000000inf`), where C ignores
  the zero flag for a non-finite conversion and pads with spaces. The sandbox
  now reproduces the host library's spelling and padding for both dialects,
  including Luau's `string.format`, and a test covers the Windows spellings,
  the C99 spelling and the padding.
- **`math.log(x, 2)` was folded one ulp away from the reference**: Windows Lua
  defines `LUA_USE_C89`, so its base-2 logarithm is `log(x)/log(2)` rather
  than the C `log2`; the sandbox used `log2`, which made
  `math.log(10, 2) == math.log(10) / math.log(2)` fold to false while the
  reference prints true, and shifted `string.format("%a")` by one in the last
  place. The sandbox now reproduces the platform's expression, including the
  `log2` shortcut the reference keeps on other platforms.
- **A Luau `_ENV` name became the Lua environment**: a chunk detected as Luau
  that declared `_ENV` or wrote a global of that spelling was converted to Lua
  with the load-bearing name, so an ordinary local turned into the environment
  binding — a later `print` resolved through the table and raised — and a bare
  store silently rebound the chunk environment. Worse, a Luau `_ENV = t` store
  was refused at lowering. A Lua target now renames the Luau binding and
  addresses a Luau global of that name through the environment upvalue
  (`_ENV._ENV`), while a Lua source keeps its spelling.
- **Luau number text was read with Lua's grammar**: a Luau `tonumber` refused
  `"nan"`, `"inf"` and `"infinity"`, which the reference reads through the C
  `strtod`, returned nil for `"10.5"` or `"0x10"` with an explicit base ten,
  and accumulated bases other than ten into a Lua integer, so
  `tonumber("-10", 2)` was `-2` where the reference yields the double
  `1.8446744073709552e19`; a numeric first argument was refused instead of
  being stringified. Runtime and folder now share a Luau parser for the C
  numeral grammar and a wrapping digit accumulator that accepts the `0x`
  prefix for base sixteen and produces a double, while the Lua path keeps its
  own grammar and its wrapping integer result.
- **A Luau library table was writable**: `string.byte = 1`, `rawset(string, …)`
  and `setmetatable(string, …)` succeeded, `table.freeze` accepted a frozen
  table, `table.clone` of one stayed frozen, and `table.isfrozen` reported
  false, while the reference freezes every library table and the shared string
  metatable. A Luau run now freezes them, raises on a second freeze, returns a
  writable clone, refuses every write through a frozen table, and reports
  `table has a protected metatable` from `freeze` and `clone`. `_G` stays
  writable, because Roblox documents it as a shared table and the same runtime
  serves both environments.
- **Luau argument checks used Lua wording and the wrong order**: `type`,
  `getmetatable`, `assert` and `typeof` accepted a missing argument,
  `tonumber` reported `bad` instead of `invalid` and read the base range as an
  absent value, `select` accepted a missing index and worded an out-of-range
  index as `bad`, `rawlen` appended the observed type, `setfenv` omitted it,
  `rawset` checked the key before a frozen table and ignored missing key or
  value slots, `setmetatable` checked the frozen table before an invalid second
  argument, and the fixed-width buffer accessors named `b_readu8` and turned an
  absent offset into an explicit nil. Each check now reports the reference
  text, with the buffer function named by its library entry (`readu8`).
- **`tonumber` folded with Rust's numeral grammar**: the folder accepted
  `"nan"` and `"inf"`, which are Rust spellings and not Lua numerals, and a
  hexadecimal float such as `"0x1p4"` was round-tripped through an integer
  check and folded as the integer 16, so the constant printed `16` where the
  reference prints `16.0` and `math.type` observed the wrong type. Text that is
  not a numeral now folds to `nil` instead of staying a call, and numerals are
  read with the sandbox parser shared with the runtime, which is itself checked
  against the reference. That parser no longer accepts whitespace between a
  sign and the digits: the reference reads `"+ 5"` as nil and `"  +5"` as 5.
- **`math.fmod` folded every call as a float**: an integer call printed `2.0`
  instead of the reference's `2` and `math.type` disagreed, while
  `math.fmod(1, 0)` folded a value where the reference raises. The folder now
  keeps the integer overload for two integer operands, refuses an integer zero
  divisor, keeps the `-1` overflow special case, and refuses a NaN result.
- **A NaN fold broke the printer fixed point**: `math.sqrt(-1)`, `x ^ 0.5` of a
  negative base and `math.fmod` with a float zero divisor were folded to a NaN
  literal, which the printer can only spell `(0/0)`; that re-parses as a
  division, so an otherwise correct chunk failed verification. Every fold that
  can produce NaN now keeps the original call, which the sandbox evaluates.
- **A Lua 5.4 local attribute was read as Luau syntax**: `local a <const> =
  1.0` made the whole chunk Luau, so it ran and printed with Luau's
  single-number model (`1`) where the reference prints `1.0`. Attribute syntax
  is Lua 5.4 only, so `<const>` and `<close>` now select the Lua dialect; a
  `<close>` local is still refused honestly because `__close` is not modelled.
- **A repeated assignment target kept the wrong value in Lua**: the sandbox
  stored every assignment target left to right, so `x, y, x = 3, 4, 5` left
  `x = 5` where the reference Lua compiler stores targets right to left and
  leaves `x = 3`. The same order was observable through `__newindex`, and a
  pure chunk folded to the wrong constant while verification matched the
  sandbox against itself. The store order now follows the reference compiler
  per dialect: Lua writes targets right to left, Luau keeps its left-to-right
  order. Constant propagation drops a binding written twice in one statement,
  because the surviving value depends on that order.
- **A bare declaration stored once still resolves as an API alias**: the risk
  inventory only followed `local run = os.execute`, so a script that split the
  declaration from the store — `local run` then `run = os.execute` — hid the
  shell call and scored zero. A store that follows the declaration in the same
  block, with no intervening statement that reads or writes the binding and no
  goto or label in the function, now resolves the same way; a store after a
  read, a conditional or repeated store, a second store and a captured binding
  keep the alias unknown.
- **Luau `debug.info` reports a C function's source as `[C]`**: the
  runtime returned Lua 5.4's `=[C]` spelling, so a script that probes the
  environment through `debug.info(fn, "s")` observed the wrong byte and the
  wrong length and took its anti-tamper path. The Luau accessor now returns
  `[C]`; the Lua `debug.getinfo` table keeps `=[C]` for `source` and
  `[C]` for `short_src`. A runtime test asserts both spellings.
- **A per-lap `local` in a recovered cycle no longer changes behaviour**: the
  MIR keeps one cell per declaration, but printed Lua creates a fresh binding
  every time a `local` statement runs. Emitting the repeated arm inside the
  loop made the header, the repeating effects and the exit observe only the
  first binding. The declaration is now hoisted before the loop and both
  copies are rewritten into assignments, so one cell is shared exactly as in
  the MIR. A captured local, a `_ENV` binding and a declaration in a nested
  block keep the dispatcher, because their binding cannot be widened safely.
- **Negative literal dispatcher states are read without constant
  propagation**: the parser keeps `-1` as a unary node, so the isolated
  dispatcher pass could not read a negative exit test, a negative initial
  state or a negative branch key and kept the loop. The literal reader now
  folds the negation exactly as the constant evaluator does, so
  `while state ~= -1 do` is a normal counted cycle.
- **A double brace inside an interpolated string is rejected**: Luau refuses
  `{{` and asks for `\{`; the lexer parsed the remainder as a table
  constructor and rewrote a chunk the reference does not accept. The parser now
  reports the reference wording and a test covers the escaped and nested-table
  forms.
- **A large payload decoder is no longer starved of sandbox steps**: the
  automatic differential budget was a fixed five million steps, so a 500 KB
  encoded chunk exhausted it on both sides of every profile and a correct
  reconstruction stayed `unverified` with a `budget` verdict. The automatic
  budget now grants 512 steps per source byte above the five-million floor and
  below the existing 500-million ceiling, and the per-run wall-clock limit is
  derived from it at 8,000 steps per millisecond. An explicit `max_steps` or
  `verify_case_ms` still pins the requested value, the speculative
  whole-program and closed-region probes keep the fixed default, and the
  automatic budget is used by verification, `run` and the dynamic loader
  probe alike.

## [0.17.0] - 2026-12-09

This release turns the dispatch shapes that survived 0.16.0 into straight-line
code: arms that run their own loop, states stored as an offset from an
invariant runtime base, two-variable control-flag loops, and conditional
updates whose paths fork, nest or return from the enclosing function. It also
adds a native Rune desktop window, an Android package, numeric-for dispatch
lifting, in-place closure inlining, one-click sharing and issue reporting, and
optional reconstruction of the code a loader builds at runtime with a
configurable Roblox place and game identity.

### Added

- **A runtime loader can be followed past the first chunk**: the dynamic probe
  already reported the text a script passed to `load` or `loadstring`. A
  loaded-code depth now reconstructs every captured chunk as its own program
  under the same rewrite and verification rules, and a chunk that is itself a
  loader is probed again, so a loader chain is followed one stage per level.
  Each reconstruction travels with its chunk as a full engine report with its
  own status and diagnostics; it is evidence and is never injected into the
  parent output. Depth is capped at four stages and sixteen reconstructed
  chunks per request, a truncated chunk is reported but not reconstructed, and
  a nested run that fails internally leaves the captured text in place with a
  `recovery_error`.
- **The probe and differential verification can use a game identity**:
  `game.PlaceId` and `game.GameId` were hardcoded to zero in the simulated
  DataModel. A request can now set both, so a loader that branches on its
  hosting place or universe reaches the code it would build in that game. The
  API, CLI, desktop window and browser workspace expose the values; compile-time
  rewrite proofs keep the anonymous identity, because a folded constant must
  not depend on the caller's environment.
- **A dispatcher arm may run its own loop**: an arm that contains a `repeat`,
  `while` or `for` with a `break` or `continue` used to keep the whole
  dispatcher, because any loop-control statement in an arm was treated as an
  escape. A control statement inside a loop nested in the arm binds to that
  loop before and after the rewrite, so only a `break` or `continue` outside
  every nested loop refuses the arm. A `goto` or a label anywhere in the arm
  still keeps the dispatcher, because a label can sit outside the nested loop
  and the jump can leave the recovered region.
- **A dispatcher may hide its state behind an invariant base**: a loop such as
  `local base = c[22] - 65371; local state = 24 + base; while state ~= 26 + base
  do ... end` stores every branch key as an offset from a value computed at run
  time, so no constant pass can see the keys. When the base is a single local
  that is neither written inside the loop nor captured, every use of the state
  is a comparison with `base + k` (or `k + base`, `base - k`) or a
  whole-variable store of such an expression, and the state is neither captured
  nor read after the loop, the loop is rebased to absolute states and recovered
  normally. Any other use keeps the loop exactly as written.
- **A dispatcher may keep its state beside a control flag**: a loop such as
  `while alive do` whose arms advance a separate state local and clear
  `alive` on exit used to keep the whole loop. A trailing `alive = false` is
  now the arm's exit, the effects before it stay in place, and the flag
  disappears with the loop when it is read only by the condition. A flag read
  by an arm, captured by a closure, cleared before another store, or stored
  anywhere but as the trailing falsy statement of its block keeps the
  dispatcher.
- **A same-state conditional update no longer keeps its dispatcher**: a
  trailing `if` whose every path stores the same literal next state, and whose
  branches still do work, is reduced to the conditional effect it performs, and
  the trace continues with that state. A branch that held only its store is
  dropped and an `else`-only branch keeps its work behind the negated
  condition, so `if flag then out = "a" else out = "b" end; pc = 2`
  linearises. When both branches hold only the store the arm is kept, because
  the condition may call a function or raise. A fork with a cyclic path or
  diverging exit states still keeps the loop.
- **A forked conditional update no longer keeps its dispatcher**: a trailing
  `if` whose two paths store different next states is followed on both sides.
  The branch is emitted once, each side keeps the arms it visits, and the first
  state the second path also reaches becomes the merge that continues after the
  branch. Both paths may instead leave the loop when they leave at the same
  state; a different exit state, a cyclic path or a trailing guard keeps the
  loop. A trailing `state = cond and A or B` with a truthy literal `A` is
  recovered as the same fork, with the condition evaluated once in the branch
  header.
- **A fork path may reach a second fork**: the inner choice is traced on both
  sides and emitted as a nested branch where the outer path met it, its shared
  state continues the outer trace, and both sides may instead leave the loop at
  the same state. A nested fork whose sides leave at different states keeps the
  dispatcher.
- **A fork side may return from the enclosing function**: a trailing `if` whose
  one side stores the next state and whose other side returns used to keep the
  whole dispatcher. The return now stays on its side of the branch, after that
  side's effects and with every state read replaced by the visit's literal, and
  the trace continues from the state the other side stores. A returning side
  that writes the state, jumps out of the recovered region, contains another
  return, or is met while tracing a fork path keeps the loop.
- **A fork branch may take its next state from an effect helper**: a branch
  that stores `state = helper(state)` used to keep the whole dispatcher, even
  though the helper's literal mapping and effects were already understood. The
  call now stays inside the branch it belongs to, after that branch's effects
  and before the target arm, with the visit's literal as its state argument, so
  a fork whose sides run different helper work linearises in place. A helper
  whose extra argument reads the state keeps the loop, exactly as a plain
  update does, and a helper that returns the other target's state keeps it
  too.
- **A guarded early return inside a dispatcher arm no longer keeps the loop**:
  a `return` that leaves the enclosing function before the arm's state store
  runs at the same trace position after the loop is removed, so the trace
  emits it verbatim and replaces any read of the state inside it with the
  literal the visit carried. A `break`, `goto`, `continue` or label in the
  same position still keeps the dispatcher, because it would bind to a loop
  that no longer exists.
- **A closed region keeps a captured standard function**: a live local whose only
  definition is a global read is replayed as that same read instead of ending the
  fold, because no statement a checked region accepts can assign a global. A
  prefix such as `local t = type` that a loader later captures no longer blocks
  the decoder after it, so the region folds and reports the same globals.
- **Android front end**: the workspace now ships as an Android package built
  from the same `baka-desktop` crate and the same HTML/CSS/JS bundle, hosted by
  the system Android WebView. The activity is edge-to-edge, the two editor panes
  stack on a phone, exports are written to `Downloads/BAKA` through a native
  bridge, and the in-app updater is refused in favour of installing a newer APK.
  The standard build is one universal APK; the AI build enables the embedded
  naming model on the CPU and is split per ABI. The generated project is tracked,
  release signing reads repository secrets, and a new workflow builds both
  variants and launches the standard APK in an emulator.
- **A numeric-`for` dispatch loop is lifted**: an interpreter written as
  `for pc = 1, #code, 4 do ... end` states its bound and advance in the loop
  header. With a literal start, limit and step the lift reconstructs the
  comparison (`<=` for a positive step, `>=` for a negative one) and the
  implicit advance, emits the selected arms with every loop-variable read
  replaced by that iteration's literal, and drops the counter store because the
  for variable is not visible after the loop. A non-integral, non-finite or
  overflowing bound, a zero step, a captured variable or an arm that writes the
  variable refuses and leaves the loop untouched.
- **A closure invoked in place is inlined**: `(function() return 62005 end)()`
  becomes `62005` even in a module whose library writes disable whole-call
  evaluation. The rule moves the single returned expression to the call site
  without executing anything: the closure must have no parameter and no vararg
  and a body of exactly one return, a capturing closure reads the same bindings
  there, evaluation order is unchanged and the number of values is preserved.
  This exposes dispatcher guards whose literal lives in a wrapper closure.
- **A literal table stream is decoded during a VM lift**: an interpreter whose
  instruction stream is a constructor in the loop's own block
  (`local code = {2, 1, 0}; local op = code[pc]`) now lifts when the table is
  provably fixed: one constructor with literal keys and values and no repeated
  key, no rebinding or field write anywhere, every reference an index base or a
  `#` operand, and a dense array for a `#code` bound. Reads at literal keys fold
  to the stored value or nil, so the selected arms are copied verbatim; a
  written, aliased, sparse or repeated-key stream stays a loop.
- **One-click sharing and issue reports**: the workspace can upload the visible
  input or the reconstructed output to `pastefy.app` as an unlisted paste and
  shows the link, and a Report action opens the repository's
  obfuscation issue form already filled with the BAKA version, detected
  language, report status, diagnostic codes and engine notes. The input and
  output can be attached as unlisted paste links, with the upload and its
  privacy stated in the dialog. Neither action runs during reconstruction: text
  leaves the machine only when the user presses Upload or Create on GitHub. The
  desktop window opens the link through Rune's `open_url`, which admits only
  `http`, `https` and `mailto` and hands the URL to `ShellExecuteW`; the Android
  package uses a browser intent, and a plain browser workspace keeps the link
  copyable when a popup is blocked.
- **The Baka Sans brand and a logarithmic step-budget slider**: the title bar
  now renders the real Baka Sans colour logo (extracted from the font's
  `U+E000` glyph into `logo.svg`) and sets the wordmark in the bundled
  typeface; the same mark is the page icon. The sandbox step limit is a slider
  from 1,000 to the 500,000,000-step engine cap. Travel is logarithmic, so the
  low end stays precise and the high end reaches the cap, shown as unbounded.
  The track and thumb glow hotter toward the cap. The range control updates the
  label while the thumb moves and still persists the chosen budget across a
  reload.

### Changed

- **The Windows desktop window is native Rune**: `BAKA.exe` and `BAKA ui` now
  draw the workspace with Rune on the GPU instead of embedding the HTML bundle
  in WebView2. The engine runs in process on worker threads, so the desktop path
  has no loopback server, local HTTP hop or browser engine, and no WebView2
  runtime is required. The window keeps the input and output panes with a draggable,
  persisted splitter, the seven-tab result strip with count badges, the verdict
  and telemetry strip, syntax-highlighted code and diff views, and the settings,
  share, report and capability dialogs. Android keeps the Tauri shell and the
  HTML workspace in the system WebView.

### Fixed

- **A nested fork on an outer else path no longer keeps its dispatcher**: when
  the inner choice recombined at a state the outer then path also visited, that
  merge was recorded as an arm the nested path had already emitted even though
  the trace stopped before it. The main trace then saw the state twice and
  refused the whole loop. The merge now stays with the main trace, which emits
  its arm once after the outer branch, and the mirrored nested-fork case
  linearises like the then-path case.
- **A preserved effect-helper call refuses a state-reading extra argument**: when
  a dispatcher update is kept as `state = helper(state, ...)`, every extra
  argument was emitted verbatim while the loop that carried the state was
  removed. An argument that read the state therefore observed whatever value
  the recovered code happened to hold there instead of the visit's state, which
  could change the program even though the helper's literal mapping was followed.
  Such an argument now keeps the dispatcher, exactly as the cell path already
  refused an argument that read the state cell.
- **A resolved redundant guard around a return stays printable**: resolving an
  inner `if state == <known> then return ... end` inside an arm that continues
  after it spliced the return to the arm's top level, leaving a statement after
  a return. The body now stays in its own `do` block, so the printed program
  parses even with dead-code elimination disabled, and the statement after the
  return stays unreachable exactly as it was in the source.
- **A resolved guard's update no longer escapes its local scope**: a resolved
  guard body that declares a local and ends in a state update was wrapped in
  `do ... end`, but splitting the update off the arm lifted its expression out
  of that block, leaving the declared local out of scope in the emitted call.
  The consumed expression now keeps the dispatcher when it reads a local the
  wrapper declares; a surviving target is appended back inside the wrapper,
  and an update that reads nothing declared there is still lifted.
- **The and-or state fork reads the tree Lua actually builds**: `state = cond
  and A or B` parses as `(cond and A) or B` because `and` binds tighter than
  `or`, but the fork reader looked for `cond and (A or B)`. The documented
  recovery therefore never fired. It now matches the left-parenthesised tree
  and still requires `A` to be a truthy literal, so both targets are placed and
  the condition runs once in the branch header; a falsy middle value keeps the
  dispatcher.
- **Native desktop follow-ups**: the issue form reported that nothing was
  attached when an upload had failed; it now names the failed file and reason,
  keeps Create disabled while uploads are in flight, refuses a second
  submission and reports a worker that could not start. Result and Renamer
  highlights are computed once per result instead of re-tokenizing the whole
  document on every frame, and the report form borrows its text instead of
  cloning the full input and output. A window that cannot start now returns its
  error to the CLI instead of exiting inside `App::run`, and the hint no longer
  names WebView2 or the removed `serve` command.
- **Workspace UI defects**: long reconstructed lines scroll horizontally
  instead of being clipped, a new run clears the previous run's diagnostics,
  the Settings gear stays reachable below a 440-pixel viewport, maximize
  switches the `<use>` reference of its icon, and the Verification tab no
  longer renders the same findings twice. The source editor, output tabs,
  dialogs, diff rows and the step slider now expose names and state to
  assistive technology, every output panel is focusable for keyboard
  scrolling, muted labels and line numbers meet AA contrast, and the hidden
  native select is no longer a second, invisible tab stop.
- **A Luau if-expression with a chained `elseif` parses now**: the branch tail
  is parsed recursively instead of rejecting the second `elseif`, so the chain
  becomes nested if-expressions and every branch keeps lazy evaluation.
- **A suffix no longer crosses a statement boundary**: an index, field, method
  or call suffix applies only to a name, a parenthesised expression or a chain
  built from one. A function literal followed by `(x)[1] = 2` starts a new
  assignment instead of calling the closure and failing at `=`. A type
  assertion remains valid on any expression.
- **A printed statement that begins with `(` is separated by `;`**: a newline
  is not a statement boundary, so `f()` followed by `(function() ... end)()`
  reparsed as one call and silently changed the program. The printer now ends
  the preceding statement with a semicolon before a statement whose first
  token is `(`, and a parse/lower/print round trip reproduces the same text.

## [0.16.0] - 2026-12-07

This release turns many of the dispatch loops that survived reconstruction into
straight-line code: literal bytecode dispatch, handler tables, repeat loops,
guarded exits and binary-search range dispatch over a scalar or a table cell are
lifted by proofs over the program's own literals and comparisons.


### Added

- **A guarded dispatch loop can exit by returning**: a `while true` body that
  states its bound as a one-test choice between the dispatch and the exit
  (`if pc <= #code then <dispatch> else return end`, or the mirrored
  `if pc < #code then return else <dispatch> end`) is lifted like a
  condition-first loop. The same applies to a leading guard that returns
  instead of breaking. A `return` exit leaves the enclosing function, so the
  lift re-emits it after the copied arms when the counter leaves its range; a
  `break` exit is the loop's own and the copied arms fall through. The exit arm
  must be exactly one `break` or `return`; a statement before the jump refuses
  the lift because the original never runs it there. A loop whose exit arm (or
  one of its arms) returns always leaves the function, so the statements after
  it are unreachable and are dropped: a `return` has to be the last statement
  of its block. The loop comparison may also bound a decreasing counter below
  (`state > 0`), so a state machine that counts down is lifted in the same
  proof.
- **Literal bytecode dispatch loops are lifted**: a `while` whose counter,
  bound and opcode stream are literal is specialised into the arms it actually
  executes. The opcode read is evaluated for every iteration, the selected arm
  is copied with its counter and opcode reads replaced by that iteration's
  literals, and the counter is left at the value the original loop would
  produce. The instruction set is never named: the pass reads the program's own
  comparisons, and a runtime-dependent read or an unmodelled jump leaves the
  loop untouched. The executed count is capped at 512 instructions and 4096
  emitted statements.
- **A guarded dispatch loop is lifted**: `while true do if pc > #code then
  break end ... end` runs the same bound test before every iteration as
  `while pc <= #code do ... end`, and the lift treats it as that loop. The
  guard must be the first statement of the body, leave the loop only by
  `break`, and negate to a direct counter comparison; a read before the guard,
  a guard that returns, or a compound exit test stays a loop. The guarded form
  composes with both counter shapes.
- **A program counter kept in a table cell is lifted**: `local st = {1}` with
  `while st[1] <= #code` and `local pc = st[1]` in the body is the same proof
  as a local counter. The table must be a single-definition literal constructor
  in the same block, may never escape, every index through it must name a
  literal key, and every store to the cell in the module must be one of the
  terminal advances the lift reproduces. The emitted arms leave the cell at the
  value the original loop would produce, so a later read still sees the exact
  counter. Both counter forms work for Lua integers and for an integral Luau
  number, which is the same double in that dialect.
- **Unsafe literal environments are refused by the loop lift**: a function with
  a goto or label, a module that indexes `_G` or `_ENV` (including through a
  computed key), and a module that names `load`, `loadstring`, `loadfile`,
  `dofile`, `require`, `package`, `getmetatable` or `debug` stay a loop.
  The textual counter store and the library tables are only trusted when the
  execution order and the environment are provable from the source.
- **Handler-table dispatch loops are lifted**: `local handler = ops[<key>]`,
  an optional `if not handler then error(...) end` guard and
  `pc = handler(pc)` become one copied arm per opcode when `ops` is a proven
  literal handler table. The table must have exactly one constructor (or an
  empty constructor followed by consecutive literal-key closure stores) and
  must be referenced nowhere else in the module beyond that construction and
  the one dynamic read, so nothing can replace a handler behind the loop. Each
  handler must be a plain single-return closure of the loop's function whose
  body does not create a closure, write the counter, opcode, stream or a
  global; its return expression is evaluated with the loop's literal counter
  and becomes the next counter value. The handler body is copied with its
  locals re-homed, the guard is dropped because every executed key is proven
  present, and the loop becomes straight-line code. A repeated constructor key
  is refused because Lua leaves the final field implementation-defined, and a
  handler that returns a local is followed to the single declaration that
  writes it so its advance still folds. A captured single-write literal stream
  is now accepted by the lift, so a handler table and its handlers can close
  over the instruction bytes.
- **A `repeat` dispatch loop is lifted**: a VM whose fetch follows the body
  (`repeat ... until pc > #code`) is the same proof as a `while` loop with the
  comparison negated, so the exit test is flipped and the initial counter must
  be proven inside the continuation range; a counter that already fails it makes
  the original run one body execution that a condition-first trace would drop,
  so that loop stays. A module whose only loop is a `repeat` is analysed at all
  now: the scan that decides whether the pass has work to do accepted only
  `while`, so the recogniser never saw such a chunk and the repeat lift was
  unreachable outside a chunk that also held a `while`.
- **A cell dispatcher may be keyed by a binary-search tree**: a compiled switch
  is often lowered to an ordered search over the state (`if s <= 4 then ... else
  ... end`) instead of one `==` test per arm. Every condition of the tree must
  be a pure comparison of the state cell, or of its snapshot local, with a
  literal, so the leaf the tree reaches is the leaf the interpreter would. A
  range leaf can be entered with any state in its interval, so its next state is
  resolved against the state the visit carries instead of a static branch key,
  and only the selected leaf is emitted. A test whose state or bound is not an
  integer stays a loop.
- **A dispatcher leaf may return instead of storing a state**: a trailing
  `return` in an arm is the arm's own exit, so it is emitted, the trace stops
  after it and the loop disappears. Both the scalar and the cell reader share
  the no-jumps-out-of-the-region check, which now exempts exactly the last
  statement of an arm; a `return` nested inside a branch of the arm still
  refuses, because it would leave the recovered region from a place the trace
  does not model.
- **A scalar state may be keyed by a range tree too**: the arm selector is no
  longer limited to a table cell. A `while true` whose body is one binary-search
  tree over a local state (`if state <= 4 then ... else ... end`) is traced the
  same way the cell reader traces its tree: the leaf is chosen per visit and its
  next state is resolved against the state the visit carries. A statement before
  the tree runs once per iteration and is emitted once per visited state, and a
  leaf may end in a store, a break or a return.
- **A dispatcher seed is read from its own position in a declaration**: a state
  declared next to unrelated locals (`local marker, state, name = "m", 3, "n"`)
  is a candidate now, because Lua assigns each value to one target in order and
  the literal in the state's slot is proof of its value. A target fed by a call,
  a table or another variable is skipped rather than assumed.
- **A state update may share its statement with other targets**: `pc, x = next,
  value` is one Lua multiple assignment, so the trace consumes the state target
  and emits the remaining assignment at the same position, inside the `do ...
  end` block it was written in. A read of the state in that remainder is
  replaced with the visit's value, which is what the original evaluated. A
  discarded extra value would skip a call, a second state target makes the
  final value ambiguous, and a state value that reads anything but the state
  (or its snapshot) would be resolved after the surviving assignment; so does a
  surviving target that writes the cell snapshot, whose declaration is dropped
  with the loop. All of those keep the loop.

### Fixed

- **Verification compared buffers and math userdata by name only**: a buffer
  rendered as the bare word `buffer` and a `Vector3`, `CFrame`, `UDim2` or
  `NumberRange` as its type name, so a rewrite that changed their contents
  still matched. Buffers now render their length and an FNV-1a hash of every
  byte, and deterministic userdata kinds render their components; identity
  handles (Instance, signal, connection, opaque bag, upvalue address) stay
  coarse because they cannot be equal across two runs. A long string preview
  stops on a character boundary and hashes the whole content, so a same-length
  tail difference is visible and a multi-byte string can no longer panic the
  verifier.
- **A surplus assignment value is no longer dropped**: `pc = 1, note()` still
  evaluates the call even though its result is discarded, and
  `local y = 2, nil + 1` still raises. Constant evaluation used to truncate the
  value list to the target count, which skipped a call or an error the original
  performed; it now removes a surplus value only when it can neither take effect
  nor raise. A state update with an extra value therefore stays a loop instead
  of losing the call.
- **`math.floor` and `math.ceil` above 2^53 stayed floats**: the sandbox pushed
  an integer only up to 2^53, while Lua converts every integral result in
  `[-2^63, 2^63)` to an integer. The oracle now agrees with `math.type`,
  `tostring` and integer arithmetic above 2^53, so a correct fold is no longer
  rejected as a mismatch and a float rewrite is no longer accepted. `math.modf`
  shares the same conversion.
- **Closed regions read back a fresh metatable**: `getmetatable(t)` on a table
  the region built with a proven literal metatable is now a deterministic read,
  so `print(getmetatable(t).__index.y)` folds to the prototype value instead of
  ending the region. A library table, a table built outside the region, and a
  metatable that stays shared with another live local still refuse: rebuilding
  two bindings would duplicate an identity the suffix can observe with `==`.

## [0.15.2] - 2026-12-06

This patch makes the reference interpreter's time, seed and format-scanning
behaviour the only behaviour the sandbox models.

### Fixed

- **Luau `string.format` scanner**: a Luau-dialect format now follows the
  reference's C-library pass instead of Lua 5.4's strict per-conversion
  validator. Any of the five flags is accepted for every conversion and an
  unused one is ignored (`%+u`, `%#c`, `%+s`, `%#d`), `%s` becomes a C
  string as soon as the form carries a modifier (so an embedded zero truncates
  it and `%05s` zero-pads it), a string of 100 bytes or more is appended
  whole when no precision is given, width and precision are limited to two
  digits, and zero padding is dropped under a precision for the integer
  conversions. A missing argument still wins over an invalid conversion,
  `%q` still ignores modifiers, and a bare `%*` remains the tostring
  conversion.
- **Runtime time and seed fidelity**: `os.time` now validates and
  normalizes its date table for each dialect. Lua reads
  `year`, `month`, `day`, `hour`, `min` and `sec` in that order, requires
  the first three, reports `field 'X' is not an integer` for a non-integral
  value and `field 'X' is out-of-bound` outside a C int, and writes the
  normalized fields back through `__newindex` (reading each field through
  `__index`). Luau reads `sec` through `year`, treats a non-number as absent,
  truncates with a C `int` cast, and returns `nil` when its own `os_timegm`
  refuses the date, including every day before the epoch. `os.date` zero-pads
  `%U` and `%W` to two digits. `math.randomseed` returns both seed halves in
  Lua and rejects a value without an exact integer representation, while the
  Luau form takes one integer and returns nothing.

## [0.15.1] - 2026-12-06

This patch makes a library argument diagnostic speak the dialect that raised it
and matches the reference shapes around `math.random`.

### Fixed

- **Luau library argument diagnostics**: a Luau-dialect argument error now
  uses the reference wording. A type check reports
  `invalid argument #N to '<short>' (X expected, got Y)` for a value and
  `missing argument #N to '<short>' (X expected)` for a slot that was never
  filled; a plain range or option error stays `invalid` even then, as in the
  reference. `string.format`, `tonumber`, `tostring` and `pcall` produce
  the bare `missing argument #N` the reference omits a check from. The function is
  named without its library prefix (`sub`, not `string.sub`) and a method's
  receiver is counted, so `("x"):sub({})` reports #2. The remaining
  dialect-specific details match too: `string.format` reports
  `invalid option '%y' to 'format'` and truncates the message when the
  conversion byte is missing, `%q` accepts modifiers, `os.date` omits the
  offending specifier, `utf8.char` caps at U+10FFFF and still accepts
  surrogates, `string.char` reports `invalid value`, `utf8.codepoint`
  reports `out of range`, `math.random(5, 1)` numbers the interval error #2,
  `ipairs`/`pairs` validate their table up front, and `setmetatable`
  requires its second argument. A user error raised through `error` or
  `assert` that quotes the same text is never renamed.
- **Missing-argument checks shared by both dialects**: `tonumber()` and
  `tostring()` with no argument now raise the reference argument error instead
  of returning nil or a host message, `setmetatable({})` raises instead of
  silently clearing the metatable, and `coroutine.resume`, `coroutine.status`
  and Luau `coroutine.finally` report a numbered `thread expected` argument
  error. A two-argument `math.random` interval error keeps Lua's #1 and uses
  Luau's #2, `math.random(0)` returns a full-width integer under Lua and is
  an empty interval under Luau, and a third argument raises
  `wrong number of arguments` in both dialects.

## [0.15.0] - 2026-12-06

This release deepens dispatcher recovery and makes diagnostics and edge
behaviour match the reference interpreters.

### Added

- **Field-installed handler tables**: a dispatch table of single-use closures
  installed into a literal-key field of a fresh local table
  (`local env = {}; env.handlers = {...}; while state ~= 0 do
  env.handlers[state]() end`) is now linearised in place. The install must be
  an unconditional statement of the same function body, the root must be an
  empty constructor with a single write, the install and the dispatch must be
  its only two mentions, and no jump may skip the install. Everything else is
  preserved.
- **Verification time budget**: `EngineOptions` and the API gain
  `verify_case_ms` (100 to 60000, default 4000) so a heavy script can be given
  more wall-clock time per differential profile, and the CLI adds
  `--verify-case-ms`. The workspace Limits group exposes the same field and
  persists it like the other options.

### Fixed

- **Library argument errors name the call site**: a Lua-dialect diagnostic now
  reports the local or field name at a direct call site, the module-qualified
  name (`string.find`) when a function is reached indirectly through `pcall`,
  and the method name with the receiver excluded from the argument number, so
  `("x"):sub({})` reports argument #1 and a bad receiver becomes
  `calling 'sub' on bad self`. An argument that was never passed reads
  `got no value` instead of `got nil`, while an explicit `nil` keeps its own
  text, and `string.gsub` now validates its replacement type (including the
  `got boolean` suffix) even when the pattern never matches. A user error
  raised through `error` or `assert` that quotes the same diagnostic keeps
  its own text instead of being renamed.
- **Reference pattern and comparison edge semantics**: a `gsub` replacement
  `%1` on a pattern with no captures substitutes the whole match, an order
  error collapses equal type names and reads a table's `__name`, so two
  instances of a named class report `two Point values`, `math.max` and
  `math.min` compare with the language's own `<` (including `__lt` and mixed
  operands), and Luau yields the empty `gmatch`/`gsub` match that ends a
  non-empty one while Lua skips it. A 216-case differential probe against Lua
  5.4.5 and Luau 0.749 matches on every case after these fixes.

## [0.14.1] - 2026-12-06

This patch makes traversal and table results faithful to the reference.
Clearing a field while `pairs` or Luau generalized iteration visits it now
leaves the dead slot the reference keeps, so a decoder that drains a work queue
as it walks it no longer aborts with `invalid key to 'next'`. A call whose
reference implementation ignores trailing arguments now applies exactly its
fixed operation. A returned or live table that carries a literal metatable is
replayed with an explicit `setmetatable` instead of refusing the fold, and a
prototype reached through a proxy leaves the flow model with its last proxy.

### Added

- **Replayed metatables**: a table value whose metatable is built from literals
  is now rebuilt as `setmetatable(<constructor>, <constructor>)` instead of
  refusing the fold, so whole-program and closed-region evaluation recover a
  table that carries a literal `__index` prototype or a `__name`. A shared,
  cyclic, weak (`__mode`) or non-literal metatable still refuses: the replay
  would duplicate an observable identity, promise collection the sandbox does
  not model, or run a function the region proof never saw. Closed-region
  evaluation accepts `setmetatable(fresh_table, fresh_literal_metatable)` as a
  deterministic statement and keeps the metatable on the replayed local; a
  metatable local qualifies only when it has one constructor definition, one
  read in the whole module and no capture.

### Fixed

- **Metatable-aware verification**: a tabled result was compared only by the
  presence of a metatable, so an output whose literal `__index` prototype held
  a different value still matched. The verifier now walks the metatable's own
  array and hash cells and renders its identity, so a changed prototype field is
  a mismatch. A cycle stays a cycle marker, and a function-valued field remains
  coarse because two closures cannot be compared across runs.
- **Clearing a key during traversal**: dropping a field with `t[k] = nil` while
  `pairs` or Luau generalized iteration was visiting it made the next `next`
  call raise `invalid key to 'next'`, aborting decoders that drain a work
  queue as they walk it (the Luraph VM does exactly this). A cleared field now
  leaves the dead slot the reference keeps until a rehash, so the traversal
  continues from the key it just returned; a key that never existed still
  raises, and a cleared array slot keeps its position. The length operator now
  counts trailing cleared slots as one border instead of a hole, so `#t` stays
  deterministic after a drain and no longer records a simulation note.
- **Ignored trailing arguments**: a mutating or reading call whose reference
  implementation ignores everything after its fixed arguments now applies
  exactly that operation. `table.remove(t, 1, 2)`, `rawset(t, k, v, x)`,
  `setmetatable(t, mt, x)`, `table.sort(t, nil)`, `rawget(t, k, x)` and
  `rawlen(t, x)` kept a stale table model or refused the read, so the verifier
  rejected the output. `table.remove(t)` on an empty array clears key 0 in
  Lua and leaves it in Luau, matching each dialect.
- **Prototype reachable through its proxy**: a prototype local installed by
  `setmetatable(t, { __index = proto })` stayed tracked even after `t` itself
  was passed, returned, captured or stored. Code holding `t` can call
  `getmetatable(t)` and mutate `proto` through the metatable, which the forward
  walk never sees, so a later read of `proto.x` folded the old value. A prototype
  now leaves the model with the last proxy that could still reach it, and a
  prototype that was itself a proxy propagates the escape.

## [0.14.0] - 2026-12-06

This release makes the table-flow model recursive and identity-aware. A
constructor held in a cell is tracked as a nested table at any literal-key
path, so a write or a mutating statement on `t.a` updates the nested model and
a later read folds the value it produced. Every way the model could hand a
nested table to code outside its view — a value read, a call argument, a
computed key, a type assertion, `table.unpack`, `table.move`, an argument a
member retains — now invalidates exactly the cells it can expose instead of
leaving a stale fold behind. The parser also accepts a parenthesized type
assertion as an index base, a form the reference Luau reads as valid.

### Added

- **Nested flow writes**: a store at a nested literal-key path whose
  intermediate cells are modelled constructors (`t.a[1] = 5`) updates the
  nested table, so reads after it fold the stored value. A computed key, a
  loop write or a write the model cannot place drops the reachable binding
  instead of keeping a stale cell.
- **Nested mutating statements**: `table.insert`, `table.remove`,
  `table.sort`, `table.move` and `rawset` apply to a nested path such as
  `t.a`, shifting or reordering only the nested cells.
- **Prototype containment**: a binding used as an `__index` prototype keeps
  only literal cells, so a nested table reached through a prototype is never
  folded or written through. A prototype local reached through a proxy drops
  that owner instead of handing out a second reference.

### Fixed

- **Retained table arguments**: `select`, `table.pack` and `table.create`
  were classified as read-only, although they return or store the table
  itself. A write through that returned alias could leave the tracked table
  stale, so these members now escape the whole binding.
- **Elements exposed by `table.unpack`**: unpacking a table that holds a
  nested table exposes the inner table by identity. The first-level cells are
  now made unknown, so a later mutation through the exposed table cannot be
  folded over.
- **Computed-key reads**: a read such as `u = t[k]` with a key the model
  cannot name can select any first-level cell and hand a nested table out by
  identity. Every nested cell at that level becomes unknown, so a later write
  through the alias is never folded over; a computed method receiver
  `t[k]:m()` follows the same rule.
- **`table.move` source through a prototype**: `table.move(t, from, to,
  target)` reads its source through `__index`, but the model only copied raw
  cells. A source range the raw table lacks now drops a table with a prototype
  instead of copying nil over the destination.
- **Luau type assertion as an index base**: `(t.a :: any)[1] = 9` and
  `(t.a :: any).b = 1` are valid Luau, but the parser rejected them because
  the parenthesized assertion was not an assignment target. The target must be
  a name, field or index, and its base may now be an assertion. A parenthesized
  value (`(x) = 1`) and a bare asserted value (`t.a :: any = 1`) are rejected,
  matching both reference implementations.
- **Type-asserted receivers**: a Luau `t.a :: any` receiver names the same
  table, but the flow walk treated the wrapper as an unknown value. A `rawset`,
  a store path, a `setmetatable` install and an in-place mutation now apply to
  the nested table instead of leaving a stale cell.
- **`table.move` of a nested table**: the moved table is one object at the
  source and the destination, but the tree model keeps one state per cell, so a
  write through either name left the other stale. A move that copies a nested
  table now drops the binding.

## [0.13.0] - 2026-12-06

This release makes the table model recursive and the handler table complete.
A constructor may hold another constructor, so a nested literal path, its dense
array length and a table filled through a nested construction store fold while
the binding never escapes. A dispatch table may be keyed by any literal,
including the integer keys of its positional entries, and a plain
`ops[1](vm)` call expands like a method dispatch without binding a receiver.
The sandbox now follows the dialect's own constructor field order, so PUC Lua's
buffered list fields and Luau's source order both verify. The Luau differential
suite runs in CI for the first time; its first finding, an exact
shortest-decimal tie in `tostring` and `print`, is fixed.

### Added

- **Nested literal table folding**: an immutable constructor may now hold
  another constructor, so a nested literal path such as `vm.code[1]` and the
  length of a dense nested array fold when every key is literal and the binding
  never escapes. A write or a read that hands a nested table out taints the
  first-level cell it can reach, so its siblings keep folding, while passing or
  returning the binding by value still disables the whole root. A table declared
  empty and filled immediately (`local vm = {}; vm.code = { ... }`) is folded
  like an inline literal: a straight-line prefix of literal-key stores of
  literal-only values merges into the constructor, including a nested path such
  as `vm.code = {}; vm.code[1] = ...` when every intermediate cell is itself a
  constructor written in place. A computed key, a call value, a path through a
  missing or non-table cell or an intervening statement stops the merge.
- **Numeric and positional handler keys**: a dispatch table may now key its
  handlers by any literal, not only a name. Positional constructor entries take
  the consecutive integer keys Lua assigns them, so
  `{ function(vm) ... end, function(vm) ... end }` is a dispatch vector, and
  `ops[1] = function(vm) ... end` stores directly after an empty declaration
  are collected. A plain `ops[1](vm)` call is expanded like a method dispatch,
  except that every parameter is bound from the explicit argument list and the
  table is not passed as the first argument. A computed key still refuses the
  table, and a plain call at a direct return site is copied verbatim because
  the self-based return-arity proof does not describe it.

### Fixed

- **A plain handler call cancels the self proof**: a call such as
  `vm.step(other, state)` passes an arbitrary first argument, so the handler
  can run against another table. The call used to be ignored while a different
  `vm:step(state)` site proved the handler's self, after which the rewritten
  body picked `vm.advance` even though it ran with `other`; such a call now
  cancels the proof and the body stays verbatim.
- **Trailing multi-return handler field**: a dispatch table whose final
  positional entry is a call or a vararg is refused, because the expansion can
  overwrite explicit handler keys after the modelled list position.
- **Constructor field order follows the dialect**: the sandbox stored a list
  field and a colliding keyed field in source order, which matches Luau but not
  PUC Lua. PUC Lua buffers list fields and flushes a batch of up to 50 just
  before the field that follows, so `{ 10, [1] = 20 }` is 10 in Lua and 20 in
  Luau. The runtime now reproduces each dialect's assignment order, and a keyed
  `nil` field removes the key instead of being ignored, so verification no
  longer accepts a rewrite the reference interpreter disproves.
- **Dialect-dependent table fields stay unfolded**: the immutable table model
  and the construction-prefix merge refused to distinguish a keyed field that
  repeats a positional key. `{ 10, [1] = 20 }` and
  `local t = { 1, 2 }; t[1] = 9` folded the wrong value for one of the two
  dialects; such a constructor is no longer modelled or merged, and a store of
  `nil` is not merged because a constructor field holding nil is dropped while
  the store clears the key.
- **Luau shortest-number ties**: `tostring` and `print` rounded an exact
  halfway decimal away from zero, so
  `vector.magnitude(vector.create(4, -1, -7))` printed
  `8.124038696289063` where Luau prints `8.124038696289062`. The shortest
  digits now come from Ryu, which breaks the tie toward the even decimal like
  Luau's Schubfach port, and the Luau differential suite covers the case.

## [0.12.1] - 2026-12-05

This patch pins the addresses the fetcher validated, applies the request's step
budget to every evaluation probe, keeps a copied handler's block well formed,
and adds a mixed Lua/Luau randomized family.

### Added

- **Mixed-dialect randomized coverage**: a generated family now combines
  Lua-only labels and `goto` with Luau type annotations, compound assignment,
  `continue`, if-expressions and interpolated strings in one chunk. Every case
  is closed, folded as one unit and verified against the sandbox result.

### Fixed

- **Return in the middle of a block**: a handler copied verbatim at a return
  site already ends in a top-level `return` on some paths, and the splice
  appended another bare `return`. Separately, simplifying a folded
  `do return end` unwrapped the block even when statements followed it, which
  moved the return ahead of them. Both shapes are unreachable code and invalid
  Lua, because a return must be the last statement of its block. Dead-code
  removal hid them in the default pipeline, but a library caller that disables
  DCE received source that could not be parsed. The closing return is now
  emitted only for a fall-through body, an exiting block is unwrapped only when
  it ends its enclosing block, and a regression test reparses the output with
  DCE off.

- **Step budget across every probe**: the closed-program evaluation and each
  closed-region probe now run under the request's `max_steps` instead of a
  fixed two-million limit. Raising the budget lets a heavier closed interpreter
  or region fold, and the verification profiles check the result under the same
  allowance. `--max-steps` is accepted on every command that runs the engine,
  not only `run`.

### Security

- **Pinned fetch connections**: the fetch client validated the resolved
  addresses and then let the HTTP library resolve the host again, which left a
  DNS-rebinding window between the check and the dial. The validated addresses
  are now pinned for the connection, and every redirect hop is validated and
  pinned the same way. A unit test reaches a non-resolving host through its
  pinned address to prove the second lookup no longer happens.

## [0.12.0] - 2026-12-05

This release copies closures created inside dispatch handlers, distributes
every handler return at a direct return site even when the arity is unknown,
and widens compile-time decoding: protected calls, fresh library tables with
inline constructor arguments, deterministic text conversion, reusable stored
factories and exact table reconstruction.

### Added

- **Nested closures in dispatch handlers**: a handler body that creates a
  closure is now copied. The closure's own frame is cloned into the call site,
  so its parameters and locals are fresh, a reference to a handler local
  follows the copied local, and an enclosing binding is kept only when the call
  site can name the same variable. A closure that captures the receiver
  refuses the handler, because the copy would let the caller observe the table
  through a value the self scan cannot follow.
- **Return sites with a non-uniform arity**: a handler called directly by
  `return vm:step(...)` no longer needs one proven return count. When the
  paths disagree, the body is copied verbatim, so every copied `return`
  returns from the caller exactly as the call did after the handler returned;
  a fall-through returns no values. This reaches a handler whose tail is a
  call to one of the closures it creates, which the uniform-arity analysis
  cannot size.
- **Protected calls of certified decoders**: `pcall(f, args...)` folds to
  `true` followed by every return of `f` when `f` is a certified pure closure
  and the protected call completes. A raising call keeps its `false, message`
  pair in place instead of guessing error text. `xpcall` folds the same way
  when its message handler is an inert closure, variable or literal, because a
  successful call never runs it. Replacing the global `pcall` or `xpcall`
  disables compile-time call evaluation exactly like replacing `setmetatable`
  or `load`; the prefix evaluator already executed a callback passed to
  `pcall`, so the pristine rule closes that path too.
- **Fresh library tables**: `table.pack`, Luau `table.create` and
  `string.split` are executed at compile time when every argument is a
  primitive literal, and their result is rebuilt as a constructor. Such a
  member allocates a new table, so a primitive argument cannot make it share
  identity and the constructor recreates exactly what the original call would;
  a table argument keeps the call because the result embeds it by identity.
- **Inline literal iterator subjects**: an order-independent `pairs` fold or
  table build may iterate a literal constructor written directly at the loop
  (`for k, v in pairs({ a = 1, b = 2 }) do`). The constructor is evaluated once
  by the loop header and cannot escape or receive a metatable, so the existing
  order-independence proof applies unchanged. Only a constructor whose fields
  are literals or nested literal constructors is accepted, because the
  neutralising purity probe clears the whole iterator expression and an
  embedded call such as `math.random()` would otherwise be hidden and baked
  into the output.
- **Constructor arguments for fresh library tables**: a pristine
  `table.pack`, `table.create` or `string.split` call may now receive a literal
  table constructor written at the call site. The fold removes the call and
  with it the only reference to that table, so rebuilding its contents as a
  nested constructor cannot alias caller state; a named table argument still
  keeps the call, and a table the result stores twice is refused because one
  shared object cannot become two. The fold cache key now includes the
  argument's provenance, so a detached-constructor result is never reused for
  a named table with the same contents. The table pass no longer materialises
  a named table into a library member that retains it, so `table.pack(shared)`
  keeps the caller's object even when the call itself stays.
- **Nested literal table arguments**: a certified decoder or loaded chunk may
  now receive a table constructor whose values are themselves constructors.
  Every nested constructor is materialised as its own fresh table per
  evaluation, so it cannot share identity with caller state; a `nil` list value
  or a duplicate key still refuses the constructor.
- **Deterministic text conversion in decoders**: a certified closure may now
  call `tostring` and `string.format`. Every compile-time run uses the strict
  text rule, so a default object rendering aborts instead of producing an
  address, and a result whose run recorded a simulated value (pointer text from
  `%p`, a host-spelled NaN) is refused. Primitive conversions, including a
  formatted hex decoder, now fold; an object rendering keeps the call.

### Fixed

- **Object renderings never reach a fold**: compile-time evaluation of a
  certified closure or a loaded chunk now runs with the strict text rule, so a
  default table, function or buffer rendering aborts the sandbox instead of
  producing an address. A closure that reaches `string.format` through a local
  alias bypassed the name-based banned-call list, and `#string.format("%s", {})`
  could fold the length of an identity-dependent address.
- **Stored closures with table results**: a stored factory closure that builds
  a fresh table is now replayed. The sandbox calls the closure twice with the
  same arguments; when no table is reachable from both results, every table in
  the first result was created by that call, so a constructor preserves its
  identity. A table shared between the calls (a captured or factory-created
  constant, also nested inside a fresh wrapper) keeps the original call. A
  literal table argument is materialised again for the probe call, exactly as
  a second evaluation of the call site would, so a closure that returns its
  argument table is rebuilt as a fresh constructor.
- **Reusable closures are re-proved deterministic**: the body of a returned
  closure is a separate function, so the factory's purity scan never saw it.
  Every function of the closure's subtree is now checked for banned calls
  (`os.time`, `print`, `math.random`, ...), unknown globals, global and library
  writes, and table-mutating library calls (`table.insert`, `table.sort`,
  ...). A closure that keeps state through `table.insert` could otherwise bake
  the order in which the original calls ran. A call through a resolved
  constant library path (`string.char`) stays allowed; only an unresolved
  dynamic member (`string[op]`) refuses.
- **Returned fresh table arguments**: a pure call that returns the literal
  table it was handed, or a table containing it, is now replayed from the
  table's final contents. The argument is an inline constructor with no other
  name at the call site, and a proven callee cannot retain it (global writes,
  captured-table writes and escaping closures are refused), so the rebuilt
  table has the same observable value. A captured table keeps its identity
  guard: rebuilding one would duplicate an object the caller can still read.
- **Table results through a helper capture**: a pure call that builds a table
  by calling a captured helper is now materialised. The helper's own captured
  tables are part of the candidate's capture list and stay in the identity
  guard, so a result that aliases one is still refused; the blanket
  helper-capture refusal was unnecessary.
- **Literal table arguments the constructor cannot reproduce**: a nil list
  field (`{1, nil, 3}`) sizes the constructor's array part, so `#` observes the
  hole, but the key/value model used for compile-time calls stored only keys 1
  and 3. A duplicate key (`{"a", [1] = "b"}` or `{[1] = "a", [1.0] = "b"}`)
  leaves the final value to an assignment order the manual does not specify.
  Both shapes are now refused, so the decoder keeps its call and the original
  constructor still runs.
- **Table results preserve holes and sparse keys**: a table returned by a pure
  decoder is now rebuilt slot by slot, including nil list fields, so
  `{1, nil, 3}` keeps its border of 3 instead of being refused. A positive
  integer key past the array part is rebuilt as an explicit `[k] = v` field,
  which keeps the same array/hash split and the same `#` while making `t[k]`
  readable. A table whose hash contains a key inside the array part is still
  refused, because a constructor cannot express it without a duplicate field.

## [0.11.0] - 2026-12-05

This release recovers dispatchers that advance through a closure doing real
work, and closes four ways a dispatcher trace could accept a state sequence the
original loop never takes.

### Added

- **Effectful transition helpers**: a dispatcher, scalar or table-cell, whose
  next state comes from a closure that does real work is now recovered. The
  helper must map its first parameter to a literal state through a flat
  comparison chain, but it may write captured locals, call functions and
  contain nested control flow on the way. The recovered sequence keeps the call
  with the literal state as its first argument and passes every other argument
  through unchanged, so each effect still runs in the iteration position the
  original update ran in and only the loop is removed. A helper that captures
  the dispatcher state, returns a computed state or returns conditionally still
  keeps the loop.

### Fixed

- **Default arm before a trailing guard**: a dispatcher whose body ends with a
  guard such as `if state == 0 then break end` runs its default arm before the
  guard. An entry state with no matching branch no longer recovers as an empty
  block.
- **Repeat default arm on the first iteration**: an `until` condition is tested
  after the body, so an already satisfied condition no longer skips the default
  arm; only a loop without a default arm may end the first iteration at the
  head.
- **Initial cell store after a jump**: pending literal cell stores are cleared
  by `goto`, labels, `break` and `continue`, exactly like scalar states, so a
  store the original never executes cannot seed a table-cell trace.
- **Cell store on a non-fresh table**: a literal store seeds a cell trace only
  when the table came from a literal constructor that was never reassigned,
  captured or handed to another call. A table from `setmetatable` or any other
  call can be intercepted by `__newindex`, so its syntactic value is not the
  raw cell value.
- **Default arm update and shared update**: when the `else` arm stores a state
  and a shared update follows the branch chain, both now run in order instead
  of the shared update being skipped.

## [0.10.0] - 2026-12-05

This release turns more of a flattened program's data into readable source: a
pure decoder may return a table, a recovered dispatcher arm may read the state
it was reached with, and a copied handler may loop with `continue` or jump with
a local `goto`.

### Added

- **Table results from pure decoders**: a certified pure closure or immediate
  factory call whose result is a fully literal table is rebuilt as a table
  constructor, so a decoder that returns a lookup table now folds through the
  reads that follow it. The table must be fresh: a table that is an argument or
  a captured table, is shared between two returned values, carries a metatable,
  or contains a hole or a cycle is left in place. A stored factory result stays
  primitive-only, because the closure outlives the factory call and a table it
  returns may be the same object on every call.
- **Handlers that read the dispatcher state**: a branch or default arm of a
  recovered scalar dispatcher may now read the state as a value or a table key.
  The trace replaces each read with the literal state it reached the arm with,
  and a default arm's trailing update (`else state = state + 1 end`) is
  evaluated against that state instead of refusing the loop. A state written
  elsewhere or captured by a closure still refuses, and a read after the loop
  keeps the value the trace ended with through an explicit store.
- **Handlers that use `continue`**: a handler whose body loops with a
  `continue` is now copied to its dispatch site. A `continue` binds to a loop
  inside the handler body, so it cannot skip the tail return and the
  return-arity proof stays exact.
- **Handlers with a local goto loop**: a handler whose body has exactly one
  return as its last root statement may now use `goto` and labels. Every jump
  target then lies inside the body, so it cannot bypass the return, and each
  copied label is renamed with a module-fresh name so it can neither collide
  with a caller label nor be entered from the caller. A handler with several
  returns and a jump still keeps its dispatch call.

## [0.9.0] - 2026-12-05

This release extends whole-program and closed-region evaluation to
order-independent table construction and resolves handler fields installed from
local functions.

### Added

- **Order-independent table construction**: a `pairs`, `next` or Luau
  generalized-iteration loop that writes one distinct key of a fresh local
  table from a value that depends only on the current entry is now sanctioned
  for whole-program evaluation, so a decoder that first builds a lookup or
  inverse map from a literal seed table folds even though its iteration order is
  unspecified. The inverse-map form `out[v] = k` requires the seed values to be
  distinct literals and the seed table to stay unmodified, and the filled table
  may only be indexed or appear directly in the final main-chunk return value
  list, never handed out as another bare value. Closed-region
  evaluation admits the same construction loops before a host boundary, so an
  impure chunk recovers a lookup or inverse map as well.
- **Handlers installed from a local function**: a handler field whose value
  names a local variable is resolved when that variable has exactly one write
  and the write is a closure literal. Both the constructor form
  (`local vm = { step = step }`) and the assignment form
  (`vm.step = step`, including `local function step(self, ...)`) are
  recognised; a parameter, a variable with another write or a non-closure value
  keeps the field unknown, because it is not proven to hold one closure.

## [0.8.0] - 2026-12-05

This release deepens dispatch-table reconstruction: a handler table filled by
consecutive function stores and a table captured by a dispatch-only closure are
now expanded, a vararg handler is copied for a fixed extra argument list, and
the explicit `vm.step(vm, ...)` spelling resolves like `vm:step(...)`. Every
handler round now rebuilds the upvalue lists, so a copied handler no longer
pins a dead table as captured, and a straight-line handler is copied without
the once-only loop wrapper.

### Added

- **Vararg handler summary expansion**: a dispatch handler declared with
  `...` is now copied to its call site when the call supplies a fixed number of
  arguments after the handler's named parameters. Every extra argument is
  evaluated once in order into its own temporary, and `...` is replaced with
  those temporaries under Lua's expansion rule: a trailing `...` expands to all
  of them and any other occurrence keeps the first value or nil. This covers
  `local a, b = ...`, `select("#", ...)`, table constructors and forwarding a
  vararg to another handler of the same table. A call site whose trailing
  argument expands to a variable number of values keeps the dispatch call,
  because the copied body cannot name that count; a handler that returns `...`
  also keeps a `return vm:step(...)` site, because its arity is not uniform. A
  vararg handler without a named first parameter is never copied: the receiver
  arrives through `...`, where the self-safety scan cannot follow it.
- **Explicit-self handler calls**: a dispatch call written as
  `vm.step(vm, state)` is now resolved exactly like `vm:step(state)`. The call
  must read a literal handler field and pass the same stable table as its first
  argument; the field read is proven to be the handler and the table is not used
  as a value, so the removed read cannot raise or change. A different first
  argument keeps the call, because the handler would run against another self.

- **Assignment-built handler tables**: a dispatch table declared as
  `local vm = {}` and filled by consecutive `vm.step = function(self, ...)`
  stores (including `function vm:step()` sugar) is now a handler table. The
  stores must directly follow the declaration, so no call site can observe a
  partially built table, and a goto or label in the same function can jump over
  them, so such a function is refused. A later overwrite, a computed-key write
  or any other write to a handler name drops the whole table. The expansion
  itself is unchanged: the handler body is copied with self, arguments and
  returns preserved.

- **Captured handler tables**: a dispatch table referenced from a closure is
  now expanded when the module uses no environment or debug introspection and
  never indexes `_G` or `_ENV` (a `_G.debug`, `_ENV.debug`, `_G.getfenv` or
  `_G.setfenv` alias can rebind an upvalue without a visible write). A
  closure that only dispatches handlers keeps the table immutable, and its
  body is scanned like every other reachable function. A handler upvalue may
  also be a parameter or root-block local of an enclosing function that the
  call-site closure does not capture itself, which is the usual shape when the
  interpreter closure only drives the loop while its handlers touch the rest
  of the chunk's locals. Only
  `debug.setupvalue` or `debug.upvaluejoin` can rebind the upvalue cell
  without a visible write, and any `debug`, `getfenv`, `setfenv` or `_G`
  reference already marks the module environment-tampered, so that case keeps
  the conservative refusal.

- **Handler upvalue refresh**: every handler round rebuilds each function's
  upvalue list from the bindings its rewritten body still names. A copied
  handler can remove the last use of an upvalue; the stale list kept the dead
  dispatch table marked as captured, so dead-code elimination could not remove
  it. The rebuilt list keeps first-reference order, which `debug.getupvalue`
  exposes, and only a binding owned by an ancestor function counts as an
  upvalue, so a reference left behind by a moved handler body cannot mark a
  live local captured.

- **Wrapper-free handler copy**: a handler whose body has exactly one return
  and that return is the last root statement is copied without the once-only
  `repeat ... until true` wrapper and result flag. Every other body keeps the
  wrapper, because a return inside a nested loop or branch has to leave the
  dispatch loop exactly where the original function ended; a handler body with
  a nested dispatch site assigns its results to fresh temporaries before the
  copied body, so the wrapper stays complete.

Randomized families now build fifteen shapes: vararg steps with fixed extra
arguments, forwarding through a nested handler and returning a vararg list, an
explicit-self chain called from the dispatch loop, assignment-built tables,
captured tables and handlers with their own loops.

## [0.7.0] - 2026-12-04

This release expands dispatch-table reconstruction: a safe handler body is
copied to its call site together with the upvalues it shares with the
interpreter, handler-to-handler chains and uniform return sites are followed, a
handler with its own loops keeps the original early-return order, and a default
dispatcher arm that stores the next state is traced.
Release integrity now reads GitHub's per-asset SHA-256 digest, the workspace
shows the sandbox failure position, and `pairs` matches the reference
`__pairs` lookup.

### Added

- **VM handler summary expansion**: a method call such as `vm:step(state)`
  whose method is a closure field of a provably stable literal dispatch table is
  now replaced by the handler's body, with `self` bound through a named local,
  every argument evaluated once in order into fresh temporaries, missing
  parameters bound to nil and every return adjusted to the call site. The table
  must be a single-definition local or an anonymous
  `setmetatable({...}, {}):method()` receiver, no handler field may be read,
  replaced or written through a computed key, and no handler may change a
  handler field or let `self` escape. Calls to other handlers of the same
  table are allowed when those handlers are themselves proven not to leak
  `self`, and a copied body is expanded again so a handler-to-handler chain is
  followed; a depth bound and the global site budget stop a mutual pair and
  leave the call that reaches the bound as written. A `return vm:step(...)`
  site is expanded when every path through the handler returns the same number
  of values, inferred across handler-to-handler calls; a handler whose arity is
  ambiguous keeps the call. A parenthesized `return (vm:step())` is expanded
  to exactly one value, and a handler chain that has not reached its arity
  fixed point within the table's own bound keeps the call. A handler body may
  contain loops: every `return` writes an internal result flag, and a check
  after each copied loop leaves the enclosing loops, so an early return from a
  nested loop ends the body exactly where the original function ended. Nested
  closures, varargs, `goto`, `debug`/`getfenv`/`setfenv`/`load`, dynamic
  self indexes, handler-field reads, unsafe `error` levels, shadowed globals,
  a free global under a lexical `_ENV` and an upvalue that is not visible at
  the call site make a handler non-inlinable or refuse the table. This
  exposes a dispatch loop's steps without decoding the instruction set and is
  reported as `handler_sites` plus the `handler_summary` pass.

- **Handler upvalues**: a handler body may read or write an upvalue when the
  same binding is visible at the call site, so handlers that close over an
  instruction table, a constants array, registers or a step counter are copied
  into the dispatch loop with those names intact instead of keeping the table
  call. An `_ENV` upvalue is copied only when the same binding is the
  innermost visible environment, because the printer preserves that spelling.
  A nested closure, `goto`, `continue` or vararg still refuses the handler.

- **Default-arm dispatcher handlers**: a flattened dispatcher whose default
  `else` arm stores the next state (`else s = 3 end`) is now traced as the last
  handler, for scalar and table-cell state. Previous builds only accepted a
  terminating default or a shared update after the branch chain, so such a loop
  survived whenever a host read kept whole-program evaluation from folding the
  chunk. An update that reads the incoming state is refused because the arm can
  be reached from an unknown state.

### Changed

- **Release integrity without sidecar files**: release archives no longer ship
  `.sha256` assets. GitHub publishes a SHA-256 digest for every release asset,
  so the self-updater reads that digest from the release metadata and verifies
  the archive against it. A release with no digest, or a digest that is not
  SHA-256, is refused before a byte is installed, and an update status cached
  by an older build is discarded because it carries no verifiable digest.

- **Update status schema**: the release object reports `assetSha256` (lowercase
  hex) instead of `checksumUrl`; the check JSON and the headless API follow the
  same shape.

### Fixed

- **Runtime tab failure locator**: a sandbox error now shows the 1-based line,
  the byte column and the call stack. The API already serialized
  `error_line`, `error_column` and `traceback` and the CLI printed them, but
  the workspace rendered only the message, so a failure inside a minified
  one-line script had no usable position.

- **`pairs` metafield lookup**: `pairs` now consults `__pairs` on every value
  type, not only tables, and reads the hook the way `luaL_getmetafield` does:
  through ordinary indexing of the metatable itself. A string metatable or a
  metatable whose own `__index` supplies `__pairs` now iterates exactly like
  the reference interpreter.

## [0.6.0] - 2026-12-04

Minor release. Reconstruction now evaluates every closed region between host
dependencies instead of stopping at the first one, folds table prototypes,
moves, inserts, removes, sorts and raw accesses, and models an empty hosted
stdin as an explicit verification approximation. The headless API gained
optional bearer authentication, a request time limit and cooperative job
cancellation; behavioral analysis now counts capabilities hidden in dispatch
tables and groups equal opaque branches.

### Added

- **API authentication**: `BAKA serve --token` (or `BAKA_API_TOKEN`) requires
  `Authorization: Bearer <token>` on every route except `/health`. Tokens are
  compared without an early exit, a wrong or missing token returns
  `401 auth/required` or `auth/invalid` with `WWW-Authenticate: Bearer`, and
  the workspace asks for the token once, keeps it in `sessionStorage` and uses
  polling for job status because `EventSource` cannot send a header.

- **Bounded requests and job cancellation**: synchronous engine requests get a
  600-second default limit (`--timeout-seconds 0` disables it) and return
  `504 server/timeout`. The engine semaphore is owned by the worker until it
  actually stops, and reconstruction checks a cooperative cancellation token at
  stage boundaries. `POST /api/v1/jobs/{id}/cancel` cancels a queued job
  immediately or asks a running one to stop after the current stage; a finished
  job returns `409 job/finished` and never loses its recorded result. The
  workspace's `Stop waiting` action now sends this request instead of only
  closing the event stream.

- **Closed-region evaluation**: the deterministic evaluation pass no longer
  stops at the first opaque statement. A statement that cannot change the global
  environment (a checked pure statement, or a host read stored in a local the
  computation never reads, such as `local host = io.read()`) stays in place and
  the next closed region is executed and replayed. Statements before the region,
  live values out of it and jumps across its boundary are all proven first; a
  region that reads or writes a local from the neutral setup is refused. A
  script shaped as `local host = io.read()` followed by a decoder now folds the
  decoder, its output and the values a final `return` needs.

- **String receiver propagation**: constant propagation now substitutes a
  literal string used as a method or index receiver when no reachable code can
  obtain the shared string metatable. A `for w in string.gmatch(...)` loop that
  is unrolled into per-iteration locals now folds `w:upper()` in every copy, so
  the loop, the append writes and `table.concat` collapse to the decoded text.

- **Literal `load` environments**: a `load("...", name, mode, env)` call now
  folds when the mode permits text and `env` is a fully literal table
  constructor. The chunk runs with exactly those keys (and nil for every other
  name), so `load("return n + 1", "c", "t", { n = 41 })()` becomes `42`.
  An explicit nil environment is also folded when the chunk reads no global;
  the runtime models nil as the chunk's `_ENV`, so a global read raises.
  A chunk that writes a global, assigns `_ENV`, or uses a mode without text is
  still refused, and extra `loadstring` arguments are never honoured.
- **Dead table setup removal**: after flow-sensitive folding replaces the last
  read of a table, dead-code elimination now removes the constructor, its pure
  stores and a modelled `table.move`, `rawset` or `setmetatable` on that
  table, as well as a discarded `setmetatable` on a fresh constructor. A
  metatable with `__gc` or a possible `__newindex`, a nil or NaN store key and
  any unmodelled mutation keep the setup. Purity now also proves that dropping
  an expression cannot hide a runtime error (a nil table key, a division by zero
  or an index into a non-table library member), and a local that is written
  again is never removed because the surviving store would become a global
  write.
- **Missing-key evidence**: at full trace level, a source-level table read that
  produces nil is recorded as a `table_read` event with the key, and a failed
  run records an `error` event carrying the message. A VM that resolves a class
  through a copied environment table now shows which entry was absent directly
  before the index that failed.
- **`Path2DControlPoint`**: the Roblox 2D path control point is modelled with
  its three documented constructors, the `Position`, `LeftTangent` and
  `RightTangent` UDim2 fields and value equality, so a payload that builds a
  path point no longer stops on a missing global.
- **String method folding**: a method call on a local whose only definition is a
  string literal (`local s = "hello"; s:sub(2, 4)`) now folds exactly like
  the equivalent `string.sub(s, 2, 4)` call. Programs that can reach the shared
  string metatable through `getmetatable`, `debug` or `_G` refuse the fold,
  so an overridden method is never assumed to be the library one.
- **Factory closure calls**: `make(args)(payload)` folds when the factory has
  exactly one return of a single closure, both argument lists are literal, and
  the returned closure body passes the same purity proof. A factory that can
  return a library member or a closure that writes a global is refused, and a
  returned closure with local state (a counter) still evaluates exactly once.
  A factory result stored in a local (`local g = make(key); g(payload)`) folds
  through that local when it has a single definition and every call passes
  literal arguments; the closure must also write no captured state and capture
  only immutable values, so repeated calls cannot diverge.
- **Pure one-part globals**: `rawget`, `rawlen` and `select` fold from literal
  arguments and no longer count as an escape for a tracked literal table, so
  `rawget(t, 2)` and `rawlen(t)` fold alongside `#t`. A chunk that replaces one
  of those globals disables the fold.
- **Vararg helper folding**: a pure helper declared with `...` now folds
  when every call argument is a literal, so `select("#", ...)` and
  `table.pack(...).n` decoders evaluate. A call with runtime arguments keeps
  the helper, and whole-program evaluation still refuses main-chunk varargs.
- **Table-field multi-return**: the final positional field of a table
  constructor now expands a multi-return library call, so
  `{ 1, table.unpack({ 5, 6 }) }` and `{ string.byte("abc", 1, 3) }`
  become literal tables.
- **Literal `gmatch` unrolling**: a `for` loop over
  `string.gmatch(literal, literal)` (or the 5.1 `string.gfind` alias on a Lua
  or unknown surface) is emitted once per match, with capture and position
  values bound as literals. `break`/`continue`, `goto`, a captured loop
  variable or an unclosed capture refuses the rewrite; a proven Luau chunk
  keeps `gfind` because the member is absent there. The resulting sequence is
  verified like every other rewrite.
- **Lua 5.1 aliases**: `table.getn`, `table.maxn`, `table.foreach`,
  `table.foreachi`, `string.gfind` and `math.mod` are present in the plain-Lua
  and dialect-neutral surfaces, so a 5.1 script runs even though the parser
  reports one `Lua` dialect for 5.1-5.4. Luau keeps its own surface and has no
  `string.gfind` or `math.mod`.

- **`__index` prototype folding**: a table created by
  `setmetatable(<constructor>, { __index = prototype })` is tracked with its
  constructor cells plus a table-valued prototype, so `t.x` folds from the
  prototype when the raw table lacks the key. A prototype local is read at its
  live contents, a raw store shadows the prototype, storing nil reveals it
  again, and a statement `setmetatable(t, meta)` installs it on an existing
  tracked table. A function `__index`, `__newindex`, any other metamethod, a
  cycle, `debug.setmetatable` or `setmetatable(t, nil)` refuses the fold.
- **`table.move` folding**: a statement `table.move(t, from, to, target)`
  with literal integer bounds now moves the tracked cells, reading from a
  snapshot so an overlapping range matches Lua's temporary-copy semantics. The
  five-argument destination form, a computed bound and a span above 2^20 are
  refused. The move also invalidates the binding inside a loop, exactly like a
  store.
- **`table.insert` and `table.remove` folding**: a statement
  `table.insert(t, [position,] value)` or `table.remove(t [, position])` on a
  dense tracked array with a literal position now shifts the tracked cells in
  place, so the cells around the mutation still fold. An inserted value that is
  not provably literal leaves only its own cell unknown. A hole, an unknown
  array cell, an out-of-range or computed position and a `table.remove` whose
  result is used all refuse the fold.
- **`table.sort` folding**: a statement `table.sort(t)` with the default
  comparator now orders a dense tracked array whose literal cells are all
  numbers or all strings, so later reads fold in sorted order. A custom
  comparator, a mixed or non-orderable array and a NaN drop the binding.
- **`rawget`, `rawlen` and `rawset` on tracked tables**: a call
  `rawget(t, key)` or `rawlen(t)` now folds from the raw cells of a tracked
  table, and a statement `rawset(t, key, value)` updates one literal-keyed
  cell exactly like `t[key] = value`, so a register file built with `rawset`
  and read with `rawget` keeps folding. `rawget` never follows the modelled
  `__index` prototype, a computed key refuses the read or drops the binding,
  and an unknown stored value leaves only its own cell unknown.
- **`rawset` in closed regions**: a `rawset` call on a fresh table the
  region itself declared is now executed with the region, so a register file or
  accumulator built with `rawset` collapses to its resulting contents. A
  receiver that is not a region-declared fresh table is still refused.
- **Dead loader removal**: after every call of a literal `load` or
  `loadstring` function is folded, dead-code elimination now drops the loader
  itself when the global is pristine and every argument is literal. Compiling a
  chunk never runs it, so the removed call had no effect; a reconstructed
  program ends with the folded value instead of a leftover `load(...)`.

- **Hosted stdin verification**: a verification run now models an empty
  standard input for `io.read` and records how many reads it served. A program
  that probes the host can therefore be executed and compared instead of
  stopping as unsupported, while a rewrite that adds or drops a read makes the
  case inconclusive because the two sides relied on different approximations.
  Rewriting still refuses every host read, so no folded constant can depend on
  hosted input.

### Fixed

- **Lua table-library metamethods**: in Lua mode, `ipairs` and `pairs` accept
  any value, honour `__index`/`__pairs` and raise only when the iterator
  actually indexes a non-table, while `table.concat`, `insert`, `remove`,
  `sort`, `move` and `unpack` route their length and integer accesses through
  `__len`, `__index` and `__newindex` exactly like Lua 5.4. A decoder proxy
  table now iterates and concatenates instead of silently yielding nothing, and
  `table.sort`'s default comparator honours `__lt`. Luau mode keeps the raw
  `lua_objlen`/slot semantics that Luau specifies and ignores `__pairs`.
  A missing `math.fmod` operand now raises a catchable argument error instead
  of panicking the worker, and a `gsub` replacement table follows `__index`
  in both dialects.

- **Callback and library-state proofs**: `pcall` and `string.gsub` no longer
  accept `next`, `pairs` or `ipairs` as a proven callback, because a returned
  key or function value would encode an unspecified table order. A library
  mutation now names the table it actually writes: `table.move` checks its
  destination argument, and a method call on a library table
  (`table:insert(x)`) marks the library non-pristine just like
  `table.insert(table, x)`. `table.clear`, `table.foreach` and
  `table.foreachi` are excluded from unconditional call folding as well.
  In a closed region, every mutator must write a fresh table constructor
  declared in that scope, so a parameter or nested base can never mutate a
  shared table.

- **Goto-aware table flow**: a label is now a barrier for flow-sensitive table
  folding. A backward `goto` re-enters with a different table length, and a
  forward `goto` can skip a store entirely, so the straight-line state is not
  the state that code after the label observes. A goto decoder that appends
  with `t[#t + 1]` was folded to `t[1]` on every iteration and printed only
  its last character; it now stays a loop and verifies.

- **Factory capture binding**: a factory whose returned closure reads a constant
  that the factory body itself never reads (`local key = 7; local function
  make() return function() return key end end`) now receives that constant in
  the sandbox. The capture proof covers every closure nested in the candidate
  body, so a synchronous callback or a returned closure can no longer silently
  read nil where the program read a constant.

- **Trailing method multi-return**: a method call in the final array field of a
  table constructor keeps every return, exactly like a direct call. Folding it
  to its first value changed `{ ("abc"):byte(1, 3) }` from three entries to
  one; the field now expands (`97, 98, 99`) before the surrounding constructor
  is folded.

- **Risk inventory through dispatch tables**: a capability stored as a literal
  table value (`{ [1] = os.execute, open = io.open }`) is now counted. A
  Luraph-style VM keeps its host surface in the table it dispatches through, so
  an entry such as `[70] = setfenv` was invisible even though the VM could call
  it later. A path that is only tested (`if os.execute then`) is still not a
  use, and a reassigned alias still does not resolve.

- **Opaque branch aggregation**: equal provable branch verdicts on one physical
  line are grouped into one finding with an occurrence count. A single-line VM
  no longer floods the analysis with dozens of identical findings for the same
  line.

## [0.5.0] - 2026-12-03

Minor release. Recovery gained nested pure-helper evaluation, partial literal and
flow-sensitive table folding and longer payload loops. Runtime diagnostics now
carry the reference index origin, the failure line and column and a traceback,
while the sandbox understands Luau vectors and closure upvalues, records a
bounded environment log and reports loader chunks. The workspace gained a native
file picker, smoothed progress, a settings dialog and a Runtime tab, and the AI
archives prefer a GPU and name code only through an explicit action. The
capability matrix now distinguishes scheduled work from permanent exclusions.

### Added

- **`debug.upvalue*`**: a Lua chunk can read, replace, identify and join a
  closure's upvalues through `debug.getupvalue`, `debug.setupvalue`,
  `debug.upvalueid` and `debug.upvaluejoin`. They operate on the real shared
  cell, so a value written through one closure is visible through every closure
  that captures the variable; a handle compares equal for the same cell and
  works as a table key. The four entry points exist only on the Lua surface,
  matching the smaller Luau `debug` library, and a native function reports no
  upvalues exactly as the reference does.
- **Failure location**: `BAKA run`, the JSON report and `POST /api/v1/run`
  include the source line and byte column of a runtime failure. A minified
  script that puts everything on one line can now be located from the report.
- **Run traceback**: when a sandboxed run fails, `BAKA run`, the JSON report and
  `POST /api/v1/run` now include the Lua call stack (innermost frame first)
  next to the error, instead of only the message.
- **Sandbox step budget on the CLI**: `BAKA run --max-steps N` raises or lowers
  the interpreted-step limit (1,000 to 500,000,000) instead of always using the
  five-million default, so a heavy but terminating script can be observed with
  the runtime log.
- **Workspace file picker**: the editor header and the empty-state panel have an
  Open action (Ctrl+O) that reads a `.lua`, `.luau` or text file through the
  native dialog and fills the input pane. Dropping a file and loading a URL
  already worked; opening one no longer requires an external editor or a copy
  through the clipboard.
- **Luau `vector` value type**: the sandbox now implements `vector.create`, the
  component-wise arithmetic operators (`+`, `-`, `*`, `/`, `//`, unary minus),
  component reads (`x`/`X`, `y`/`Y`, `z`/`Z`) and `magnitude`, `normalize`,
  `cross`, `dot`, `angle`, `floor`, `ceil`, `abs`, `sign`, `clamp`, `max`,
  `min`, `lerp`, `zero` and `one` on a real three-component value with
  single-precision components. `type`/`typeof` report `vector`, `==`,
  `rawequal`, `table.find` and table keys compare components by value, and
  `pcall` observes the reference missing/invalid argument, index, compare,
  length, call and concatenation errors. The library and the value type are
  absent from the Lua surface. A decoder that derives key material from vector
  components now executes with the reference rounding.
- **Nested pure helpers and handler forms**: a proven-pure decoder may call
  another proven-pure helper (recursively, with cycle refusal), so a payload
  split over several closures still folds. Dispatch tables accept handlers
  that `return <next state>`, optionally computed from the state argument.
  State updates are folded by the exact evaluator for bitwise, shift,
  comparison and `and`/`or` expressions, and a default arm that falls through
  to the shared update continues the trace.
- **Partial literal tables**: an immutable constructor with non-literal values
  still folds the keys whose values are literal, keeping only the unknown keys
  intact, and `local u = t` aliases (including chains) are folded as the same
  table. A decoder may also capture such an alias and still be evaluated, and a
  constant alias of a literal binding is propagated.
- **Partial flow-sensitive tables**: a table built by literal-key stores keeps
  its literal cells foldable when another cell holds a runtime value. `#t` and
  `table.concat` still require every cell to be a literal. A fully known map is
  materialised at a read-only library call, so a `string.gsub` substitution
  table built cell by cell folds in place and tracks later literal writes. A
  local alias of the table (including chains) resolves to the same state for
  reads and writes; using any name as a value refuses the group.
- **Longer pure payload loops**: a loop whose body only calls proven pure
  library members may now unroll up to 512 iterations instead of 128, so a
  payload built byte by byte still folds when whole-program evaluation is
  unavailable.
- **Runtime environment log (`run --trace`, `/run` options, workspace Runtime
  tab)**: the sandbox records function calls, global reads and table writes,
  standard-library calls, `print` output, yields and every text chunk the
  program passes to `load`/`loadstring`, each with the source line of the
  operation. A global resolved through a table captured from `getfenv` is named
  as well, so a failure reached through a VM's environment table can be tied to
  the missing global. `BAKA run --trace [summary|full]` prints it; `POST
  /api/v1/run` accepts `options.trace` and `options.trace_cap` and returns the
  log in `trace`. The workspace gained a Runtime tab that lists events, output
  and captured chunks, and can load a captured chunk into the editor for an
  explicit reconstruction. The log is observation-only and bounded (32 chunks,
  64 KiB per chunk, `trace_cap` events).
- **Dynamic loader evidence**: when deterministic rewriting finishes while the
  program still references `load` or `loadstring`, the engine executes the
  original in the sandbox at the end of reconstruction and reports the text
  chunks it builds as `dynamic` in the report. This captures scripts whose
  second stage only exists at runtime without changing the verified output.
  `options.dynamic = false` disables the probe. The workspace shows the chunks
  in the Runtime tab and offers "Use as input".
- **Manual AI naming across providers**: the workspace Renamer tab (AI builds)
  and `POST /api/v1/rename` accept an embedded local model, a local `.gguf`,
  GROQ, OpenRouter or a custom OpenAI-compatible endpoint. `POST
  /api/v1/rename/models` lists a hosted provider's models and picks a fast free
  one when available. Hosted keys stay in the workspace's local storage and are
  sent only to that provider. The response reports the backend and the device
  (`gpu`/`cpu`) that actually ran.
- **GPU preference for the local model**: when both an integrated and a
  dedicated accelerator are present, the local backend prefers the dedicated
  device, then the one with the most free memory, and reports the chosen device
  instead of silently falling back to the CPU. The AI build enables the Vulkan
  backend by default, so the embedded model uses the graphics card when one is
  available and names the CPU only when it must.
- **Workspace progress**: the status bar shows percent complete and a smoothed
  time-remaining estimate driven by real stage boundaries, plus the current
  stage detail.
- **Custom window chrome**: the desktop window is undecorated; dragging,
  minimize, maximize and close go through the loopback `WindowHost` routes, so
  the workspace owns the titlebar. Release builds start without a console
  window, and a fatal startup error uses a native message box.
- **Settings dialog**: a gear opens General, AI (AI builds only) and About tabs,
  closes on an outside click, and stores provider settings locally. The General
  tab exposes the same pipeline controls as the CLI: initial analysis, loop
  unrolling, whole-program folding, indentation and the fixpoint round budget.
- **Workspace parity with the CLI**: the Analysis tab shows every transform
  counter and per-stage timing, the Verification tab renders findings,
  fixed-point checks and per-case sandbox outcomes, and "Verify against input"
  reruns the differential check on the displayed output. The Result pane
  exports the raw JSON report, the Runtime tab exposes the trace level and event
  cap, and the capability dialog lists input formats, engine limits and the
  honesty notes.
- **Engine limits in the workspace**: blank-line preservation, Luau type
  emission, the dynamic loader probe, faithful fallback, compare profiles and
  the sandbox step limit are exposed alongside the existing pipeline options.

### Changed

- The capability matrix gained a `planned` support level beside `supported`,
  `partial`, `detected` and `unsupported`. VM instruction lifting and coroutine
  suspension are now listed as scheduled roadmap work whose input is preserved
  unchanged until it lands, instead of reading like permanent exclusions.
- The runtime log keeps its most recent events when the cap is reached and the
  CLI and workspace show that tail, because a failure is explained by the
  events just before it, not by the first ones after startup.
- A string literal that holds newlines or many escapes is printed as a long
  bracket (`[[...]]`, `[=[...]=]`) when that spelling is shorter and provably
  byte-exact, so a large encoded payload no longer grows by a third on output.
- The `slm-embedded` AI feature now enables `gpu`, so the default AI build is
  GPU-capable. The release workflow builds the AI archives with plain
  `slm-embedded` and no longer passes `gpu` separately.
- Naming is manual in every build: `deobfuscate`, `analyze`, `verify` and `run`
  never invoke a namer, the report's `rename` field is always null, and the CLI
  `--slm-*` options were removed in favour of the explicit rename action.
- The sample button inserts the complete sample at once; the typewriter
  animation could leave a truncated chunk that failed to parse.
- Loading a URL from pasted text now extracts the URL from surrounding
  sentences before fetching.

### Fixed

- A runtime index failure names the expression that was nil, as the reference
  interpreters do: Lua prints `attempt to index a nil value (local 't')` or
  `(field 'x')`, and Luau prints `attempt to index nil with 'x'` for the key
  that was read. Constant folding keeps a read that is the receiver of an index
  or call, so a folded `nil` cannot erase the field name from the message.
- The window-subsystem release binary now keeps an inherited stdout handle (a
  pipe or a redirected file) instead of replacing it with the parent console, so
  `BAKA deobfuscate script.lua --stdout > out.lua`, piped commands and CI
  captures receive the output instead of an empty file.
- A failed `analyze` job (outcome `ok: false`) shows the failure verdict and
  diagnostics instead of reporting "Analysis complete".
- Fetching a URL cannot overwrite the editor after Cancel or close, a job poll
  gives up after five consecutive failures or 30 minutes, and "Stop waiting"
  ends an unanswered wait without pretending the job was cancelled.
- Reconstruction notes and the faithful-fallback banner render even when the
  initial analysis is disabled, stale verification is cleared at the start of a
  run, and manual verification always uses the input that produced the shown
  output.
- The fetch-URL dialog can always be cancelled, resets its input on close, and
  never blocks Cancel on validation.
- Local model loading no longer aborts a rename when stderr is closed, which is
  the normal state in the desktop window and any windowless service.
- Reconstructing immediately after inserting the sample no longer produces a
  spurious parse error.
- Trace events for global reads, standard-library calls, table writes and
  yields now carry the real source line instead of `0`.

## [0.4.1] - 2026-12-02

Patch release. Optional local naming becomes available in the published
archives: two AI builds embed SmolLM2, while the normal and developer builds
still contain no model.

### Added

- **Optional local naming (`baka-rename`, `slm` feature)**: an opt-in step
  between transform and codegen asks a local quantised GGUF model for a
  readable name for each local whose spelling carries no meaning. Suggestions
  become printer hints only; they are sanitised, checked against keywords,
  module globals, builtins and every other visible name, and the output is
  verified exactly like before. The step is off by default in normal and source
  builds, the default build does not contain llama.cpp, and `--slm-device`
  selects `auto` (prefer an accelerator), `cpu` or `gpu`. Enabled with
  `--slm-model <file.gguf>` and the `slm` cargo feature. A missing model file is
  reported as unavailable instead of panicking, and the namer uses the printer's
  own obfuscation rule so the two can never disagree. The exact scope is
  documented in [AI_USAGE.md](AI_USAGE.md).

- **Four release archives, including AI builds**: every GitHub release now
  publishes a normal build, a developer build, a normal build with an embedded
  naming model and a developer build with that model (`-ai` and `-dev-ai`
  archives). The AI archives embed SmolLM2 from six checksummed parts tracked
  under `models/`, enable naming by default, and accept `--no-slm` (CLI) or
  `slm_enabled: false` (API) to skip it. The normal and developer archives keep
  no model and no llama.cpp. Only the normal archive is used by self-update;
  developer and AI builds refuse it and point at the matching archive. The
  release workflow now runs when a GitHub release is published, builds all four
  variants and uploads the archives with one SHA-256 file each.

- **Roblox value types**: `NumberSequence`, `NumberSequenceKeypoint`,
  `ColorSequence`, `ColorSequenceKeypoint`, `Rect`, `Font`,
  `PhysicalProperties`, `TweenInfo`, `DateTime`, `Faces`, `Axes`,
  `Vector3int16`, `Vector2int16`, `Region3`, `Region3int16` and `Ray` are real
  values with documented constructors, fields, equality and `tostring`.
  `Rect:Contains`, `Ray:ClosestPoint`, `Ray:Distance`, the ISO 8601 and
  `os.date`-style `DateTime` conversions, and integer-vector arithmetic execute
  for real. `TweenService:Create` validates its `TweenInfo`, tweens expose
  `PlaybackState` and `TweenInfo`, `Pause`/`Cancel` update that state, and
  `Completed` receives `Enum.PlaybackState.Completed`. Beam, Trail and
  ParticleEmitter sequence properties, TextLabel `FontFace`, ImageLabel
  `SliceCenter` and `BasePart.CustomPhysicalProperties` use the typed values
  instead of opaque numbers or booleans. `DateTime.now()` follows the
  deterministic sandbox clock (2026-01-01 UTC plus simulated task time) and
  local time equals UTC. Playback is deterministic: `Play` applies the goal and
  completes in the same step rather than simulating wall-clock time.
- **Self-update**: `BAKA update` downloads the published portable Windows
  archive, verifies the attached SHA-256, extracts the single `BAKA.exe` member
  and switches the running image, keeping the previous one as `BAKA.exe.old`
  until the new build has parsed its command line. `BAKA update --check` and
  `--json` report without installing. `BAKA version`, `BAKA --version` and every
  other interactive command check the latest GitHub release (cached for six
  hours) and suggest an update; `BAKA_NO_UPDATE_CHECK=1` disables the suggestion.
  The desktop workspace checks at startup and the About dialog offers an Update
  now button that restarts the window on the new binary. An install requires the
  exact asset and checksum URLs of the release tag, holds an on-disk lock across
  CLI and GUI installs, and refuses to replace a development build. Update
  installation is restricted to localhost, IP literals or `BAKA_ALLOWED_HOST`,
  and a same-origin `Origin` header.
- **Per-function environments**: `getfenv`/`setfenv` are executed, not refused.
  A closure inherits the environment of the function that creates it,
  `setfenv(1, t)` replaces the calling function's globals and returns that
  function, `setfenv(0, t)` replaces the thread environment that C functions
  resolve against, and stack levels count native call frames like Luau. Global
  reads and writes go through the live environment with `__index` chains, so the
  common `setfenv(1, setmetatable({}, {__index = _G}))` sandbox pattern verifies
  instead of falling back to an unverified reprint. C-function environments are
  refused, as documented.
- **Lua 5.2+ `_ENV`**: a lexical `_ENV` now redirects unqualified free names
  (`local _ENV = setmetatable({}, {__index = _G})` is compiled to `_ENV.name`),
  a free read yields the active environment table, and a write to the implicit
  upvalue rebinds a shared chunk cell so closures created before the write see
  the new table. A loaded chunk keeps its `_ENV` cell as a real upvalue: the
  binding persists across calls and closures returned by different calls share
  it, matching Lua 5.4. The printer keeps every `_ENV` spelling, so the
  parse/lower/print round trip is a fixed point. Luau is unchanged: it has no
  implicit `_ENV` and the name stays an ordinary variable.
- **Loader fidelity**: `load` executes reader functions the way Lua's
  `generic_reader` does. The reader is called until it returns nil or an empty
  string, numbers are converted to their source text, and a non-string return or
  an error raised inside the reader becomes the loader's nil-plus-message result
  (the sandbox abort still propagates). The `mode` argument distinguishes text
  from binary, binary chunks are refused only after the mode check, numbers are
  accepted as source, and invalid argument types raise with Lua's wording.
  `load` without a fourth argument uses the global environment; `loadstring`
  follows Lua 5.1 and Luau and uses the thread environment. A nested `load`
  therefore no longer inherits the outer chunk's custom environment, which was
  wrong for Lua 5.4, and an explicit nil environment is documented as refused.
- **Luau reference-interpreter differential suite**: the runtime is now checked
  against a real Luau 0.748 binary, not just Lua 5.4. Nineteen curated programs
  cover the single-number model, `tostring` spelling, `string.format` with its
  truncating integer conversions, `%q` quoting, `string.pack` sizes, `bit32`,
  `buffer`, `utf8`, metatables, generalized iteration, interpolated strings,
  `typeof`, `loadstring`, `math` (including `lerp`, `clamp`, `map`, `round`,
  `sign`, `isnan`, `isinf`, `isfinite`, `nan`, `phi` and `sqrt2`) and the
  compiler's constant-power classification. A grammar-directed generator then
  builds randomized programs from fifteen families and requires byte-identical
  `print` output. `BAKA_LUAU` or a `luau` binary on `PATH` enables it; without
  one the suite reports a skip, never a pass. Stress-verified at 10000
  generated cases.
- **Luau constant-power fidelity**: the sandbox reproduces the reference
  compiler's `LOP_POWK` classification. `x ^ 2`, `x ^ 3` and `x ^ 0.5` are
  evaluated as `x * x`, `x * x * x` and `sqrt(x)` when the exponent is a
  compile-time constant, while a power whose two operands are both compile-time
  constants keeps the constant folder's `pow` result. Constant exponents flow
  through literal arithmetic and locals that are never assigned, including
  upvalues; a reassigned local (including a compound assignment) drops back to
  `pow`. A constant table literal is modelled the way the reference folder
  models it, so `({a = 3}).a`, `({a = 1 + 2})["a"]`, `{} and 3` and
  `if {} then 3 else 2` are constant exponents too, while a positional field, a
  nested table, a duplicate or empty key, a table read through a local and any
  call stay unknown. The classification is recorded in the MIR as
  `Expr::FastPow`, so printing, re-lowering and constant folding cannot change
  a last bit.
- **Multi-return helper inlining**: a helper whose body returns several
  expressions is inlined where Lua adjusts its call to one value, such as a
  single assignment target, an operand or a parenthesised call. The dropped
  returns must be pure reads that cannot raise (literals, locals, closures or a
  table of those). When every parameter occurs at most once across the whole
  return list, the complete list is spliced into a trailing assignment target
  list, a return list, a call's final argument, a trailing table list field or
  a generic-for expression list, so no value is discarded. The final spliced
  expression keeps its expanding adjustment even when it is another
  multi-return helper call.
- **Adversarial differential suite**: a grammar-directed generator emits
  programs whose observable behaviour depends on substitution order, captured
  writes, short-circuit evaluation, truncation and expansion, dead-binding side
  effects and loop-carried state. Every case is executed as the original source,
  as the structurally transformed module, as the reprint of that module and as
  the fully deobfuscated reprint; all four signatures must agree, including the
  ordered print log. The suite asserts that inlining, constant propagation,
  unrolling and dead-code elimination actually fire, and a set of raising
  programs requires the same error kind and message after every rewrite.
- **Reference-interpreter differential suite**: the sandbox is checked against a
  real Lua 5.4 interpreter. Nineteen curated programs cover integer and float
  spelling, integer limits, string basics, formatting, patterns, substitutions,
  frontier and balanced patterns, table operations, metatable dispatch, varargs,
  recursion, goto, `pcall`, conversions, packed values, `load` and `math`. A
  grammar-directed generator then builds randomized programs from numeric,
  integer, float, string, table, closure, metatable, pattern, formatting,
  conversion, binary-packing, `utf8`, pattern-edge and format-edge families and
  requires byte-identical `print` output. The suite reports a skip when no
  interpreter is on `PATH`; CI fetches a checksummed Lua 5.4.6 build so it runs
  there too. Stress-verified at 3000 generated cases.
- **Nested transition dispatchers**: a flattened dispatcher whose next state is
  computed by a helper that is itself a second literal dispatcher is now traced.
  The helper may be a `while true` branch chain that returns a literal, a loop
  that rewrites its parameter through a literal branch chain until a literal
  exit test holds and then returns it, or the same loop reading a fresh local
  literal transition map (`s = next_state[s]`). The outer trace evaluates the
  helper for each concrete state, so the transition remains a proven fact.
  Missing branches or map keys, cycles, computed updates and non-literal exit
  tests keep the helper and the outer loop untouched.
- **Literal load-chunk analysis**: behavioral risk assessment follows a chunk
  passed literally to `load` or `loadstring`. The chunk is parsed, lowered and
  assessed with its own capabilities, endpoints and nested loads, and the CLI
  and workspace show the chunk tree. A local whose only definition is one
  string literal counts as literal; a reassigned or computed value does not.
  The walk is bounded to 8 chunks, 256 KiB and 3 nesting levels, and a chunk
  that does not parse is skipped rather than reported as safe.

### Fixed

- **The executed library surface follows the detected dialect**: the sandbox
  installs the union of the reference libraries so an undetected chunk can run,
  but a chunk proven to be Lua loses the Luau-only globals and members
  (`typeof`, `buffer`, `string.split`, `table.freeze/clone/clear/find/create/
  isfrozen`, `math.round/sign/clamp/map/noise`, `debug.info`,
  `coroutine.finally`, `utf8.graphemes`) and the whole Roblox layer (`game`,
  `task`, `Instance`, ...); a Roblox chunk keeps `utf8.graphemes` and gains
  `utf8.nfcnormalize`/`nfdnormalize`. A chunk proven to be Luau loses the
  Lua-only ones (`math.type/ult/tointeger/tofloat/maxinteger/mininteger`,
  `debug.getinfo` and the hook/introspection entry points, `os.execute/exit/
  getenv/remove/rename/setlocale/tmpname`, `io`, `package`, `load`,
  `loadfile`, `dofile`). `Language::Unknown` keeps the union, and differential
  verification now re-lowers and runs a reprinted undetected chunk as
  undetected instead of forcing the Lua environment on one side.
- **`os.date` validates its format**: an unsupported conversion specifier is
  an argument error (`invalid conversion specifier '%Q'`), as Windows Lua
  reports it, rather than being echoed to the output. `%I`, `%w`, `%U`, `%W`
  and `%z` are implemented; `%z` is `+0000` because the sandbox has no
  timezone database.
- **`tostring` metamethods match `luaL_tolstring`**: a numeric `__tostring`
  result is accepted and converted (only a non-string, non-number result is an
  error), and a string `__name` prefixes the address-only rendering with the
  metatable's name while a real `__tostring` still wins.
- **Protected calls validate their arguments**: `pcall()` reports
  `bad argument #1 to 'pcall' (value expected)`, `xpcall` type-checks its
  handler before running the call, and `coroutine.create`/`coroutine.wrap`
  name the expected function and the value they received, matching Lua's
  message shape.
- **The eager coroutine contract is documented and pinned**: `coroutine.yield`
  returns its own arguments, the first `resume` runs the body to completion,
  `coroutine.status` then reports `dead` and a second `resume` answers
  `cannot resume dead coroutine`. `ENGINE_CAPABILITIES.md`, the capability
  matrix and `ROADMAP.md` F-008 now state that exact divergence, and a runtime
  test pins it so true suspension cannot be added without updating them.
- **`table.insert` and `table.remove` follow the dialect**: Lua keeps its
  bounds rule (including the legal `table.remove(t, 0)` on an empty table and
  the `number has no integer representation` error) and names the function
  `table.insert`/`table.remove`; Luau truncates the position, shifts only
  inside the array, stores an out-of-range insert directly (possibly leaving a
  hole), and returns no values for an out-of-range remove instead of raising.
- **Remote update installs**: `POST /update/apply` now checks the connection's
  peer address, not only the client-supplied `Host` header. A server started
  with `--bind 0.0.0.0` therefore refuses an install from another machine that
  copies a loopback or private address into `Host`; only loopback names and
  loopback IP literals are accepted, plus `BAKA_ALLOWED_HOST` for a local proxy.
- **Update restart handoff**: the confirmation that deletes `BAKA.exe.old` now
  happens only after the desktop window exists or the server listener is bound,
  so a build that cannot open its front end keeps the backup. A crash between
  the two renames leaves a generated `BAKA.exe.recover.cmd` that promotes the
  verified new image or restores the old one. Once a restart is committed the
  process refuses further installs, and a server-side watcher exits even when
  the requesting client disconnects. `BAKA version` honours
  `BAKA_NO_UPDATE_CHECK`, and a failed About-dialog refresh clears the stale
  release label and update dot.
- **Luau is a different runtime, not Lua with extra syntax**: the sandbox now
  models the dialect the script actually uses. Luau numerals lower to doubles;
  `tostring` uses Luau's shortest round-trip layout while `string.format("%g")`
  keeps C's layout; arithmetic is IEEE double arithmetic including `//` and `%`
  (`-4 % 1` is `0`, `5 % math.huge` is NaN, `1 % 0` is NaN) and never raises
  for division by zero; integer arguments truncate toward zero
  (`string.sub("abc", 1.5)` is `"abc"`); `math.fmod` keeps C's semantics. The
  library surface is dialect-exact: `typeof`, `gcinfo`, `table.getn/maxn/
  foreach/foreachi`, `debug.info`, `coroutine.finally`, `math.lerp/isnan/isinf/
  isfinite` and the `math.nan/phi/sqrt2` constants exist, while `load`,
  `loadfile`, `dofile`, `io`, `package`, `math.type/tointeger/tofloat/ult/
  maxinteger/mininteger`, `os.getenv/exit/tmpname`, `utf8.graphemes` and Lua's
  `debug` introspection do not. `string.pack` uses Luau's field sizes (`j`/`J`/`T`
  are four bytes, `l`/`L` eight, `s` defaults to a four-byte length) and
  truncates fractional values, and `string.rep` ignores its third argument.
  `coroutine.finally` runs its handler exactly once; a handler registered on a
  dead thread runs immediately.
- **Dialect detection no longer reads inert text**: strings and comments were
  scanned for Luau markers, so a plain Lua pattern such as
  `"(%w+)%s*=%s*(%w+)"` contains `*=` and classified the whole chunk as Luau.
  The sandbox then printed floats without their `.0` suffix, which diverged from
  the reference interpreter and could corrupt differential verification. The
  detector now reads unambiguous syntax from the parsed tree, blanks comments
  and string bodies before scanning weak library and API hints, and no longer
  treats a bare `continue` or `goto` identifier as a statement marker.
- **Captured arguments no longer move across writes**: a helper call whose
  argument named a captured local could be inlined into the body, where a later
  call in that body reassigns the local; the substituted read then observed the
  new value instead of the value passed at the call. Only a literal, closure,
  table of those or a local that no closure writes is movable now.
- **Nested expansion keeps every value**: when a spliced multi-return helper
  ended in another multi-return helper call, that final call was treated as a
  truncated value during the rewrite and its remaining results disappeared.
  Only the last spliced expression now keeps the expanding adjustment.
- **Statement-position inlining no longer emits a bare value**: a helper call
  used as a statement is replaced only when the substitution is still a call
  statement. A value alone on a line is not valid Lua.
- **Compile-time number text cannot diverge from the sandbox**: constant folding
  carried its own copy of the number formatter, so a Luau `tostring(1/3)` folded
  to Lua's `%.14g` spelling (`0.33333333333333`), the differential verifier
  rejected the rewrite and the program came back unchanged. The transform now
  uses the runtime formatter, and the shared `%#` path keeps the radix point in
  `string.format` output.
- **Luau table reductions certify from the write history**: a Luau accumulator is
  a double even when every entry is an integer, so the old `Int` certificate
  never held and no Luau reduction was folded. The sandbox now records whether
  every value written to a watched accumulator was a non-negative exact integer
  and never decreased; under that witness all partial sums are exact and the
  addition is commutative in any iteration order. Multiplication, negative
  entries, non-integral values and any decreasing write still refuse the fold.
- **Dialect inference follows the real library surface**: a plain-syntax Luau
  script was read as Lua unless it contained Luau-only syntax. Detection now
  also reads free global and library references from the parsed tree with
  lexical scoping. `math.round`/`clamp`/`sign`/`map`/`lerp`/`isnan`/`isinf`/
  `isfinite`/`noise`, `table.clear`/`clone`/
  `freeze`/`isfrozen`/`find`/`create`, `string.split`, `debug.info`,
  `coroutine.finally`, the Luau base globals `typeof` and `gcinfo`, member use
  on the Luau-only `buffer`/`vector` libraries, and Roblox member/method use
  select Luau, while `math.type`/`ult`/`tointeger`,
  `debug.getinfo` and the hook/introspection entry points,
  `os.exit`/`getenv`/`remove`/`rename`/`execute`/`tmpname`, `io`, `package`,
  `loadfile`, `dofile` and `load` select Lua. Markers that exist in both
  runtimes (`bit32`, `table.pack`/`unpack`, `string.gmatch`, `coroutine.wrap`,
  `setfenv`, `getfenv`, `loadstring`, `warn`, and the Lua 5.1/5.2 math names
  Luau inherited: `atan2`, `frexp`, `ldexp`, `log10`, `cosh`, `sinh`, `tanh`,
  `pow`) no longer vote, a member read only
  counts when
  its base is a free global (a local named `math` is not the library), and a
  bare `game`, `vector`, `buffer` or `wait` stays neutral because an ordinary
  Lua chunk can use those names for its own globals; `game:GetService(...)`,
  `workspace.Part` and `buffer.create(8)` remain evidence. The masked-source
  fallback used for
  input that does not parse is now case-insensitive, which previously made
  every `Instance.new(` or `game.GetService` marker unreachable.
- **Luau integral values print without a fake float suffix**: the printer emits
  `1` rather than `1.0` for an integral double in Luau output, while Lua output
  keeps the `.0` that distinguishes a float from an integer.
- **A negative power base keeps its parentheses**: a `^` whose left operand was
  a negative numeric literal printed as `-4.7 ^ 2`, which reparses as
  `-(4.7 ^ 2)` and flips the sign of a square. The printer now emits
  `(-4.7) ^ 2` for both a plain power and a constant-power node, while `+`,
  `*` and the other operators keep the bare literal because unary minus already
  binds tighter than they do.

### Changed

- **Workspace redesign**: the desktop workspace uses a denser monochrome
  design with one crimson accent, a clearer top bar, pane and tab hierarchy, explicit focus states, a single-column layout below 900 px and
  reduced-motion support. The desktop window opens in dark theme. The SVG
  sprite moved from an inline style to a stylesheet rule, so the strict
  `style-src 'self'` policy no longer reports a violation and the sprite no
  longer contributes a line box above the shell.
- The randomized structural family gained all three nested-transition shapes,
  a truncated two-value helper, an expanded two-value helper and a nested
  multi-return helper, so the new recoveries are exercised on generated
  programs.

## [0.4.0] - 2026-12-01

Fourth release. Dispatcher recovery follows a pure transition helper, and the
sandbox releases its environment when a run ends so long randomized sweeps stay
bounded.

### Added

- **Transition helper recovery**: a flattened dispatcher that routes its next
  state through a pure helper closure (`state = next_of(state)`) is now traced
  like one with a literal assignment. The helper must have one parameter, no
  captures and a body that only compares that parameter against literals and
  returns literals; extra parameters, upvalues, computed returns, non-literal
  comparisons and globals keep the loop untouched.

### Fixed

- **The sandbox no longer retains every run**: the global table stored itself
  under `_G`, a strong reference cycle that kept the whole environment alive
  after the interpreter ended. A debug run retained roughly 7 MB, so a 45,000
  run randomized sweep reached 23 GB and was killed. The interpreter now
  removes the self-reference when it is dropped. `_G` behaves exactly like
  Lua's for the whole run; only a global table inspected after the run no
  longer lists itself under `_G`.
- **A loaded chunk no longer pins the standard library**: `load` and
  `loadstring` stored the caller's global table in the chunk record. A local
  closure can keep that chunk alive after the run through a frame cycle, so
  every combined-payload case retained the whole environment (about 0.8 MB per
  debug case; the 5000-case sweep was killed at 2.8 GB). A chunk that inherits
  the interpreter's root environment now resolves it at call time, while an
  explicit `load(..., env)` table is still held exactly as Lua holds `_ENV`.

## [0.3.1] - 2026-12-01

Patch release. A run that ends in `error` can no longer replace an earlier
reconstruction with an empty file.

### Fixed

- **Failed runs leave the output alone**: `deobfuscate` no longer creates or
  overwrites the sibling `NAME.deobf.lua` file when the engine reports
  `error` (for example on empty, binary or unparsable input). Diagnostics and
  exit code 1 remain, `--stdout` prints nothing, and a previous reconstruction
  is preserved. Verified, unverified and rejected runs still write as before.

## [0.3.0] - 2026-12-01

Third release. Adds the native desktop window, a simpler user-facing CLI, and a
separate developer build, and fixes the Lua pattern engine so `+` no longer
matches zero repetitions.

### Added

- **Native desktop window**: running `BAKA.exe` with no arguments opens the
  bundled workspace in its own Tauri window (WebView2 on Windows) instead of a
  browser tab. The window talks to an ephemeral loopback API over an embedded
  server; closing the window stops the server.
- **Developer build (`BAKA-dev.exe`)**: every release now ships a second Windows
  archive. The user build exposes only `deobfuscate`, `analyze`, `run`, `fetch`,
  `ui` and `guide`; the developer build adds `verify`, `serve`, `capabilities`
  and `bench` for CI, integration and benchmarking. `--version` reports
  `0.3.0-dev` for the developer binary.
- **Guided tour**: `BAKA guide` explains every user command with examples.

### Changed

- **Deobfuscation writes a file**: a file input now produces a sibling
  `NAME.deobf.lua` or `NAME.deobf.luau` and reports the path. `--stdout` prints
  the result instead; `-o FILE` picks the output path; `-o -` still means
  standard output.
- **Shorter command line**: `deobf`/`deob`/`d` alias `deobfuscate`,
  `info`/`scan` alias `analyze`, `exec`/`x` alias `run`, `get` aliases `fetch`,
  and `app`/`desktop` alias `ui`. Help now starts with working examples.
- **Deobfuscation exit code**: an unverified result returns exit code 2 instead
  of 0, so scripts and CI can detect that the faithful reprint was emitted
  without a verification claim.
- **Usage errors exit 3**: argument errors used clap's default code 2, which
  collided with the unverified result. Every usage or input error now returns
  3, so 2 always means "unverified".
- **No automatic browser launch**: `BAKA ui` always opens the native window on
  desktop builds and never starts a browser.

### Fixed

- **Desktop binary failed in the loader**: the Tauri dependency imports
  `TaskDialogIndirect` from `comctl32.dll`, which only version 6 of the library
  exports. Without an application manifest the loader bound the import against
  the version 5 library in `System32` and the process terminated with
  `0xC0000139` (`STATUS_ENTRYPOINT_NOT_FOUND`) before `main`. The build now
  embeds a manifest that declares the Common Controls 6 dependency and
  per-monitor DPI awareness, together with the window icon.
- **Lua pattern `+`**: the matcher consumed zero repetitions before expanding,
  so patterns such as `(a+[a-z])` and `%a+%wx` accepted inputs Lua rejects.
  The first repetition is now mandatory, matching Lua's `max_expand` semantics.

### Known limitations

- BAKA is Windows x64 only for now; other targets build from source.
- The desktop window requires the system WebView2 runtime. The CLI and headless
  API work without it.
- VM bytecode is executed and folded, not lifted back to readable instructions.

## [0.2.0] - 2026-12-01

Second release. Adds generalized-iteration and goto-loop reconstruction,
table-field closure aliases, a Lua 5.4 differential oracle, the complete
`string.format` conversion set with Lua's validator, and a public release
pipeline. Every folded rewrite remains gated by sandboxed differential
verification.

### Added

- **`%p` formatting and the full Lua 5.4 format validator**: `string.format`
  now implements every conversion Lua accepts, including `%p`, with Lua's
  scanner (flags, digits and dots, then one conversion byte), per-conversion
  flag and precision sets, two-digit width/precision caps, the exact
  `invalid conversion '<form>' to 'format'` and `invalid conversion
  specification: '<form>'` messages, `%s` NUL rejection when modifiers are
  present, and `specifier '%q' cannot have modifiers`. `%p` prints `(null)`
  for values without a referent and the sandbox identity otherwise, records a
  pointer simulation note, and is therefore never folded.
- **Public repository documentation and release pipeline**: `README.md` with
  release, CI, license, platform and design badges; an MIT `LICENSE`; GitHub
  Actions workflows for tests and tagged releases; a release-notes extractor
  that reads the matching CHANGELOG section; and a documented release process.
- **Closure-valued table field aliases**: `local f = t.f` where `t` is a local
  whose only definition is a constructor, which is never captured, replaced or
  used as a value, and whose fields are only read with literal keys, now
  resolves to the stored closure literal. The call graph and call folding see
  the real function, so `local t = { f = function(x) return x + 1 end };
  local f = t.f; sink(f(41))` reduces to `sink(42)`. A field write, a computed
  key, a whole-table replacement or any escape refuses the analysis.
- **Lua 5.4 differential oracle**: `crates/baka-runtime/tests/lua_oracle.rs`
  runs a deterministic conformance corpus under a real Lua 5.4 interpreter and
  under the sandbox and compares stdout exactly. It is optional: without a Lua
  binary (or with a different version) the test reports the skip and passes.
  `BAKA_LUA` selects a specific executable. The corpus lives in
  `crates/baka-runtime/tests/data/lua_conformance.lua.txt` and covers string
  patterns and captures, `gsub`/`gmatch`, format and pack, table primitives,
  math and bitwise edges, number formatting, metatables, varargs, closures,
  `load` and `pcall`/`xpcall`.
- **Luau generalized iteration reductions**: a table loop written as
  `for k, v in t do ... end` (no `pairs` call) is now recognized by the same
  order-independence proof as `pairs` and `next`. Whole-program evaluation,
  closed-prefix evaluation and the certified-reduction helper evaluator all
  accept it, so `local t = { a = 1, b = 2, c = 3 }; local s = 0; for k, v in t
  do s += v end; return s` reduces to `return 6`. The subject must still be a
  fresh literal table (or a helper parameter bound to one at every folded call)
  and the final accumulator must be an exact integer; subtraction, positional
  accumulation, concatenation and a float entry remain refused.
- **Deterministic primitive string conversion**: `tostring` and
  `string.format` are now admitted during whole-program and closed-prefix
  evaluation. The sandbox run carries a stable-string certificate that aborts
  when a table, function, thread, userdata or buffer would be rendered, so no
  address text can be captured, even indirectly through a derived value such as
  `#tostring(t)`. `string.format` is covered by the same rule: `%q` refuses
  non-primitives and `%p` is unsupported. The common
  `string.gsub(..., function(d) return tostring(tonumber(d) * 2) end)` decoder
  now folds to its literal result.
- **Bitwise compound assignment dialect detection**: `&=`, `|=`, `<<=` and
  `>>=` are Luau-only syntax and now count as Luau markers. A script whose only
  Luau feature is one of these operators is executed with generalized iteration
  and Luau number semantics instead of Lua iterator-call semantics.
- **Closed-prefix evaluation**: the longest deterministic prefix of the main
  chunk is now executed in the sandbox even when the rest of the chunk depends
  on the host. Live locals at the boundary are rebuilt from their literal
  values, printed lines are replayed as literal `print` calls, and library
  aliases such as `local S = string` are rebuilt from the library path. Array
  builders execute when the destination is a table the prefix declared itself
  (`table.insert`, `table.remove`, `table.move`, single-argument
  `table.sort`), and an ordered `ipairs` walk (including a single-definition
  alias) or a `string.gmatch` loop over a provably string subject folds as
  well; `tostring` and `tonumber` are accepted because their result is
  serialised as a literal. This folds an inline bytecode interpreter that
  decodes a payload before a `game`/`load` tail; for example a 17-byte VM loop followed by
  `load(source)` now reduces to `local f = load("local Players = ...")`.
  Globals, library tables, metatables, `rawset`, direct `pairs` iteration,
  varargs, escaping closures, non-literal tables, two live aliases of one table
  and a goto/label that crosses the replacement boundary end the prefix before
  the offending statement. A handler table that only receives validated pure
  closures may be called through its entries, directly (`ops[k](...)`) or
  through a single-definition alias (`local h = ops[k]; h(...)`); a
  non-closure write or a plain-value use demotes it. Goto and labels inside the
  prefix execute normally, and `assert(load(<literal source>))` is unwrapped to
  the loaded chunk. A prefix
  that would replay more lines than the program has expressions is kept, and a
  fully closed chunk stays with whole-program evaluation. The pass refuses to
  report a rewrite when its own output is identical, so the fixpoint stops.
  Controlled by `--no-prefix` and `options.closed_prefix`; the `prefix`
  benchmark workload covers the pass.
- **Table-valued whole-program results**: a closed, pure chunk that returns a
  table now folds to a literal constructor instead of being preserved. Tables
  nested inside the result are rebuilt recursively. A table with a metatable, a
  hole, an integer key past the dense part, a non-literal value, a shared
  subtable or a cycle is refused, because a constructor cannot reproduce its
  geometry or identity. A computed result such as `local t = {}; t[1]="x";
  t[2]=2; return t` reduces to `return { "x", 2 }`.
- **Order-independent `pairs` reductions**: `pairs`/`next` stays banned as a
  general operation, but a loop that folds a fresh local constructor table into
  one integer accumulator with `+`, `*`, `&`, `|` or `~` is proven
  order-independent and sanctioned for whole-program evaluation. The proof needs
  exactly two writes of the accumulator (integer initializer and loop update),
  an addend that never reads the accumulator or calls, a subject that is not
  captured and never escapes to a call, and an `Int` final value; an integer
  operation never widens to a float, so `Int` certifies that every element was
  an exact integer and modulo-2^64 folding is associative and commutative. A
  float entry, a reassigned accumulator, an escaping table and a second
  uncertified loop are refused. `for k, v in pairs(t) do total = total + v end`
  in a closed program now reduces to its literal total. The same proof admits a
  `pairs` reduction inside a closed prefix: the probe watches the accumulator
  and requires an `Int` final value, so a decoder's summation before an unknown
  host call folds as well.
- **Certified reduction helpers**: a helper closure whose body is one
  order-independent `pairs` reduction over its table parameter, returning the
  accumulator, is evaluated against a literal table argument. The returned
  `Int` certifies exact integer folding. `local function total(t) ... pairs ...
  return s end; local x = total({ a = 1, b = 2 })` now folds to `sink(3)`.
  A float entry, a transformed return value, a reassigned parameter or a second
  iteration refuses the fold.
- **Backward-goto loop unrolling**: a loop written as a label plus a trailing
  conditional back edge (`::top:: x = x + 1; print(x); if x < 3 then goto top
  end`) now unrolls with the same literal-counter proof used for `while`.
  Statements before the increment see the old value and statements after it see
  the incremented value, and side effects in the body are preserved once per
  proven iteration. The label must be defined and targeted exactly once in the
  function; a second reference, a nested loop, a `return`, `break` or `continue`
  in the region refuses the rewrite. A program with a trailing-label VM loop
  now reduces to straight-line code instead of keeping the `goto`.
- **Table-field loop induction**: a `while`/`repeat` counter kept in a table
  field now unrolls when the table is a confined local constructor. The forward
  walk proves the initial field value and the literal increment, substitutes
  every read of the cell, and preserves the final field value. Every index
  through the table must name a literal key, and the table must never be
  captured, passed to a call or replaced as a whole. This turns a machine whose
  `pc`/`acc` live in `state.i`/`state.total` into straight-line iterations, so a
  mid-loop impure call keeps only its own side effect:
  `local s = { i = 0, total = 0 }; while s.i < 4 do ... print(s.total) ... end`
  folds to the literal prints and the final total.
- **Closed bytecode-VM folding**: a self-contained interpreter that decodes a
  byte string and returns a primitive is executed in the sandbox and replaced by
  that primitive, without an opcode table. `error("bad opcode")` is recognized
  as an abort global, so the usual dispatch guard no longer disqualifies the
  program. A randomized suite builds 16 programs for a random opcode map and
  five interpreter shapes and requires each to fold to the value computed
  independently in Rust.
- **Callback decoder evaluation**: a closure passed to `string.gsub`, `pcall`,
  `xpcall` or `table.sort` inside an evaluated function is now accepted when
  the library invokes it synchronously and never retains it. This folds the
  common `s:gsub(".", function(c) ... end)` decoder even when `s` is a function
  parameter. Closures passed to arbitrary functions remain refused, as do
  callbacks that write globals or library tables; a method receiver on a
  parameter is only accepted when every folded call supplies a literal string.
- **Grammar-directed printer fuzzing**: a deterministic harness builds valid
  Lua and Luau chunks from a fixed seed, lowers and prints them, then requires
  the second and third prints to be byte-identical and the output to parse
  again. The default run covers 1500 cases plus 50 `luac -p` compile checks on
  plain-Lua output; a 20 000-case stress run is available but ignored by
  default. Generated code is never executed.
- **Behavioral risk assessment**: analysis resolves API reference paths on the
  MIR and reports what a program can reach — process execution, network access,
  filesystem, dynamic code, environment mutation, Roblox services and
  anti-analysis probes — together with literal URLs, webhook endpoints and a
  0-100 capability score. The result is a capability inventory, not a verdict:
  runtime-computed targets, reassigned or captured aliases and APIs outside the
  modelled set are never counted.
- **Input/output diff view**: the workspace compares the reconstructed text
  with the source line by line, collapses long unchanged runs, and jumps from a
  removed line to the corresponding input position. Files can be dropped onto
  the editor instead of pasted.
- **Ordered ipairs unrolling**: `for i, v in ipairs(array)` over a literal
  array or a frozen local literal array is expanded once per element, with the
  index and value replaced by their literals. Arrays are rejected when an
  index store, reassignment, escape, replaced `ipairs` global, `break` or
  captured loop variable makes the iteration unprovable.
- **Repeat/until counter unrolling**: a `repeat ... until <counter bound>` loop
  with a proven literal counter and one increment is expanded like a `while`
  loop, but the condition is tested after the body, so the first iteration
  always runs. The final counter value is preserved.
- **Pure library calls share the extended unroll budget**: a loop body that
  writes no global and only calls proven pure library members may expand up to
  128 iterations. Payload builders that call `string.char`, `math.floor` or an
  aliased pure library over 20-40 iterations now fold to their literal result.
  Unknown closures, mutating members such as `table.insert` and programs that
  replaced a library table stay capped at 16.
- **Whole-program output replay**: a closed, pure main chunk is now folded to
  its primitive return values *and* its printed output. Each captured line
  becomes one literal `print`, so an encrypted dropper whose entire behavior is
  `print(payload)` reduces to that payload without guessing its decoder. Lines
  that render an address or a runtime diagnostics marker are refused, as are
  programs that error, and replay is skipped when it would have more lines than
  the program has expressions (so `for i = 1, 100 do print(i) end` stays a loop).
- **Extended unrolling for pure interpreter loops**: a loop body that performs
  no call and writes no global may expand up to 128 iterations instead of 16.
  A 120-step literal bytecode interpreter now folds to a single return value.
  Bodies with observable calls or global writes keep the 16-iteration cap, so
  a `for i = 1, 100 do print(i) end` stays a loop instead of becoming a hundred
  print statements.
- **Pure function callbacks in library folding**: a `string.gsub` replacement
  function (anonymous or named) is executed by the sandbox's own `gsub` when it
  passes the decoder purity proof. Literal captures, literal-table captures and
  pristine library aliases are bound in a fresh root frame; the resulting
  primitive values are inlined. The `gap-p4` probe now reduces to
  `return "HELLO"`. Callbacks that capture runtime state, create nested
  closures or write globals refuse, as do all mutating library members.
- **Bounded while-loop unrolling**: a `while` loop whose counter has a proven
  literal initial value, is compared with a literal bound and ends in one
  `v = v + step` update is unrolled under the same 16-iteration budget as a
  numeric `for`. The counter substitution is per iteration and the final
  counter value is preserved, so a literal bytecode interpreter loop
  (`while pc <= N do local op = ops[pc] ... pc = pc + 1 end`) folds
  structurally to its result under `--no-whole-program`. Unknown initial
  values, dynamic bounds, writes elsewhere in the body, break/continue and
  captured counters refuse.
- **Handler-table dispatcher linearisation**: a state machine that dispatches
  through a table of fresh closures is rebuilt as straight-line code when every
  closure is stored only in that table and called only by the dispatcher. Dead
  handler closures are pruned after the rewrite, so their captures no longer
  block constant propagation; `gap-p1`, `gap3-h1` and `gap2-g3` now reduce to
  `return 13` under `--no-whole-program`.
- **Goto-loop recovery and guarded dispatchers**: a backward goto with a
  conditional tail edge becomes a structured `while true` + `break` loop, and a
  while-true dispatcher whose exit test trails the branch chain is traced like a
  guarded loop. Control flow converges with the goto cleanup instead of being
  preserved.
- **Nested redundant state-guard resolution**: a branch guarded again by the
  same proven state is resolved into its enclosing branch, including the
  inverted `if state == wrong then ... else ...` form, without changing which
  side effects run.
- **Pure library-call folding**: a call to a whitelisted pure member of
  `string`, `table`, `math`, `bit32` or `utf8` is executed in the sandbox when
  every argument is a literal or a fully literal table, and its primitive
  returns are inlined. `table.concat` over a literal array, `string.gsub` with a
  literal replacement map and chains of `string.find`, `byte`, `char` and
  `sub` fold structurally. Storage calls, `math.random`, `string.gmatch`,
  `string.dump` and buffer members are excluded.
- **Dead literal-table cleanup**: a fresh table that is only written and never
  read is removed together with its pure stores, including the residual stores
  left after flow-sensitive table folding replaced the last read.
- Randomized coverage for seven structural families (goto loop, trailing guard,
  nested guard, handler table, dead table, gsub map, table.concat): 42 new
  generated cases, 136 in total.

- **Broader dispatch state recovery**: a flattened state machine is now traced
  when the program counter is an integer, string or boolean local, when the next
  state comes from a fresh literal transition map (`state = next[state]`), when
  the update is kept once after the branch chain instead of repeated in every
  branch, when a table cell is tested by the loop condition itself
  (`while t[1] ~= 0`, `until t[1] == 0`), or when a single dispatch branch has
  a terminating default. Transition tables are refused when captured, mutated,
  or read outside the consumed update.
- **Broader compile-time helper evaluation**: immediately invoked function
  expressions and calls whose arguments are fully literal table constructors
  are now evaluated by the same purity proof as named decoders. A decoder such
  as `dec({104, 105})` or `(function(t) return t.a end)({a = "x"})` folds to
  its primitive result, while a table that is returned, stored or built from a
  non-literal value keeps the call intact.
- **Flow-sensitive table folding**: a single-definition literal table is
  tracked through literal-key stores, including the `t[#t + 1] = value` append
  idiom, and literal-key reads, `#t` and `table.concat` are folded from the
  tracked contents. Keys and values may themselves be folded arithmetic.
  Tracking stops at any escape, computed-key write, non-literal value, loop
  write or branch join with differing states.
- **C-compatible number-to-text**: `tostring`, concatenation, `table.concat`,
  interpolation and `string.format` use C `%.14g` like Lua. Lua floats keep
  their `.0` suffix and Luau floats do not; `%e`, `%f`, `%g`, `%a` and `%q`
  follow the C forms, including exponent padding, alternate forms (`%#08x`,
  `%#o`, `%#.0f`), hexadecimal floats for `%q` and Lua's control-character
  escaping. Compile-time folding uses the same formatter as the sandbox, so
  folded output is byte-identical.
- **Luau `buffer` library**: a real byte-buffer value with `create`,
  `fromstring`, `tostring`, `len`, `copy`, `fill`, `readstring`,
  `writestring`, `readbits`, `writebits` and the fixed-width integer and
  float accessors. Offsets are zero based, integer writes truncate like a C
  cast, floats are IEEE-754, overlapping copies read before writing, and every
  access is bounds checked. Buffers have reference identity, cannot be indexed
  or concatenated, and `type`/`typeof` report `"buffer"`.
- Compile-time decoder evaluation resolves a captured pristine library alias
  (`local S = string`, `local B = buffer`) to the sandbox's own library, so
  decoders that capture the library object are folded without special-casing
  the alias name.
- Banned-call detection follows library aliases, so `local M = math;
  M.random()` refuses evaluation instead of slipping through, and a reassigned
  alias is rejected on both the capture and the call path.
- Library-mutation detection is alias-aware and reachability-based: only a
  write that can reach a standard library table or the global environment
  disables compile-time evaluation. An ordinary user-global write
  (`WRITTEN = 1`) no longer blocks a decoder fold.
- **Bounded numeric-loop unrolling**: a short `for` with integer literal
  bounds is emitted once per iteration with the loop variable substituted, so
  constant propagation can resolve each iteration. This folds payloads built in
  a loop and then printed, where whole-program evaluation is correctly refused
  by the observable output. Closures capturing the loop variable or a body
  local, escaping break/continue/goto and oversized trip counts refuse.
- `string.byte` is folded by compile-time evaluation when the call produces
  exactly one value; range calls and zero-result calls stay intact.
- Randomized coverage for buffer-backed payloads: 12 generated programs decode
  through `buffer.fromstring`, `buffer.create` + `writeu8`, or
  `buffer.readbits`, all via captured library aliases.
- **Whole-program evaluation**: a main chunk proven closed and pure is executed
  once in the sandbox and replaced by a `return` of its primitive results.
  Printed output, global or library writes, unknown globals, main-chunk varargs,
  direct table iteration, non-primitive results, errors and simulated calls
  refuse the fold. The result is differentially verified like any other rewrite.
- **Real `load`/`loadstring`**: UTF-8 text chunks now compile and run in the
  shared sandbox. Loaded chunks can define and return closures, declare global
  functions, recurse and call closures created by the host chunk. Loaded
  modules stay alive through the closures that reference them, with a per-run
  chunk limit and a nesting limit.
- **Luau generalized iteration** in the analysis runtime: plain tables iterate
  by raw next-key traversal and `__iter` supplies an iterator triple.
- **Table-backed dispatcher recovery**: flattened loops that keep the program
  counter in a fresh local table are traced through a per-iteration snapshot or
  by testing the cell directly, including literal, arithmetic and
  proven-constant-cell transitions. Reads of the state table are counted
  exactly; any other observation preserves the loop.
- Pure helper calls are folded through a truncating context (a parenthesised
  call, a non-final value, or a call argument that is not last) even when the
  helper returns several values; only the observed first value is substituted.
- A trailing multi-return call in a local, assignment, return, argument or
  final table-field list is expanded into its literal values, so downstream
  constant propagation sees every result instead of a call.
- `string.pack`, `string.unpack` and `string.packsize` are implemented with
  the Lua 5.4 format language: byte order, alignment, 1-16 byte integers,
  floats, fixed, length-prefixed and zero-terminated strings, and range/format
  errors instead of approximations.
- Assignment target prefixes are evaluated before the value list, as Lua does:
  `t[f()] = g()` now calls `f` before `g`, including when a prefix triggers an
  `__index` metamethod. The sandbox runtime previously evaluated the values
  first, which could make differential verification accept a wrong order.
- Dispatcher read accounting is per loop instead of per function, so two
  flattened loops can share one state variable or state table. A recovered
  dispatcher whose final state is observed later writes that state back, and a
  `repeat/until` dispatcher stops at its test instead of running the exit
  state's branch.
- `load` accepts a table as its fourth argument. The chunk resolves globals
  against that environment, and nested loads inherit the caller's current
  environment. Non-table environments are refused rather than approximated.
- Loaded chunks now own their lowered module and compiled operations. Returned
  function values keep both alive, and no module is leaked per analysis run.
- Dispatcher recovery also accepts a single-assignment next state wrapped in a
  `do ... end` block by earlier dead-branch elimination.
- The randomized suite now generates 70 cases: 40 dispatcher programs across
  five loop shapes (including table-backed state), 18 load-wrapped payloads and
  12 buffer-backed payloads with captured library aliases.
- **Whole-program control**: `--no-whole-program` on the CLI and
  `options.whole_program` on the API keep a closed chunk structurally intact.
- The workspace reports the number of evaluated programs and the
  `whole_program` pass alongside the other reconstruction counters.

### Fixed

- `string.format` validation and error wording now follow Lua 5.4.5 exactly:
  an unknown conversion repeats the whole scanned form (`%.0F`, `%5`), `%q`
  modifiers produce `specifier '%q' cannot have modifiers`, `%s` with a
  modifier and a NUL byte reports `string contains zeros`, an integer
  conversion checks its argument before its flags, `c` and `p` validate the
  specification first, and the non-literal `%q` error names the argument.
  `%100d` and `%.100d` are refused while two-digit forms remain valid.
- `% 05d` placed zero padding before the space sign (`000 0`) instead of after
  it (` 0000`), because the padding code only recognised `-` and `+`.
- A library call evaluated at compile time could return host-dependent text
  (a `%p` pointer) even though the call recorded a simulation note, so
  `return string.format("%p", "x")` could be folded to a fixed address. Every
  sandboxed library fold now refuses a run that recorded any simulation note.
- `%a`/`%A` formatting of a subnormal double printed C's denormalised form
  (`0x0.0000000000001p-1022`) while Lua normalises the leading digit
  (`0x1p-1074`), and every modifier was accepted although Lua 5.4 rejects
  `%5a`, `%#a` and friends with `modifiers for format '%a'/'%A' not
  implemented`. The formatter now uses Lua's own normalisation and refusal
  rule; `%q` shares it. `#` with zero precision also keeps the radix point for
  `%e` and `%g` (`1.e+00`, `1.`), matching C.
- The compile-time `string.format` evaluator was a partial duplicate of the
  runtime builtin: it ignored integer precision, alternate forms and the
  validation rules, so a correct fold such as `string.format("%.3d", 7)` was
  computed as `"7"` and then rejected by verification. Both paths now call one
  `format_values` implementation, so a folded conversion cannot disagree with
  the runtime that verifies it; previously rejected forms now fold to `"007"`,
  `"1."`, `"1.e+00"` and `""`.
- `string.format("%.d", 0)` ignored a bare precision, treating it as "use the
  default of six": `%.d` printed `0`, `%.f` printed `1.500000` and `%.e`
  printed `1.500000e+00`. C reads a precision with no digits as explicit zero,
  so the digits vanish for a zero integer and floats round to an integer. The
  parser now produces precision zero, which also fixes `%.s` (empty string) and
  `%.g`. The error for an unknown conversion now repeats the whole
  specification (`invalid conversion '% y' to 'format'`), matching Lua instead
  of dropping flags and width.
- A closure variable defined more than once produced a single call target: the
  last definition. A call before the reassignment was then folded through the
  later body, so `local f = function(x) return x + 1 end; print(f(41));
  f = function(x) return x * 10 end; print(f(41))` printed `410` twice.
  `closure_of_var` now keeps only bindings with exactly one definition, so the
  call graph and call folding never pick a target for a reassigned variable.
- A lazy capture followed by a pattern element that can fail left the capture
  closed during backtracking, so `string.match("  trim  ", "^%s*(.-)%s*$")`
  and even `string.match("abc", "(.-)$")` aborted with
  `invalid pattern capture`. Lua's `end_capture` reopens the capture when the
  continuation fails; the matcher now does the same before returning a failed
  match. `gsub` with a lazy capture and nested captures are covered by runtime
  tests and the Lua oracle.
- `<=` and `>=` used the negation of the `__lt` result and only consulted
  `__le` when `__lt` was absent, which inverts Lua's rule and gives the wrong
  answer whenever both metamethods exist or are inconsistent. `__le` is now
  preferred, the `__lt` fallback negates the swapped comparison, and `>`/`>=`
  swap operands exactly like Lua. A runtime test pins the call order.
- `getmetatable("abc")` returned nil and a string indexed directly into the
  string library, so `getmetatable("abc").__index == string` failed and edits
  to the shared metatable were invisible. Every string now shares one live
  metatable whose `__index` is the string library, matching Lua: missing string
  fields read as nil, user-added members are reachable as methods, and
  `__metatable` protection is honoured.
- A deeply nested but syntactically valid input could abort the process with a
  host stack overflow before the parser's nesting guard was reached. The guard
  was tuned for a stack the process does not have, and operator or unary chains
  grew the stack without consuming any depth at all. The engine now runs its
  recursive parse/lower/print pipeline on a dedicated 64 MiB stack, and binary
  and unary recursion consume the same depth budget as brackets and blocks, so
  an over-deep input returns a normal `parse/invalid-syntax` diagnostic.
  `verify_sources` is also wrapped, so a verification panic becomes a
  diagnostic instead of escaping to the caller.
- A folded infinity used to print as the division `1/0`, which re-parses as
  a binary expression; the second print then dropped the parentheses, so the
  printer fixed point failed and every result containing `math.huge` or an
  overflowing float stayed `unverified`. Infinity now prints as the decimal
  constant `1e9999` (and `-1e9999`), which parses as a numeric literal.
  A computed NaN is no longer turned into a literal at all, because no source
  spelling round-trips; the original expression is kept instead. Arithmetic
  folding, call evaluation, closed-prefix and whole-program serialisation all
  apply the same rule.
- An `i64::MIN` literal printed as decimal `-9223372036854775808` is read by
  Lua as a float, because the magnitude does not fit a signed integer literal
  and the unary minus keeps it a float. The printer now emits
  `0x8000000000000000`, which wraps to the integer minimum in Lua 5.3+ and
  preserves `math.type`. A codegen round-trip test covers it.
- Closed-prefix evaluation no longer serialises an allocation address. A live
  string produced by `string.format("%s", ...)` could contain
  `table: 0x...`; such strings (and string table keys) are now refused before
  the rewrite, instead of relying on the differential verifier to catch a
  mismatched address later.
- A method call on a parameter (`s:gsub(...)`) is only treated as
  `string.gsub` when the fold site proves the argument is a literal string.
  A module that uses `getmetatable`, `debug` or `_G` can reach the shared
  string metatable, so method-form callback folding is refused there.
- `ENGINE_CAPABILITIES.md` had drifted from the engine constants: two section
  titles no longer matched the capability the API reports. A `baka-core` test
  now compares every `### <title> - <support>` heading with the matrix, in
  declaration order, so the document cannot silently describe an old shape.
- Unflatten refused a table-backed dispatcher whose state table escapes before
  the loop. A call such as `f(pc)` or an alias such as `local q = pc` can write
  the cell the dispatcher reads, so the traced initial state is not the state
  the loop sees; the pass now drops the tracked cells at that point instead of
  rewriting a dispatcher that returns a different value.
- The printer no longer emits `--` for a negated negative literal. Unary minus
  on a negative or nested operand is parenthesised, so `return -0xFFFF...FFFF`
  prints as `return -(-1)` for its 64-bit wrap value instead of starting a Lua
  comment that swallows the rest of the line.
- A Lua-mode if-expression now prints in the multi-line closure shape it is
  lowered to, so re-printing the output is a byte-for-byte fixed point. The same
  applies to a single-entry table whose only field is an if-expression.
- A resolved capability that is passed to another function is reported. A script
  that runs `pcall(os.execute, ...)` is a process capability even though the
  call site names `pcall`; a path that is only tested (`if os.execute then`) is
  still not counted.
- Mixed integer/float comparisons and equality are exact in the runtime and in
  constant folding. A number that cannot be represented as an integer is no
  longer converted, so 9007199254740993 == 9007199254740992.0 stays false and
  2^63 stays a float.
- Lua modulo now follows fmod plus sign fixup for infinite divisors
  (5 % math.huge == 5, 5 % -math.huge == -math.huge, -5 % math.huge ==
  math.huge) instead of computing a remainder that disagrees with Lua.
- Table keys canonicalise integral floats without aliasing 2^63 with the
  maximum integer, and math.min/math.max order mixed integers and floats by
  exact value.
- Integer literals retain their exact i64 value during parsing, including hex
  and binary literals that wrap modulo 2^64; values outside the integer range
  stay floats instead of being silently rounded.
- `_ENV` references and to-be-closed (`<close>`) locals are refused at lowering
  with an explicit diagnostic instead of being mis-modelled.
- Verification compares the sandbox approximations two runs relied on. When the
  original and the candidate need different simulations (for example an eager
  coroutine), equal return values are now inconclusive instead of a match.
- Verification lowers generated text with the intended output language instead
  of re-detecting it, so a Luau output is never re-lowered as plain Lua.
- A rejected rewrite now returns the input text, omits post-transform metrics
  that would describe a program the caller never receives, and reports
  `ok = false` unless verification actually succeeded.
- Engine entry points catch panics and return an error diagnostic instead of
  aborting the process.
- Flow-sensitive table folding no longer substitutes a literal cell read in a
  `while` condition when the loop body writes that cell. The back edge is
  treated as a write before the condition is folded.
- Compile-time decoder evaluation rejected closures that captured dead
  upvalues; liveness is now considered, so decoders fold after their captured
  literal table has been folded.
- `module_mutates_library` treated any global write as a library mutation.
  It now proves reachability through `LibraryKnowledge`, so unrelated global
  writes no longer suppress legitimate decoder or whole-program evaluation.
- Dynamic-loading capability text claimed custom environments were refused.
  `load(..., env)` has supported a table environment since F-010; the matrix
  now states the actual rule (non-table environments and binary chunks are
  refused, 64 chunks per run, nesting bounded by stack depth).
- Loaded chunks that define functions were refused by the sandbox; they now run
  with correct upvalue lifetime and cross-chunk dispatch.

### Changed

- Compile-time library folding refuses any result derived from simulated state,
  extending the existing rule that a fold must be deterministic and portable.
- The HTTP API runs engine work on fixed pools: four synchronous request slots
  and a two-worker job pool with four pending slots. Work beyond that is refused
  with `429 server/busy` instead of spawning unbounded threads. Supplying both
  `source` and `url` is rejected as `request/ambiguous`.
- The workspace document is served with a same-origin Content-Security-Policy,
  `X-Frame-Options: DENY`, `nosniff` and `no-referrer`.
- Capability matrix and documentation now describe whole-program evaluation,
  dynamic text loading, generalized iteration and the loaded-chunk limits.

### Known limitations

- VM bytecode interpretation is detected and executed, not lifted; instruction
  semantics are not recovered as readable MIR.
- Coroutines are eager; `yield` records a simulation note.
- Verification is path-based evidence, not a formal proof.
- Roblox raycasts, terrain and physics return documented empty results.
- The desktop front end is the bundled workspace served in the system browser.

## [0.1.0] - 2026-11-30

First complete, portable release of the engine, CLI, API and workspace.

### Added

- **Parser**: hand-written lexer and recursive-descent parser for the union of
  Lua 5.1-5.4 and Luau. Type annotations, generics, compound assignment,
  `continue`, if-expressions, interpolated strings, goto/labels, long brackets,
  decimal/hex/binary/exponent numbers, shebang and BOM handling. Nesting depth is
  bounded and reported instead of crashing.
- **MIR**: structured IR with globally unique variables and functions, explicit
  evaluation order, multiple-return truncation, resolved upvalues, method calls
  as distinct expressions, and temporaries for compound assignment to indices.
- **Analysis**: definition/read/capture facts, closure bindings, call graph,
  program metrics, literal inventory with entropy, and behavioural findings.
- **Transforms**: branch-refined constant propagation, constant folding for
  arithmetic/comparison/concat/bitwise/boolean, pure-closure decoder evaluation,
  single-return inlining, literal dispatcher recovery and dead code elimination,
  all in a fixpoint loop with a round budget and per-pass counters.
- **Codegen**: precedence-aware printer, four output modes, Lua and Luau output,
  safe local naming, `continue` lowering and if-expression lowering.
- **Verification**: reparse, re-lower, printer fixed point and sandboxed
  differential execution over deterministic vararg profiles, with determinism
  checks and the `Verified` / `Unverified` / `Mismatch` / `Failed` report. Failed
  rewrites are replaced by a faithful reprint and reported as rejected.
- **Runtime**: step- and time-limited MIR interpreter with Lua libraries, Lua
  patterns, metatables, closures, varargs and a deterministic Roblox simulation
  (instances, properties, signals, tasks, vectors, CFrames, JSON).
- **Diagnostics**: one shared diagnostic type with stable codes, ordering,
  deduplication, summary and caret rendering.
- **Fetch**: blocking HTTP(S) client with SSRF protection, per-hop redirect
  validation, body cap, SHA-256, UTF-8 requirement and reported Latin-1 fallback.
- **Engine**: single orchestration layer producing the report consumed by every
  front end, with real timings and an honest capability matrix.
- **API**: `/health`, `/api/v1/capabilities`, `/deobfuscate`, `/analyze`,
  `/verify`, `/run`, `/fetch`, background jobs and server-sent events; embedded
  workspace served from the same binary.
- **CLI**: `deobfuscate`, `analyze`, `verify`, `run`, `fetch`, `serve`, `ui`,
  `capabilities` and `bench`, with JSON output and meaningful exit codes.
- **Workspace**: monochrome industrial UI in the fixed palette, live progress,
  diagnostics with jump-to-line, analysis tables, verification view, capability
  dialog, URL loading, copy/save and local persistence.
- **Benchmarks**: built-in reproducible suite (`BAKA bench`) covering arithmetic,
  helper inlining, decoder evaluation, dispatcher recovery and mixed control flow.
- **Tests**: 112+ unit and integration tests, including 72 generated obfuscation
  cases across three dispatcher shapes, 13 HTTP tests and 14 pipeline tests.
- **Docs**: AGENTS.md, ARCHITECTURE.md, ROADMAP.md, ENGINE_CAPABILITIES.md,
  BENCHMARKS.md, API.md and this changelog.

### Fixed during the release cycle

- Plain Lua containing `local function` was mislabelled as Luau; dialect
  detection is now syntax-weighted and only uses API usage as tie-breaking
  evidence.
- Decoder evaluation printed, parsed and lowered the closure for every call;
  compile-time evaluation now invokes the lowered function directly. The 120
  helper benchmark went from 794 ms to 16 ms.
- Dispatchers that terminate through a default `else break` were not recovered.
- Dispatchers nested inside `do ... end` were not recovered because the program
  counter initialisation was not visible in the nested block. Initialisations are
  now inherited into do/if blocks but deliberately not into loop bodies.
- API route patterns were migrated to axum's `{capture}` syntax and unknown API
  routes now return the JSON error envelope instead of the workspace.

### Known limitations

- VM bytecode interpretation is detected, not lifted.
- Coroutines are eager; `yield` records a simulation note.
- Verification is path-based evidence, not a formal proof.
- Roblox raycasts, terrain and physics return documented empty results.
- The desktop front end is the bundled workspace served in the system browser.
- `string.pack` and `string.unpack` are not implemented in the sandbox at
  0.1.0; both are implemented in 0.2.0.

[Unreleased]: https://github.com/TheNinoDev/Baka/compare/v0.17.0...HEAD
[0.17.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.17.0
[0.16.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.16.0
[0.15.2]: https://github.com/TheNinoDev/Baka/releases/tag/v0.15.2
[0.15.1]: https://github.com/TheNinoDev/Baka/releases/tag/v0.15.1
[0.15.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.15.0
[0.14.1]: https://github.com/TheNinoDev/Baka/releases/tag/v0.14.1
[0.14.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.14.0
[0.13.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.13.0
[0.12.1]: https://github.com/TheNinoDev/Baka/releases/tag/v0.12.1
[0.12.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.12.0
[0.11.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.11.0
[0.10.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.10.0
[0.9.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.9.0
[0.8.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.8.0
[0.7.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.7.0
[0.6.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.6.0
[0.5.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.5.0
[0.4.1]: https://github.com/TheNinoDev/Baka/releases/tag/v0.4.1
[0.4.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.4.0
[0.3.1]: https://github.com/TheNinoDev/Baka/releases/tag/v0.3.1
[0.3.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.3.0
[0.2.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.2.0
[0.1.0]: https://github.com/TheNinoDev/Baka/releases/tag/v0.1.0
