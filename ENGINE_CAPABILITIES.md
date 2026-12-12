# ENGINE_CAPABILITIES.md

This is the authoritative capability matrix for BAKA 0.17.0. It is generated from
the same constants the engine exposes through `GET /api/v1/capabilities` and
`BAKA capabilities --json`, so the product, the API and this document cannot
drift apart without an obvious diff. The `baka-core` test
`document_matrix_matches_the_engine_constants` enforces it: every
`### <title> - <support>` heading must match a capability in declaration order.

## Support levels

| Level | Meaning |
| --- | --- |
| supported | Implemented, exercised by tests, no known semantic caveats beyond the stated limit |
| partial | Implemented for a proven subset; everything outside the subset is preserved |
| detected | Recognised and reported, but not transformed |
| planned | Specified and scheduled in [ROADMAP.md](ROADMAP.md); not implemented yet, so the input is preserved unchanged |
| unsupported | Not implemented and not planned; the engine says so instead of guessing |

## Matrix

### Lua 5.1-5.4 and Luau syntax - supported

Hand-written lexer and parser for the union of Lua 5.1-5.4 and Luau: type
annotations, compound assignment, `continue`, if-expressions, interpolated
strings, generics, goto/labels and long brackets.

Limit: Luau-specific syntax is rejected when the chosen output dialect is plain
Lua.

### Dialect inference - supported

Because the parser accepts the union grammar, the engine has to decide which
runtime a chunk came from: the dialect selects the input semantics, the default
output dialect and the number formatting of the sandbox. Detection runs in three
stages, most reliable first, and reports `unknown` as plain Lua when nothing is
proven:

1. Unambiguous syntax from the parsed tree: type annotations, compound
   assignment, `continue`, if-expressions, interpolated strings and type
   assertions select Luau; labels, `goto` and Lua 5.4 local attributes
   (`<const>`, `<close>`) select Lua.
2. Free global and library references from the parsed tree, with lexical
   scoping. Luau-only members (`math.round`, `math.clamp`, `math.sign`,
   `math.map`, `math.lerp`, `math.isnan`, `math.isinf`, `math.isfinite`,
   `math.noise`, `table.clear`, `table.clone`, `table.freeze`, `table.isfrozen`,
   `table.find`, `table.create`, `string.split`, `debug.info`,
   `coroutine.finally`), reads of the Luau base globals (`typeof`, `gcinfo`)
   and member access on the Luau-only libraries (`buffer`, `vector`) select
   Luau. Lua-only members
   (`math.type`, `math.ult`, `math.tointeger`, `math.tofloat`,
   `math.maxinteger`, `math.mininteger`, `debug.getinfo`, the debug hook and
   scope-introspection entry points, `os.exit`, `os.getenv`, `os.remove`,
   `os.rename`, `os.execute`, `os.tmpname`, `os.setlocale`) and the Lua-only
   globals (`io`, `package`, `loadfile`, `dofile`, `module`, `load`) select Lua. Roblox
   evidence is read from member and method use only: `game:GetService(...)`,
   `workspace.Part` and `task.wait(...)` select Luau, while a bare
   `local z = game`, a bare `wait(1)` read or a bare `vector` table stays
   neutral because an ordinary Lua chunk can use those names for its own
   globals; only member access proves the Roblox or Luau library.
3. For input that does not parse, a masked-source scan with comments, strings
   and interpolated-string bodies blanked out, plus the `--!strict` family of
   pragmas, which exist only as comments.

A name that both runtimes provide is never evidence: `bit32`, `table.pack`,
`table.unpack`, `table.move`, `string.gmatch`, `coroutine.wrap`, `coroutine.close`,
`setfenv`, `getfenv`, `unpack`, `loadstring`, `warn` and `utf8.*` all stay
neutral, and so do the `math` names Luau inherits from Lua 5.1/5.2
(`math.atan2`, `math.frexp`, `math.ldexp`, `math.log10`, `math.cosh`,
`math.sinh`, `math.tanh`, `math.pow`): a script that uses only them is equally
likely a Lua 5.1/5.2 script or a Luau script. A member read only counts when its
base is a free global, so a local table named `math` is not the standard library
and `math.round = f` is not a reference to the runtime's function.

Limit: a plain-syntax chunk that uses no dialect-specific syntax and no
dialect-specific library member is indistinguishable. It is reported and
printed as Lua, while the sandbox keeps the union surface (see *Sandboxed Lua
runtime*) so an obfuscated chunk that reaches its APIs through reflection still
runs; differential verification preserves that choice on both sides. There is
no input-dialect override; making one available would be a new CLI and API
surface.

### Lua semantics preservation - supported

Structured MIR keeps evaluation order, multiple returns, varargs, closures,
upvalues, metamethods and aliasing explicit. Rewrites only run when their
preconditions are proven on the MIR.

Assignment target prefixes are evaluated left to right in both dialects, while
the stores follow the reference compiler: PUC Lua writes the targets right to
left, so a target repeated in one list keeps its leftmost value, and Luau writes
them left to right, so the rightmost value wins. The store order is observable
through `__newindex` and is covered by the Lua 5.4 conformance corpus. A
repeated target is the one construct that can change meaning under an explicit
dialect conversion; differential verification catches an unfolded chunk instead
of accepting a result with a different value.

The sandbox that decides every fold is itself checked against the reference Lua
5.4 interpreter. A curated corpus and a grammar-directed randomized corpus over
16 families (numeric and integer edges, floats, strings, tables, control flow,
metatables, patterns and pattern edges, parsing, conversions, binary packing,
`utf8`, formatting and format edges, plus `__index` chains) must produce
byte-identical `print` output, including integer and float spelling. A second,
independent oracle reconstructs a curated corpus and then runs the *input* and
the *printed output* under the same real Lua 5.4, requiring identical stdout,
stderr and exit status. The first oracle cannot catch a fold that agrees with a
wrong sandbox; the second can, and it is where the assignment store order and
the numeric folds below were caught. When no reference interpreter is available
those checks report a skip; they never fake a pass.

The table library and the iterators follow the dialect they run in. Lua mode
uses the operator semantics of Lua 5.4: `ipairs` and `pairs` accept any value,
`__index`, `__len`, `__newindex` and `__pairs` participate on every value type,
`__pairs` is read through the metatable's own indexing like
`luaL_getmetafield`, and a non-table raises only when the iterator indexes it. Luau mode keeps Luau's raw
`lua_objlen`/slot access and ignores `__pairs`. Both modes sort with the
language's own `<`, including `__lt`, and query a `gsub` replacement table
through ordinary indexing.

### Behavioral risk assessment - supported

Analysis resolves API reference paths on the MIR and classifies what a program
can reach: process execution (`os.execute`, `io.popen`), network access
(`http.request`, `HttpService:PostAsync`), filesystem writes, dynamic code
(`load`, `loadstring`, `require`), environment mutation, Roblox services and
debug probes. Literal URLs and webhook endpoints are reported with their line.

A resolved path counts when it is called, passed to another function or stored
as a table value, so `pcall(os.execute, ...)` and a VM's dispatch table of
`setfenv`/`io.open` entries are capabilities; a path that is only tested
(`if os.execute then`) is not counted. A binding declared bare and stored once
before every read (`local run` then `run = os.execute`) resolves like the
one-line form, while a store after a read, a conditional or repeated store and
a captured binding stay unknown. Endpoints are read from
individual string literals, so a URL assembled by concatenation is reported as
its literal fragments. A chunk passed literally to `load` or `loadstring` is
parsed, lowered and assessed separately, including nested chunks, bounded to 8
chunks, 256 KiB and 3 levels; a local holding one string literal counts as
literal, a reassigned or computed one does not.

Limit: the 0-100 score measures capability breadth, not intent. Runtime-computed
API targets, API paths behind reassigned or captured aliases and APIs outside
the modelled set are not counted, so a score of zero does not prove a script is
safe. Line numbers are real only when the source text is supplied; the analysis
of a bare module reports line 0 rather than guessing.

### Constant propagation and folding - supported

Flow-sensitive propagation with branch refinement; arithmetic, comparison,
concat and bitwise folding with Lua number semantics.

An immutable table constructor with a single definition and no escaping use
folds every read at a literal key. Keys whose value is not a literal stay
unknown instead of being assumed nil, a key that was never written folds to
nil, and a single-definition alias (`local u = t`) is followed. A trailing
positional call refuses the model because it can expand to an unknown number of
fields. A keyed integer field that names a positional field refuses the model
too: PUC Lua flushes the list field after the keyed field while Luau keeps
source order, so `{ 10, [1] = 20 }` is 10 in Lua and 20 in Luau.

A value that is itself a constructor is modelled recursively, so a nested path
such as `vm.code[1]` folds and `#vm.code` yields the exact border of a dense
array. A store through a nested chain, or a read that hands a nested table out,
taints the first-level cell it can reach; that cell and everything below it
stop folding while its siblings keep folding. Passing, returning or storing the
binding by value taints the whole root. A nested constructor deeper than 24
levels, a hole or an unknown array cell refuses the affected read, and a
constructor with a non-literal key stays unknown rather than being guessed.

A table declared empty and filled immediately is folded like an inline literal:
a store that directly follows the declaration (or another moved store) in the
same block, targets a literal key path of that binding, and carries a literal
or a constructor of literals is merged into the constructor at that path. Every
intermediate cell on the path must itself be a constructor written in place,
because the original store would otherwise index nil. No statement between the
declaration and the store can read the binding and a literal-only value has no
side effect, so moving it is unobservable. A computed key, a call value, a path
through a missing or non-table cell, a store that would collide with a
positional key or a store of nil stops the run; the remaining stores stay in
place and the reads they may affect stay unfolded.

Limit: values that depend on unspecified table iteration order are never folded.

### Flow-sensitive table folding - partial

A single-definition literal table is tracked through literal-key stores,
including the `t[#t + 1] = value` append idiom. Reads at a literal key, `#t`
and `table.concat` are replaced by the tracked contents once the table is
proven not to escape. Keys and values may themselves be folded arithmetic. A
stored value that is not provably literal only makes that one key unknown, so
the surrounding literal cells still fold. A fully literal tracked table passed
to a read-only standard-library member is materialised as a constructor at the
call, so a substitution map built cell by cell still folds `string.gsub`. A
secondary local name (`local u = t`, including chains) is resolved to the same
table, so reads and writes through either name see one state; using any name as
a value still escapes the group. `rawget`, `rawlen` and `select` are pure
globals: they fold on literal arguments, and a tracked table passed to `rawget`
or `rawlen` is still read, not escaped. On a tracked table, `rawget(t, key)`
and `rawlen(t)` fold from the raw cells without consulting `__index`, and a
statement `rawset(t, key, value)` updates one literal-keyed cell exactly like
`t[key] = value` (a nil value removes the key).

The model is recursive: a constructor written in a cell is tracked as a nested
table at any literal-key depth, so a nested literal read, `#t.a`,
`table.concat(t.a)` and a statement `table.insert`, `table.remove`,
`table.sort`, `table.move` or `rawset` on `t.a` apply to the nested cells.
Trailing arguments the reference ignores after the fixed ones do not stop the
operation, and a default `table.remove` on an empty array follows the
dialect's key-zero rule. Handing a nested table out as a value makes that one
cell unknown and leaves
its siblings foldable; passing a table that holds a nested table to any call
makes its first-level cells unknown, because the result can expose an element.
A read with a key the model cannot name, such as `u = t[k]`, can select any
first-level cell, so every nested table there becomes unknown as well; literal
cells keep folding, and a computed method receiver `t[k]:m()` is treated the
same way. A Luau type assertion (`t.a :: any`) is erased before execution, so
a read, a store path, a `rawset`, a `setmetatable` receiver and an in-place
mutation behind one name and update the same nested table.

A table created by `setmetatable(<constructor>, { __index = prototype })`
keeps its constructor cells and follows a table-valued `__index` prototype: a
read that the raw table lacks is folded from the prototype, a raw store shadows
it, and storing nil reveals it again. The prototype may be an inline
constructor or a tracked local whose live contents the walk follows, so a
prototype mutated before the read folds to the value seen at that point. A
prototype provider keeps only literal cells, so a nested table reached through
a prototype is never folded or written through. The binding stays tracked only
while every proxy that installs it stays confined: once a proxy is passed,
returned, captured or stored, code holding it can call `getmetatable` and write
the prototype through the metatable, so the prototype leaves the model with the
proxy.
`setmetatable(t, meta)` as a statement installs the prototype on an existing
tracked table. A statement `table.move(t, from, to, target)` with literal
integer bounds and no fifth argument applies the move to the tracked cells,
reading from a snapshot so an overlapping range matches Lua's temporary-copy
semantics. A statement `table.insert` or `table.remove` on a dense tracked
array with a literal position shifts the tracked cells in place; an inserted
value that is not provably literal leaves only its own cell unknown, so the
cells around it still fold. A statement `table.sort(t)` with the default
comparator orders a dense array whose literal cells are all numbers or all
strings, so later reads fold in sorted order.

Limit: tracking stops at any escape (passing, returning, capturing or storing
the table), a computed-key write, a write inside a loop, or a branch join where
the two states differ. `#t` and `rawlen` are only folded for a dense array
`1..n` whose integer keys are all present and hold a non-nil literal or a modelled
table;
`table.concat` additionally requires literal cells. A table that holds a nested
table has every first-level cell made unknown when it is passed to a member
that can expose an element (`table.unpack`), while a member that returns or
retains the table itself (`select`, `table.pack`, `table.create`) ends
tracking. A metatable is modelled only when it
has exactly one `__index` field whose value is a table or a tracked local; a
function `__index`, `__newindex`, any other metamethod, a prototype cycle, a
metatable that escapes, `debug.setmetatable` and `setmetatable(t, nil)` all
refuse the fold. `table.insert` and `table.remove` are only followed for a
dense array `1..n` with an in-range literal position or the default,
`table.sort` only with
the default comparator over a homogeneous number or string array,
`table.move` only for the four-argument in-place form with literal integer
bounds below 2^20, and `rawget`/`rawset` only with a key that resolves to a
literal; `rawlen` requires the same clean dense array as `#t`. A
`table.move` whose source range is not fully present in the raw cells drops a
table with a modelled prototype, because the move reads that range through
`__index`, and a move that copies a nested table drops the binding because the
moved table is one object at both cells.

### Pure string/decoder evaluation - partial

Closures proven independent of program state are executed in the sandbox against
literal arguments and their result is inlined: a primitive becomes a literal and
a fresh literal table is rebuilt as a constructor. A run that renders an object
as text aborts instead of producing an address, so an evaluated result never
depends on object identity, not even through the length of the rendered text. A
certified call may therefore use `tostring` and `string.format`: primitive
conversion is deterministic, while pointer text from `%p`, a host-spelled NaN
or an object rendering refuses the result.
Both named helpers and immediately invoked function expressions are evaluated,
and an argument may be
a table constructor whose keys are literals and whose values are literals or
nested constructors. A returned table is
only rebuilt when its identity is provably its own: a table that is a captured
or argument table, is shared between two returned values, has a hole or a cycle,
or comes from a call through a helper is left in place. A literal metatable is
reattached with an explicit `setmetatable` call, while a shared, cyclic, weak
(`__mode`) or non-literal metatable refuses the rebuild. A
pristine library member that allocates a fresh table on every call
(`table.pack`, Luau `table.create` and `string.split`) is executed when every
argument is a primitive literal or a literal constructor written at the call
site, and its result is rebuilt as a constructor. A named table argument keeps
the call because the result would embed the caller's live object by identity;
the table pass never replaces that named table with its contents for such a
member, since the member may retain it. A constructor argument is detached once
the call that created it is removed, so its contents can be rebuilt as a nested
constructor. A table the result stores
twice is still refused, because one shared object cannot become two. A helper that returns several values is folded when the call site
observes only the first (a parenthesised call, a non-final value or a non-final call
argument), and a trailing call in a local, assignment, return, argument or final
table-field list is expanded into all its materialised values. A vararg helper
is evaluated when the call site supplies only literal arguments, because the
sandbox binds exactly those values; only the main chunk's varargs are runtime
state. A trailing table-constructor field also expands a multi-return library
call such as `table.unpack` or `string.byte`, because Lua keeps every value of
the final field.

A factory whose single return is a closure evaluates when the call is immediate
(`make(args)(payload)`) and both argument lists are literal. The factory runs,
its returned closure runs in the same sandbox, and the final result is inlined
(a primitive or a fresh literal table). The returned closure body passes the
same purity proof; a factory that can return a library member or a closure that
writes a global is refused. A factory result stored in a local
(`local g = make(key)`) is folded through `g(payload)` as well, when the local
has one definition and every call supplies literal arguments. The closure must
then be reusable: it writes no captured state and every value it captures is a
primitive literal, a proven-constant table, a pristine library path or a
certified helper, so calling it repeatedly cannot change the folded value. A
stored factory result runs the closure twice with separately materialised
arguments in one sandbox and folds a table result only when no table is
reachable from both calls, so every rebuilt table was created by that call. A
literal table argument is built again for the probe call, so a returned
argument table is rebuilt as the fresh constructor the call site evaluates,
while a captured or factory-created table shared between the calls, also
nested inside a fresh wrapper, keeps the original call.

A protected call `pcall(f, args...)` folds when `f` is one of these certified
closures and the call completes: the result is `true` followed by every return
of `f`. A raising call keeps its `false, message` pair, because the fold never
reproduces error text. `xpcall` folds the same way when its message handler is
an inert closure, variable or literal, because a successful call never runs it;
a handler expression with an observable evaluation keeps the call. Replacing
the global `pcall` or `xpcall` disables compile-time call evaluation, exactly
like replacing `setmetatable` or `load`.

Captured locals that hold literals are bound directly. A capture that aliases a
pristine standard library (`local S = string`) is resolved to the sandbox's own
library, and Luau `buffer` is supported the same way, so buffer-backed decoders
fold. A single-definition alias of the environment (`local D = _G`, or
`local D = getfenv()` with no level argument) resolves its literal library
members (`D.string.char`) like the direct form, but the alias itself is never
bound as a library capture: the sandbox environment is not the host's. A
`setfenv` anywhere already disables the proof, and a level argument can name
an environment the chunk does not own, so both keep the refusal. The alias
must also stay a direct member read: a value that names a library table or
the environment may not be passed to a call, stored in a table, assigned to
a global or returned, because an unknown callee could replace a member the
fold then assumes is stock; naming `setfenv` first does not hide it, because
the alias resolves to the same refusal. A value selected through
`and`/`or` or a Luau if-expression names the same table when one operand
does, so `local E = _G or {}` and `(_G or {}).math` are refused exactly
like `local E = _G` and `_G.math`: a store through such a value disables
library folding instead of replacing a member behind the proof's back. A
captured closure is followed when it is the single definition of that name and passes
the same purity proof, recursively, so a decoder split over several helpers
evaluates as one call; a recursive or impure helper chain is refused. Library
mutation is detected through alias-aware reachability, so a write that cannot
reach a standard library or the global environment no longer disables
evaluation. When a library really is replaced or the program reads its
environment through a `getfenv` level argument, every library fold stays
disabled because the sandbox starts from pristine tables, but a closure that
names no global at all still evaluates: its body reads only its own locals and
immutable captures, so it cannot observe the replaced library. A captured
library member, a method call (every method resolves through a shared
metatable) and a sanctioned iterator helper are refused in that mode.

A captured local whose single definition is a table constructor is bound as an
immutable table when the whole module only observes it through literal keys, a
length read or a read-only library argument, and every later store is part of
the consecutive construction prefix. Instead of requiring every field to be a
literal, each evaluated call receives a copy of exactly the fields its own
worklist can observe: a candidate that reads `M.k` and `M.t[1]` gets those
cells, while a closure stored in `M.decode` and never read by the candidate is
not copied. A direct call through a literal field path such as `M.decode(5)`
resolves to the closure stored there when every step is such a modelled table,
so a module of frozen tables and decoders folds without an alias local. The
copy refuses a bare or dynamic-key use that could observe the whole table, a
needed field that holds a closure or an unknown value, two captured names of
the same table because their identity would differ in the sandbox, and a table
written after its construction prefix.

Every structural pass consumes one root-environment certificate. A module
certifies when it never replaces or mutates `_G` or a standard-library root,
never calls `setfenv` (directly or through an alias), never binds or reads
`_ENV`, never installs or reads a metatable through the environment, never
passes or stores the environment value, and uses `getfenv` only as a
zero-argument call or as a single-assignment alias of one. A certified `_G`
read and a zero-argument `getfenv()` are then treated like any other pristine
library read, because no code in the module can replace the table they name.
A level argument, `debug`, a dynamic `_G` key, a `getmetatable`/`setmetatable`
on the environment, a loader with a custom environment and any write rooted at
the environment or a library root keep the old refusal.

A helper whose body is one order-independent table reduction and whose last
statement returns the accumulator is evaluated against its literal table
argument. The loop may use `pairs(t)`, the desugared `next, t` form, or Luau
generalized iteration (`for k, v in t`). In Lua the returned `Int` is the
certificate: every entry was an exact integer, so the fold is identical in every
iteration order. In Luau the accumulator is a double even when every entry is an
integer, so the sandbox also records whether every value written to it was a
non-negative exact integer and never decreased; under that witness every partial
sum is exact and the addition is commutative in any order. The parameter must be
bound only by the call, the loop must be the helper's only iterator, and the
returned value must be the accumulator itself; a float entry, a transformed
result, a reassigned parameter or a second loop refuses the fold.

A literal `load` or `loadstring` call is executed as the chunk it creates and
folded to its primitive returns when the call site supplies only literal
arguments. A chunk name is ignored, the mode must permit text, and a fourth
`load` argument may be a fully literal environment table; the chunk then reads
exactly those keys, so `load("return n + 1", "c", "t", { n = 41 })()` folds to
`42`, while a chunk reading `string` through an empty environment errors and is
left intact. An explicit nil environment installs no globals; a chunk that
reads no global folds as well, because both runs produce the same result. Extra
`loadstring` arguments are never honoured: that call has no mode or environment
slot.

Limit: only closures whose captures are literals, frozen literal-key tables
copied per observed field, pristine library aliases or other proven-pure
closures, with no global writes and whitelisted deterministic library calls. A
closure created by the body is allowed only when a library call invokes it
during the same call and never retains it; closures handed to an arbitrary
function are refused because they can outlive the rewrite. A synchronous
callback capture of a frozen table still needs flat literal fields, because the
callback binder materialises a flat table. Decoders that need runtime state, IO
or randomness are left intact.

### Whole-program evaluation - partial

A main chunk proven closed and pure is executed once in the sandbox and replaced
by the values it returns and by literal `print` calls for the output it
produced. The closed-program and closed-region probes are bounded by the
request's `max_steps` (5,000,000 by default); raising it lets a heavier closed
program fold. Verification and `run` instead use the automatic budget: 512
steps per source byte above a 5,000,000 floor and below the same 500,000,000
ceiling, with the wall-clock limit derived from that budget. A large payload
decoder therefore reaches a verdict instead of exhausting the fixed budget on
both sides of every differential profile, while speculative fold probes stay
cheap. Purity covers literal `load` sources, helper closures,
deterministic library calls and literal-bound inputs. A `_G` read and a
zero-argument `getfenv()` are covered too when the root-environment certificate
proves the module cannot replace or leak the table, so the read executes during
replay; a `setfenv`, an `_ENV` binding, a metatable access through the
environment, an environment escape or a loader with a custom environment keeps
the refusal. Output replay is exact for the
deterministic sandbox observation: each captured line becomes one literal
`print`, and the return values follow it. A returned table is rebuilt as a
constructor when its contents are literal and its geometry is exact, including
nested tables. A metatable built from literals is reattached with an explicit
`setmetatable(<constructor>, <constructor>)`; a shared, cyclic, weak or
non-literal metatable refuses instead of duplicating an identity or running an
unproven function.

An order-independent table reduction is sanctioned as well: a loop over a fresh
local constructor table that folds every entry into one accumulator with
`+`, `*`, `&`, `|` or `~` has the same result in every iteration order, because
integer arithmetic modulo 2^64 is associative and commutative. The loop may use
`pairs(t)`, the desugared `next, t` form, or Luau generalized iteration
(`for k, v in t`); the last is a single expression and still requires the
subject to be a fresh literal table or a parameter bound to one. In Lua the
runtime type of the accumulator is the certificate: an `Int` final value proves
every addend was an exact integer, since an integer operation never widens to a
float. In Luau every number is one double, so the sandbox instead records the
write history: the fold is certified only when every value written to the
accumulator was a non-negative exact integer (at most 2^53) and the value never
decreased. Under that witness every partial sum is exact, so the addition
commutes in every order. Multiplication has no Luau certificate yet, because a
different order can overflow the exact range at an intermediate step even when
the observed order stayed inside it. The subject must be a fresh table: a local with
one constructor definition or a literal constructor written directly at the
loop, whose fields are literals or nested literal constructors. A named subject
must not be captured by a closure and must not escape to a call (so no helper
can attach a metatable or a `__iter` metamethod), and the accumulator must have
exactly the initializer and the loop update as writes. Every other iteration
shape is refused.

A construction loop over a fresh table (a local with one constructor definition
or a literal constructor written at the loop) is certified without a runtime
value. When every iteration stores one key of a second fresh table and the
stored value is a pure function of the entry (literals, the loop variables,
other locals, arithmetic and index reads, with no call and no read of the
filled table), the final mapping is the same in every order because the writes target
distinct keys that no later iteration revisits. The inverse-map form
`out[v] = k` is included when every value in the subject's literal constructor
is a distinct primitive, so the subject values are distinct keys. The subject must not be modified by an index store, because a
new duplicate value would make two iterations target the same output key.
The filled table may be read or written by index afterwards and may appear
directly in the final main-chunk return value list; passing it to a call,
taking `#t`, storing it as a value or otherwise using it as a bare value
refuses the proof.

String conversion of a primitive is deterministic. `tostring` and
`string.format` are therefore admitted during whole-program evaluation, but the
sandbox run carries a stable-string certificate: converting a table, function,
thread, userdata or buffer aborts the run instead of producing an address-like
text. A value derived indirectly from that text (for example its length) is
covered too, because the abort happens at the conversion. `%q` refuses
non-primitives, and `%p` is implemented for the runtime but always records a
pointer simulation note; a call that records any simulation note is refused by
compile-time folding, so no address can be embedded in reconstructed source.

Limit: programs that mutate globals or libraries, read unknown globals, read
main-chunk varargs, iterate a table directly outside a certified reduction,
convert an object to text, return functions or threads, or produce address-like
output are preserved. A construction loop is refused when its value calls or
reads the filled table, the filled table is used as a bare value other than one
direct value of the final main-chunk return, an inverse-map subject value is not
a distinct literal, or an inverse-map subject is modified through an index
store. A table result is refused when it carries a shared, cyclic, weak or
non-literal metatable, or has a hole, an out-of-range integer key, a non-literal
value, a shared subtable or a cycle. Errors, budget
exhaustion and any simulated or unsupported call refuse the fold. Replay is also
refused when the captured output has more lines than the program has
expressions, so a compact output loop is not expanded into hundreds of prints.
The evaluation environment is the union of the Lua and Luau libraries, so a
syntactically ambiguous chunk sees Luau members such as `buffer` and
`string.split` even when a deployment Lua runtime would not provide them. A
chunk detected as plain Lua keeps the 5.1 aliases too (`table.getn`,
`table.maxn`, `table.foreach`, `table.foreachi`, `string.gfind`, `math.mod`),
because the parser reports one dialect for 5.1-5.4 and a removed alias would
break an older script while an extra name never changes a newer one.
Every folded result is still differentially verified against the input.

### Closed-region evaluation - partial

When the main chunk is not fully closed, every deterministic region between host
boundaries is executed on its own: the sandbox receives that region plus a
synthetic `return` of the locals the remaining suffix reads. The region is then
replaced by literal `print` calls for what it printed and one `local`
declaration with the serialised live values. The statements before a region must
be environment-neutral: a checked pure statement, or a host read whose result is
discarded or held in a local the region never reads. A `local host = io.read()`
header therefore stays while the decoder after it is recovered, and a later
fixpoint round may recover another region after the same host statement.
Primitives, tables whose contents are entirely literal and whose identity is not
shared with another live local, and aliases of a pristine library path are
supported. A certified `_G` read and a zero-argument `getfenv()` are neutral
statements as well, so a decoder that spells its library through the global
table folds inside a region; a `setfenv`, an `_ENV` binding, a metatable access
through the environment, an environment escape or a level-argument `getfenv`
still ends the region. A live local whose only definition is a global read is
replayed as that same read: no statement a checked region accepts assigns a
global, so a captured standard function such as `type`, `pairs` or
`getmetatable` stays in the live set instead of ending the fold. This recovers the common shape where an
inline bytecode interpreter or decoder runs before or after the script touches
`game`, `load` or another host dependency. A table may receive a metatable
built from literals and other fresh local constructors
(`setmetatable(t, { __index = proto })`); the replayed local keeps it. Reading it
back with `getmetatable(t)` on such a fresh table folds as well, because the
metatable is either absent or the literal one the region installed; a library
table, a table built elsewhere, or a metatable that would stay shared with
another live local refuses. A shared, captured, weak or non-literal metatable
refuses, because the suffix could observe the identity or an implicit metamethod
call. Each probe runs under the request's sandbox step budget, so raising
`max_steps` lets a heavier region fold and the verification profiles check it
under the same allowance.

Deterministic array builders fold too: `table.insert`, `table.remove`,
`table.move`, `rawset` and single-argument `table.sort` are executed when
their destination is a table the region itself declared, so a decoder that
fills an accumulator with `table.insert` or `rawset` collapses to its
resulting contents.

A local table that only ever receives validated pure closures (a handler table)
may be indexed and the entry called, either directly as `ops[k](...)` or
through a single-definition alias such as `local h = ops[k]; h(...)`. A
non-closure write or any plain-value use demotes the table, so no unproven
function can be reached through it. `goto` and labels inside the region execute
normally; only a jump that crosses the replacement boundary refuses the fold.
`assert(load(<literal source>))` is unwrapped to the loaded chunk when the
assert form is the one-argument global, so a decoder that wraps its dynamic load
in `assert` still folds.

A table reduction inside the region is admitted only under the same
order-independence proof whole-program evaluation uses: one accumulator, one
commutative and associative operation, a confined subject and a runtime
certificate after the probe. The loop may use `pairs`, `next` or Luau
generalized iteration. In Lua the certificate is an `Int` final value; in Luau
it is the monotone exact non-negative write history described above. Any write
that is not an exact non-negative integer, any decrease and any later invalid
value permanently invalidates that witness, so a float entry or another
uncertified loop leaves the region intact. A construction loop that fills a
fresh local table from a literal seed table runs under the same shape proof as
whole-program evaluation, including the distinct-value inverse-map form: every
iteration writes one distinct key from a value that depends only on the entry,
so the final mapping is the same in every iteration order. The filled table may
be read or written by index after the region, but a bare use other than the
final main-chunk return refuses the fold.

Limit: a region ends before the first statement that writes a global or a
library, reads an unknown global, calls `getmetatable` or a `setmetatable`
whose target is not fresh or whose metatable is not built only from literals,
iterates with anything but `ipairs` (or a single-definition alias) over a
compile-time array, `string.gmatch` over a provably string subject, a certified
order-independent table reduction over a confined local table, or a certified
construction loop over a fresh local table, mutates
a table it did not create, reads varargs, passes a closure to an unknown
function, leaves a closure or a shared table live, or jumps across the
replacement boundary. A host read is neutral only when its result is discarded
or stored in a local the region never reads. Replay is refused when it would
produce more lines than the program has expressions. A region that errors,
times out, reports an unsupported feature or depends on simulation is kept. A
fully closed chunk is left to whole-program evaluation. The result is still
checked by the differential verifier, so a wrong serialisation falls back to the
faithful reprint.

### Dynamic text chunk execution - partial

`load` and `loadstring` compile UTF-8 source text into a lazy chunk that runs in
the same sandbox. `load` accepts a source string, a number or a reader function;
the reader is called until it returns nil or an empty string and its pieces are
concatenated, like Lua's `generic_reader`. The `mode` argument is honoured
(`t`/`b`, default `bt`) and `load(chunk, name, mode, env)` installs a table as
the chunk's environment. Without a fourth argument `load` uses the global
environment, exactly as Lua 5.2+ does, not the caller's custom environment;
`loadstring` follows Lua 5.1 and Luau and uses the thread environment, which
`setfenv(0, t)` replaces. A chunk whose environment is the root table resolves
it when it is called, so a chunk kept alive by a script closure does not pin the
interpreter's tables after the run; an explicit environment table is a strong
reference, exactly as Lua keeps its `_ENV`.

`string.dump(f)` serialises a Lua closure into an opaque chunk that `load`
accepts back. The sandbox has no bytecode compiler, so the chunk is a synthetic
Lua 5.4 header plus a prototype handle local to the run rather than reference
bytecode: it starts with the escape byte an integrity check expects, is stable
for one prototype within a run, and distinct prototypes serialise differently.
A restored closure starts with fresh upvalues and, as in Lua 5.2+, the
environment argument (the global environment by default; the thread
environment for `loadstring`) applies.

Limit: a custom environment must be a table; an explicit nil environment is
modelled as a nil `_ENV`, so a global access raises. A root-chunk position is
reported only when the host supplied a chunk name (the CLI and verification
do); a library caller that leaves it unset keeps the historical unprefixed
value. A foreign binary chunk is refused after the mode check, a dumped function
cannot be loaded with an explicit nil environment, and `loadfile` and `dofile`
are refused. At most 64 distinct chunks are compiled per run; loaded-call
nesting is bounded by that budget and the sandbox stack depth.

### Loaded-code reconstruction - partial

When deterministic rewriting leaves a `load` or `loadstring` call unresolved,
the runtime probe executes the original in the sandbox and records the text
chunks it builds. A non-zero loaded-code depth reconstructs each captured chunk
as its own program under the same rewrite and verification rules; a chunk that
is itself a loader is probed again, so a chain of loaders is followed one stage
per level. Each reconstruction is attached to its chunk in the report as a full
engine report with its own status, diagnostics, verification and, at a greater
depth, its own captured chunks. `game.PlaceId` and `game.GameId` can be set
for the probe and for differential verification, so a loader that branches on
the hosting place follows the path it would take in that game.

Limit: depth is capped at four stages below the input, and at most 16 chunks
are reconstructed in one request across every stage. A chunk whose captured
text is a prefix of a longer text is reported but not reconstructed, because
the missing tail could change the program; a chunk the sandbox refused to parse
is kept as text. Nested reconstructions are evidence with their own status and
are never injected into the parent output; the parent output remains the
verified reconstruction of the input alone.

### Per-function environments - partial

`getfenv` and `setfenv` execute against live closures instead of reporting an
unsupported feature. A closure inherits the environment of the function that
creates it, `setfenv(1, t)` replaces the calling function's globals and returns
that function, and `setfenv(0, t)` replaces the thread environment that C
functions resolve against. Stack levels count native call frames exactly like
the reference interpreter, so a `pcall(setfenv, 2, t)` targeted at the main
chunk behaves the same. Global reads and writes go through the active
environment, including `__index` chains, so the common
`setfenv(1, setmetatable({}, {__index = _G}))` sandbox pattern runs and
verifies.

Lua 5.2+ `_ENV` is modelled as a lexical binding, not as a global. An explicit
`local _ENV = t` redirects every unqualified free name in its scope to `t.name`,
nested closures capture that variable like any other upvalue, and a read of
`_ENV` yields the active environment table. A write to the *implicit* upvalue
(`_ENV = t` with no visible `_ENV` binding) allocates a chunk-level cell that
every free name resolves through, so closures created before the write observe
the new table, exactly as the reference compiler compiles them. A loaded chunk
owns its `_ENV` as a genuine upvalue: rebinding it persists across calls and
every closure the chunk returns shares the same cell.

Limit: Luau has no implicit `_ENV`, so there the name remains an ordinary
variable. A Lua target therefore renames a Luau `_ENV` binding and prints a
Luau global of that name as `_ENV._ENV`, so neither a declaration nor a store
becomes an environment rebinding; a Lua source keeps its load-bearing spelling.
Changing the environment of a C function is refused with the same contract as
Luau.

### Flattened dispatch reconstruction - partial

While/if, repeat/until and backward-goto state machines driven by a literal
program counter are traced and rebuilt as straight-line code when the trace is
unambiguous, including a `while true` loop whose exit test trails the branch
chain. A two-variable form tests a control flag in the loop condition while the
state lives in another local (`while alive do ... alive = false ... end`): the
trailing falsy store ends the trace, and the flag is removed with the loop when
it is read only by the condition. A state may also be stored as an offset from
an invariant local (`local base = c[22] - 65371; local state = 24 + base;
while state ~= 26 + base do ... end`), including when the initialisation is one
slot of a declaration or assignment that binds several variables (`local
state, counter = 24 + base, 0`), as a flattened helper usually keeps its
counters beside the state: when the base is a single local that is neither
written inside the loop nor captured, every use of the state is a comparison
with `base + k` (or `k + base`, `base - k`) or a whole-variable store of such
an expression, the state is neither captured nor read after the loop, and an
initialising assignment does not store to the base it reads, the loop is
rebased to absolute states and recovered normally. The
state may be an integer, string, boolean
or nil scalar local (including a truthiness test such as `while state do`), or
a literal cell of a
fresh local table read through a snapshot local, tested directly in the
conditions, or used as the loop's exit test. A next state may be a literal, a
closed expression over the current state (arithmetic, bitwise, shift,
comparison and `and`/`or` are folded by the exact evaluator), a copy of another
proven-constant cell, a cell of a fresh literal transition map such as
`state = next[state]` (a missing key yields `nil`, which ends a truthiness
loop), a shared update kept after the branch chain, a default `else` arm that
stores a next state (evaluated against the state the trace reaches it with), or
a call to a closure that matches its first parameter against literal states and
returns a literal state. That helper may be pure, so its call is folded away, or
it may do real work on the way, such as writing a captured local or calling a
library function; the call is then kept with the literal state as its first
argument (every other argument is preserved verbatim once it is proven not to
read the state), runs in the same iteration position as before, and the trace
follows the literal it returns. The helper itself may be a second literal dispatcher: a
`while true` branch chain that returns a literal, a loop that rewrites its
parameter through a literal branch chain until a literal exit test holds and then
returns that parameter, or the same loop reading a fresh local literal
transition map (`s = next_state[s]`). A transition map written as a fresh
literal table of single-return helpers indexed by the state and called with
it (`s = step[s](s)`) resolves the same way when the table has one
construction, one read and no index write, and every entry reads only its
parameter and returns a literal. A single dispatch branch with a
terminating default is also recovered, an arm whose last statement is a
nested `if`/`elseif` chain that stores a next state on every path is traced
path by path and emitted as nested branches when every leaf leaves the
enclosing function (a leaf that breaks keeps the loop), an arm that leaves
the loop with a
`goto` to a label directly after it is treated like a `break` exit (a jump
that lands anywhere else keeps the loop), a default arm that falls through to the
shared update continues the trace as one more handler, and a default arm that
stores a literal next state is traced as the last handler. A dispatch table of
single-use closures is linearised in place, including one installed into a
literal-key field of a fresh local table whose only other mention is the
dispatcher; a handler may end by assigning the state or by returning the next
state, optionally computed from its state argument, and redundant nested guards
on a proven state are resolved into their enclosing branch. A handler body or default arm may read the state as a value
or a table key; every read is replaced with the literal state the trace reached
that arm with. A dispatcher may also reach its arms through a
binary-search tree of ordered comparisons (`<`, `<=`, `>`, `>=`) instead of one
equality test per state, which is how a compiled switch is often lowered; the
tree is evaluated against the traced state and only the selected leaf is
emitted. A leaf may end by returning from the enclosing function instead of
storing a next state; the return is emitted and the trace stops. It may also
leave through a trailing `if`/`elseif` chain whose every branch returns: the
branch is kept where it ran and the trace stops, because no path can store a
next state. A branch that breaks still keeps the loop. A guarded
early `return` before the arm's state store is emitted in place too: it leaves
the same enclosing function the loop did, and a read of the state inside it is
replaced with the literal the visit carried. A scalar
dispatcher uses the same selector, and its initial value may be one target of a
declaration that also defines unrelated locals (`local marker, state, name =
"m", 3, "n"`): the seed is taken from the state's own position, and a target
fed by a call, a table or another variable is never assumed. An arm's state
update may share its multiple assignment with other targets (`pc, x = next,
value`): the state target is consumed and the remaining assignment is emitted
at the same position, inside the wrapper it was written in, with a read of the
state replaced by the visit's value. The update may then only read the state (or
its snapshot), because it is resolved after that assignment. A statement before
the tree runs once per iteration and is emitted once per visited state.

A trailing `if` whose paths all store the same literal next state is reduced to
the conditional effect it still performs, and the trace continues with that
state. The branches keep their work, a branch that held only its store is
dropped, and an `else`-only branch is emitted behind the negated condition.
When both branches hold only the store, the arm is kept, because the condition
may call a function or raise. When the two paths store different states, both
are followed through the dispatch tree: the branch is emitted once, each side
keeps the arms it visits, the first state the second path also reaches becomes
the merge that continues after the branch, and a fork where both paths leave
the loop is accepted. When the paths leave at one state the state is written
back after the block if a later read observes it; when they leave at different
states each side writes its own value, or nothing when nothing reads the state
after the loop. A fork met while following a path may split the same way: each
nested side writes its own value, and the enclosing path ends where the branch
ends. A nested state choice traces each leaf through its arm: a leaf may
return, or stop at the loop exit or by a break, in which case its branch writes
the state it stopped at when a later read observes it; a fork met inside a leaf
splits the same way and ends the leaf. A `while true` body
whose first statement is the exit guard
(`if pc == 0 then break end`) is traced as a header test, because the guard runs
before the dispatch. The same guard after the dispatch is the loop control
instead: it is cut before the dispatch region is read, and its exit test is
applied to the state every visit and every fork side stores, so a guarded
dispatcher with a forked update or a range switch collapses like an ordinary
one. Either fork target may
be an effect helper call: the call stays inside the selected branch, after that
branch's effects and before the target arm, with its state argument replaced by
the visit's literal, and the trace continues from the literal it returns. A path
may meet a second fork: it is traced the same way and emitted as a nested
branch, the state it reaches continues the trace, and a nested fork whose sides
leave at different states ends the path like any other split exit. One side of a fork may
instead return from the enclosing function: the return stays on its side of the
branch after that side's effects, with every state read replaced by the visit's
literal, and the trace continues from the state the other side stores. A
trailing `state = cond and A or B` assignment is the same fork when `A` is a
truthy literal and `B` is closed; the condition is evaluated once in the
branch header.

A fork whose one side returns to the fork's own state is the dispatcher's
cycle: the repeating side becomes the body of a `while` loop, the fork
condition becomes its header, and the leaving side is emitted after the loop.
The cycle is not unrolled, so a bound computed at run time keeps its run-time
test and a counter read inside the lap keeps its per-lap value. This works for
a scalar state and for a table-cell state, whose back-edge store disappears
with the flattened tree. A fork whose one side returns from the function is a
`while true` whose only exit is that return; when its storing side re-enters
the fork the whole dispatcher becomes the loop, with the per-lap payload work
kept and every state store dropped. A `local` declared in the repeated visit
is hoisted before the loop and both copies become assignments, so the loop
header, the repeating effects and the exit all observe the one cell the MIR
keeps. A captured local, a `_ENV` binding and a declaration in a nested block
keep the dispatcher, because printed Lua cannot share those bindings safely.
A fork whose both sides repeat the same state keeps the dispatcher.
A fork met while following a path may also be a cycle: a side that stores the
state the fork was met in re-enters that same arm, so the arm and its test are
rebuilt as a loop in the position the path reached it. With no effects on
either side the loop is a `repeat ... until`; otherwise each effect stays on
its own path inside a `while true`, and the other side's target arm continues
after the loop. A side that instead jumps through a fixed chain of other arms
until it returns to the fork's state rebuilds the chain as the lap and prints
the visit at the end of the body; the leaving side's effects, its chain and its
return run after the loop. A chain that meets another fork keeps the dispatcher.
A fork side may also store a state the trace visited earlier:
the visits between that state and the fork then form the lap of a recovered
loop. The region is moved, not reprinted, so a declaration in it is still made
once per lap; a lap that declares a captured or nested local keeps the binding
it had in the original visit instead of refusing the cycle for a hoist. This
also rebuilds a `repeat ... until` dispatcher, which the reprinting cycle
reader refuses, in the same order. With no effects on either side the lap is a
`repeat ... until`; otherwise the leaving side's effects run before the break
and the repeating side's effects close the lap inside a `while true`. The
loop exits at the leaving side's state and the trace continues from there. A cycle that closes after a branch or another cycle was
emitted, or whose stored state the loop already exits at, still keeps the
dispatcher. A top-level
declaration in the arm that would become the loop body is hoisted before the
loop and assigned on every lap, so a binding the statement before the tree
declared keeps its scope for a later arm; a captured, nested or `_ENV`
declaration keeps the dispatcher, as does a path that merges into the
enclosing trace after a hoist, where the binding would be out of scope.

Two recovered loops may share one scalar state or state table: reads are
accounted per loop, and a dispatcher whose final state is observed afterwards
writes that state back after the recovered block.

Limit: requires a finite, statically traceable transition set. A transition
table that is captured, mutated, written after its constructor or observed
outside the consumed update is refused, as are jumps, a guarded `break`,
`goto` or label inside an arm,
data-dependent dispatch, a control flag that is read by an arm, captured by a
closure or stored anywhere but as the trailing falsy statement of its block,
and a binary-search arm test whose state or bound is not an integer. An
affine state is preserved when its base is written inside the loop or by the
assignment that initialises the state, when the state is read after the loop or
used as a value, or when the loop contains a jump that could re-enter it
without the initialisation. A pure transition helper with an extra parameter, a non-literal
comparison or a conditional or computed return is preserved, as is a helper loop
that contains a missing branch or map key, a cycle or a non-literal exit test, a
helper that captures the dispatcher state, an effect helper argument that would
read the dispatcher state or the state cell after the loop is removed, an
update that does not fold for the state the trace reaches, a resolved guard
whose update reads a local it declares, and a handler closure that is also
called outside the dispatcher. A fork is preserved when a path closes a cycle
that never returns to the state the fork was met in, when the chain back to that
state meets another fork, when the cycle closes after a branch or another cycle
was already emitted, when the loop already exits at the stored state, when the
arm that would become the loop declares a captured, nested or
`_ENV` local, when a hoisted arm's path merges into the enclosing trace, or when
a returning side writes the state, jumps out of the recovered region or contains
another return. A fork path is also preserved when it reaches a returning fork
whose storing side re-enters a state the enclosing trace emitted, and a side that
stores no state but contains a call is preserved because the call could write
the state through an upvalue.
A handler table that mixes state-assignment and return-form
handlers is preserved. A field-installed handler table is preserved when the
install is conditional or repeated, when the root is aliased, escaped or
non-empty, when the field key is computed, or when a handler mentions the root.

### Pure standard-library call folding - partial

A call to a whitelisted pure member of `string`, `table`, `math`, `bit32` or
`utf8` is executed in the sandbox when every argument is a literal, a fully
literal table, or a pure Lua closure. This folds `table.concat` over a literal
array, `string.gsub` with a literal replacement map or a pure function
callback, and chains of `string.find`, `byte`, `char` and `sub`. A callback
passes the same capture and purity proof as a decoder; its literal captures and
pristine library aliases are bound in a fresh root frame, and it may call the
sandbox's own standard library.

`tonumber` reads its text with the sandbox's grammar for the detected dialect.
A Lua chunk uses Lua's numeral grammar: a hexadecimal float stays a float, text
that is not a numeral folds to `nil`, and Rust-only spellings (`"nan"`,
`"inf"`) are not numerals. A Luau chunk uses the C grammar the reference
delegates to: `inf`, `infinity` and `nan` (with an optional parenthesised
payload) are numbers in any case, hexadecimal floats are accepted, and an
explicit base ten reads through that grammar while any other base accumulates
unsigned digits into a double, accepting the `0x` prefix for base sixteen and
stringifying a numeric first argument first. `math.fmod` keeps the reference's
two overloads: two integer operands produce an integer (with an error on an
integer zero divisor and the `-1` overflow special case), while a float operand
takes the double form. A fold whose result is NaN keeps the original call:
`math.sqrt(-1)`, `x ^ 0.5` of a negative base and `math.fmod` with a float zero
divisor are evaluated by the sandbox at run time, because the printer has no
NaN spelling that survives a parse/print round trip.

A hexadecimal literal and the Lua `tonumber` convert a hexadecimal float the
way Lua 5.4's `lua_strx2number` does: at most 30 significant digits are
accumulated in a `double`, every further digit and the fraction move the binary
exponent, and the value is scaled once. The reference's conversion is not
always the correctly rounded value (a 34-digit literal loses its tail), but it
is the oracle, so `0x2p-1075` is the minimum positive subnormal and
`0x2p-1075 == 0x1p-1074` holds. Luau is a different grammar: its source
rejects a hexadecimal float, and its `tonumber` converts one to the correctly
rounded value, as the reference's own parser does. `math.log(x, 2)` similarly
reproduces the reference's own expression for the platform: Windows Lua is
compiled with `LUA_USE_C89`, so it is `log(x)/log(2)` (one ulp from the C
`log2` for inputs such as 10), while the other platforms keep the `log2`
shortcut. Luau carries no C89 configuration and keeps `log2` on every
platform, including Windows; both dialects take `log10` for base ten.

Limit: only members proven independent of time, randomness, table iteration
order, object identity, output and mutation. Buffer functions are excluded
because their arguments are non-primitive, and a library result that is not
primitive is never folded. A callback must not capture runtime state or write
globals, and any closure it creates must itself be used only as a synchronous
callback.

### VM interpretation recovery - partial

A self-contained interpreter that decodes a byte string and returns a primitive
is executed in the sandbox by whole-program evaluation and replaced by that
primitive, without knowing its instruction set. The randomized suite builds
programs for a random opcode map and embeds them in while, repeat, table-cell,
handler-table, nested-function and reverse-slot shapes. Interpreters whose
result is a table, a closure or a runtime-dependent value are preserved
unchanged. Lifting a bounded dispatch loop over a literal stream to readable
source is the separate `vm-lifting` capability; a second half of the same
suite disables the whole-chunk folds and requires that lift alone to remove the
loop and reproduce the generated result.

Limit: requires a closed, deterministic chunk with a primitive result. A VM whose
opcodes stay encoded behind runtime input, that writes globals, or whose decoded
payload is loaded and then reaches the host environment is not reconstructed; the
decoded payload itself is recovered as a literal when the decoder call can be
folded.

### VM handler summary expansion - partial

A call such as `vm:step(state)` whose method is a closure field of a literal
dispatch table is replaced by a copy of the handler body, with `self` bound
through a named local, every argument evaluated once in order into fresh
temporaries, every missing parameter bound to nil and every return adjusted to
the call site. A handler key may be a name, a literal integer or any other
literal key, including the consecutive integer keys Lua assigns to positional
constructor entries, so an opcode vector such as `ops[op](vm)` is expanded once
unrolling has made the key literal; `ops[1] = function(vm) ... end` stores
immediately after the declaration are collected too. A plain call that reads
such a handler key and passes the same stable table as its explicit first
argument, `vm.step(vm, state)`, is the same dispatch and is expanded the same
way. A plain call whose first argument is another expression, `vm.step(other,
state)`, binds that expression as the handler's first parameter and copies the
body verbatim, so a nested self call stays dynamic; the call also cancels the
self proof, because a body rewritten against one table must never be reached
with another. A plain call that reads the key without passing the table,
`ops[1](vm)`, binds every parameter from the first explicit argument instead of
binding the receiver, and copies a direct return site verbatim because the
self-based arity proof does not apply to that call.

A dispatch call in callee position, `(vm:step(...))(...)` or the
unparenthesised `vm:step(...)(...)`, is expanded too when it is the single
value of a local declaration, a plain variable assignment, an expression
statement or a return. A callee is evaluated before the argument list, so the
handler body is emitted before the statement and the statement invokes the local
that holds its one result; the outer arguments, and any value after the first,
still see the handler's effects in the original order. The callee consumes
exactly one value, so a handler that returns several values is truncated there
exactly as the call truncated it. An assignment target prefix is evaluated
before the value, so only a plain variable target is accepted; a dispatch call
in an argument, operand, table-field or multi-value position keeps its call. A table whose final
positional entry is a call or a vararg is refused, because its expansion can
overwrite explicit keys after the modelled list position. A local table must have a single definition and is never assigned,
returned, passed to a call or stored in another table; it may be captured by a
closure only when the module uses no environment or debug introspection and
never indexes `_G` or `_ENV`, because `_G.debug`, `_ENV.debug`,
`_G.getfenv`, `_G.setfenv` and `debug.upvaluejoin` or `debug.setupvalue`
could otherwise rebind the upvalue cell without a visible write. An anonymous
`setmetatable({...}, {}):method()` receiver seeds the table for self calls
inside the handler. A table declared empty may take its handlers from
consecutive `t.name = function(...) ... end` stores immediately after the
declaration, which is what `function t:name() end` lowers to; those stores
must precede every use, the enclosing function may contain no goto or label,
and any other write to a handler name refuses the table. A field value may name
a local variable whose only write is a closure literal, so a table filled from
named functions (`local function step(...) ... end; vm.step = step`) is
recognised too; a parameter, a second write or a non-closure value leaves the
field unknown. Every handler field must stay the same closure, and a
handler is copied only when it has no goto or label,
except that a `continue` is always allowed (it binds to a loop inside the body,
so it cannot skip the tail return) and a goto or label is allowed when the body
has exactly one return as its last root statement and every copied label is
renamed with a module-fresh name, so no jump can bypass the return or collide
with a caller label; references an upvalue only when the same binding is visible at the call
site, including a parameter or root-block local of an enclosing function that
the call-site function does not itself use (and, for an `_ENV` upvalue, when it
is the innermost visible environment binding), never assigns `self`, never lets `self` escape, and calls only
handlers of the same table that are themselves proven not to leak `self`. A
closure created by the handler body is copied with its own frame: its own
variables are cloned, a reference to a handler local follows the copy, and an
enclosing binding must be visible at the call site; a closure that captures the
receiver refuses the handler. A
handler body may contain loops: every `return` writes an internal result flag,
and a check after each copied loop leaves the enclosing loops, so an early
return from a nested loop ends the body exactly where the original function
ended. A handler whose body has exactly one return at its last root statement
is copied without the once-only wrapper and result flag, because no branch can
leave the body early. Every round rebuilds each function's upvalue list from
the bindings its rewritten body still names, in first-reference order, so a
copied handler that removes the last use of a binding cannot leave a dead
table marked as captured. A copied body is rewritten again with its new self
binding, so a
handler-to-handler chain is followed; a depth bound and the global site budget
stop a mutual pair and leave the call that reaches the bound as written. At a direct
`return vm:step(...)` site every return of the handler is distributed to the
caller: when every path returns the same number of values, inferred across
handler-to-handler calls, the returns are folded into one result list;
otherwise the body is copied verbatim, because each copied return then returns
from the caller exactly as the call did after the handler returned, including a
fall-through that yields no values. A truncated `(vm:step(...))` site still
requires one proven value. A vararg handler is copied when the call site
supplies a fixed number of extra arguments: each is bound to a temporary and
replaces `...`, with Lua's expansion rule, so a trailing `...` expands and any
other position keeps the first value. Parameter and self locals keep their source
names, and a handler global whose
name is shadowed by a caller local refuses the site, so errors and global reads
stay identical.

Limit: the whole table is refused when a handler key is read as a value,
written through a handler key, or selected by a computed key, when the table is
assigned, returned, passed to a call or used as an unknown method receiver,
when it is
captured in a module that uses environment or debug introspection or indexes
`_G` or `_ENV`, and when any
handler can change a handler field or let `self` escape. A handler is not
copied when a closure it creates captures the receiver or a binding the call
site cannot resolve, when a goto/label lies outside the one-tail-return shape,
when it references an
upvalue that is not visible at the call site, reads an `_ENV` binding other
than the innermost visible one, uses a free global while a lexical `_ENV` is
visible at the call site, uses an unknown self method, calls a handler with a
first argument other than the table, reads a handler field,
indexes `self` dynamically, calls `error` with a level other than 0 or 1, or
uses a global in a module that can change an environment. A `setmetatable`-based table additionally
needs a provably standard `setmetatable` and an untouched environment. The
summary exposes the handler body; it does not decode an instruction set.
Specialising a bounded literal dispatch loop is the separate `vm-lifting`
capability. A vararg handler is
also kept at a call site whose trailing argument expands to a variable number
of values, and a vararg handler without a named first parameter is never
copied because the receiver arrives through `...` and the self-safety scan
cannot follow it. A
dispatch call in callee position is only expanded when the statement has exactly
one value and, for an assignment, every target is a plain variable.

### VM instruction lifting - partial

A bounded dispatch loop over a literal byte stream is specialised into the arms it
actually executes, without knowing its instruction set. The proof requires a
counter that is either a local integer declared in the same block before the
loop or one literal-key cell of a single-definition literal table
(`local st = {1}; while st[1] <= #code`). A cell shape copies the cell to a
loop-local that the read, the conditions and the advance use. It further
requires a literal integer bound such as `#code` on a literal string, a body
that is exactly that read followed by one dispatch chain, a read that folds to a
literal for every executed instruction, conditions that are closed literal
tests, and arms that each end in exactly one counter advance, a `break` or a
`return`. The comparison may bound an increasing counter above (`pc <= #code`)
or a decreasing one below (`state > 0`); the simulation walks the counter value
by value in either direction. The bound may also be tested inside the body of a
`while true` loop instead of a condition-first loop, in two shapes: a leading
guard (`if pc > #code then break end` at the top, before the rest of the body)
or one test that chooses between the dispatch and the exit
(`if pc <= #code then <dispatch> else return end`, or the mirrored
`if pc > #code then return else <dispatch> end`). The test runs before every
iteration in every spelling, must be the first statement of the body, must
compare the counter directly with a literal, and the chosen exit arm must be
exactly one `break` or `return`. A `repeat ... until <exit>` loop carries the
same bound in its trailing test; because it runs the body before that test, the
exit comparison is negated and the lift also proves the initial counter lies in
the continuation range, so the first iteration the trace emits really runs.
A numeric `for pc = 1, #code, 4 do ... end` states the bound, the step and the
advance in its header; once the start, limit and step are literal integers the
lift reconstructs the condition (`<=` for a positive step, `>=` for a negative
one) and the implicit advance, and emits the selected arms without a counter
store because the loop variable is not visible after the loop. A non-integral,
non-finite or overflowing bound refuses, as does a zero step or a loop variable
that is captured or written inside the body.
A cell table may not escape, every
index through it must name a literal key, and every write to the cell must be
one of the terminal advances.

The opcode stream may itself be a literal table in the loop's own block
(`local code = {2, 1, 0}; local op = code[pc]`), either directly or as a field
reached from one through literal keys (`local vm = { code = {...} };
local op = vm.code[pc]`). It is accepted only when the root has a single
declaration and is never rebound or written through any index, when every table
on the path is a constructor whose keys and values are literals or further such
constructors and whose keys do not repeat, when every table on the path is used
only as an index base or a `#` operand and never as a value, and when a
`#stream` bound names a dense array; a read at a key that folds to a literal
becomes the stored value, or nil when the constructor does not hold that key,
and `#stream` becomes its border. A computed-key read escapes the table fields
it could select, so an alias of one of them keeps the loop; such a dropped
field stays a table read and never folds to nil. A written, aliased,
sparse or repeated-key stream stays a table and the loop is left as written.

The opcode may also be produced by one pure local decoder of the element
(`local function dec(x) return (x * 7 + 3) % 4 end; local op = dec(code[pc])`).
A decoder is accepted only when its name is a `local` declaration whose single
write is the closure, the closure captures only proven literal locals, is not
vararg, and creates no nested closure. A captured cell is substituted by its
literal only when the whole module proves the cell has one write and that write
is a literal, so a key written by a later statement or by another closure is
refused. A straight-line body of `local` declarations followed by one `return`
of one expression folds through the constant evaluator's closed domain
(arithmetic and the deterministic library whitelist) when every argument and
every declared value folds. Any other body is accepted only when a purity proof
shows it cannot read or write anything outside its literal arguments and the
tables it builds: no unknown global, no mutating or nondeterministic library
call, no metatable read, no write to an outer binding or a global, and no index
store through a table the body did not build. Such a body runs in the MIR
interpreter with its literal arguments and captured literals bound, so a loop,
a store or a branch folds too; a run that does not complete with one primitive
return, records a simulation note or exhausts the shared step budget refuses
and leaves the loop. The opcode read, every dispatch condition and the counter
advance are evaluated away through the decoder, while a decoder call in a
copied arm stays a call.

The counter is a Lua integer or, in Luau, an integral number exactly
representable as one. The dispatch may also be a literal handler table: the
selected local is read from a table whose one constructor (or an empty
constructor followed by consecutive literal-key closure stores) is proven,
whose variable is referenced nowhere else in the module beyond that
construction and the one dynamic read, and whose optional
`if not handler then error(...) end` guard is removed because every executed
key is proven present. A constructor that repeats a key is refused because Lua
leaves the final field implementation-defined. Each handler is copied into the
arm its opcode selects, and its single-return expression becomes the next
counter value when it folds to a literal; a returned local is followed to the
single declaration that writes it, so a handler that advances through a
temporary still folds. A handler that creates a closure, writes the counter,
opcode, stream or a global is refused. The selected arm is copied, its counter and
opcode reads are replaced by that iteration's literals, the counter is left at
the value the original loop would produce, and the later constant and table
passes fold the register effects the arms expose. The instruction set is never
named and no opcode map is assumed.

A `break` exit is the loop's own termination: the copied arms fall through to
whatever followed the loop. A `return` exit leaves the enclosing function, so
the lift re-emits the same `return` after the copied arms when the counter
leaves its range. A loop that returns on every path it simulates (through its
exit arm or through one of its arms) always leaves the function, so the
statements after it are unreachable and the lift drops them, because a
`return` has to be the last statement of its block.
A dispatch may also pay for one shared advance after it instead of one per arm
(`while pc <= #code do ... if op < 3 then ... else ... end; pc = pc + 1 end`).
Every reached leaf of the tree is emitted with the shared tail appended, and a
leaf that ends in `break` or `return` skips the tail, exactly like the
original iteration. The tree may nest: a block whose only statement is another
`if` is a further test, and branches are tried in source order, so the leaf the
interpreter reaches is the one emitted. A `while true` loop may combine this
with any exit spelling, and the trace ends at the first leaf that breaks or
returns. A leaf that writes the counter, the stream, the opcode or any variable
a test or the read depends on is refused, and so is a tail statement that does
the same. The tail may hold further statements before the advance; each is
copied after every falling leaf and runs once per iteration, like the original.
Limit: the counter, its
cell, the stream and the handler table must be same-function locals that stay
immutable inside the loop, and the
executed instruction count is capped at 512 with at most 4096 emitted
statements. A cell counter whose table escapes or is written outside the
terminal advances, a handler table that escapes, is reassigned, repeats a
constructor key or has any reference beyond its construction and the one
dispatch read, a handler whose returned next counter does not fold to a
literal, a runtime-dependent opcode read or stream, an arm with an unmodelled
jump, or a loop that would exceed the instruction cap stays a loop. A guarded
loop whose test is not the first statement, whose exit arm is not exactly one
`break` or `return` (a statement before the jump would run in a position the
original never executes) or that combines its comparison with another condition
stays a loop. A module that mentions dynamic compilation or loading, a module
loader, a primitive metatable or environment introspection is never lifted, and
neither is a function that contains a goto or a label. The result is still
differentially verified.

### Pure helper inlining - partial

Locally bound closures whose body is a single return expression, that are never
reassigned and not captured, are inlined at their call sites when evaluation
order allows it. A helper that returns several expressions is inlined at a
truncating site, such as a single assignment target, an operand or a
parenthesised call, provided every dropped return is a pure read that cannot
raise. A closure invoked in place is the expression its body returns when the
body is exactly one return with no parameters and no vararg: the expression
moves to the call site, capturing closures read the same bindings there, the
evaluation order is unchanged and the number of values is preserved. When every
parameter occurs at most once across the whole return list,
the complete list is also spliced into an expanding position: a trailing
assignment target list, a return list, a call's final argument, a trailing table
list field or a generic-for expression list. Every returned expression is then
preserved, including one that can raise. Only the final spliced expression
keeps the expanding adjustment, so a nested multi-return helper call is not
silently truncated. An argument is only moved into the body when it is a
literal, a closure, a table of those or a local that no closure writes, so no
expression in the body can change the value between the call and its
substituted use. A
local initialised from a literal-key field of a local table is resolved to the
stored closure, and a direct `t.field(args)` call folds through it, when the
field is a closure installed by the constructor or by the consecutive
single-target stores directly after the declaration, the table has one
definition and is never captured or used as a value, every other use is a
literal-key read, and no goto or label can enter the store prefix.

### Structural simplification - supported

Constant branches and `repeat` blocks whose test is always true are folded,
empty `if` statements without a reachable effect are dropped, redundant
truncation is removed, and algebraic identities are applied only when the
operand is already a numeric literal, because in Lua they also perform a type
conversion. A `goto` that lands on the next label and a label no remaining
jump reaches are removed, and a loop written as a label with a conditional
back edge becomes a `while` when its control transfers exactly match.

A counted `while` loop becomes a numeric `for`: when a block-local counter is
bound to an integer literal before the loop (statements in between may not
read or write the counter, and a `goto` or label at their own level refuses
because a jump from before the start store could otherwise enter the loop),
the condition is `counter <= limit` or `counter >= limit` with an integer
literal limit, and the body ends in exactly one `counter = counter + step`
or `counter = counter - step` with a nonzero integer literal step facing the
condition, the loop is emitted as `for counter = start, limit[, step] do ...
end`. The body may return, break or read the counter, so the rewrite covers
bounded decode loops that unrolling refuses because of an early return. It is
refused when a closure captures the counter, the body writes it anywhere else,
the body contains `continue`, `goto` or a label, another statement in the
block reads or writes it, the condition of an enclosing `repeat` reads it,
the start store assigns it in more than one target slot, the step is not a
nonzero pure integer literal or moves away from the bound, or the declaration
or initializer cannot be split without moving a value. The range must also
advance without wrapping in both forms: the limit plus one advance must stay
representable, so a Lua limit of `i64::MAX` with step one is refused because
the `while` wraps and continues where the `for` stops, and a Luau start,
limit or step outside `[-2^53, 2^53 - 1]` is refused because every value the
rewrite emits is an exact double. A Lua float counter
is never converted, because a `for` would change its integer/float identity;
an integral Luau numeral in that window is accepted because Luau has a single
number type, except a negative zero, whose sign an integer `0` would erase.

### Bounded loop unrolling - partial

A `for` loop whose start, limit and step are integer literals is emitted once
per iteration. The loop variable is replaced by the literal it would carry, so
constant propagation, table folding and decoder evaluation can resolve each
iteration. A `while` loop qualifies when its condition compares an induction
cell with a literal bound and the cell has a proven literal initial value in the
same block. The cell is a local or a literal field of a local table that is a
confined constructor: one constructor definition, every use a literal-key read
or write, and no escape to a call, return or closure. The field form unrolls
`while state.i < n do state.i = state.i + 1 ... end` as long as every index
through the table names a literal key and no statement replaces the table. A
`repeat/until` loop qualifies when its post-body condition tests the same kind
of cell; its body always runs once, exactly like Lua's post-body test. The body
must contain exactly one `v = v + step` update, which may sit before, after or
in the middle of the other statements; a `while true` body whose leading
statement is `if <counter bound> then break end` counts as the same loop. The
final counter value is preserved, including a final field value. A loop written
as a label with a trailing conditional back edge (`::top:: ... if <counter
bound> then goto top end`) unrolls under the same counter proof when the label
is defined and targeted exactly once in the function and the region between
them contains no other goto, label, return, break or nested loop; the body runs
at least once, exactly like the back edge it replaces.

The budget depends on the body. Any loop may expand up to 16 iterations. A body
that writes no global and only calls proven pure standard-library members is
local computation, the shape of a literal bytecode interpreter or a payload
builder, and may expand up to 512 iterations; such loops normally fold
completely. This exposes payloads built in a loop and literal-bytecode
interpreter loops, when whole-program evaluation is unavailable, for example
because the chunk reads host state.

Limit: refused when the loop variable is assigned anywhere else, a closure
captures the loop variable or a local declared by the body, a `goto` or label
occurs in the body, `break`/`continue` can leave the loop, the bound is
dynamic, or the trip count exceeds the applicable budget. A loop whose body
writes a global, calls an unknown closure, or calls a mutating or
environment-dependent library member is capped at 16 iterations so a compact
loop is not replaced by many observable side effects. A field cell additionally
requires that its table is a confined constructor: a captured table, a table
passed to a call, a computed-key write through the table, or a whole-table
replacement refuses the unroll.

### Literal gmatch iteration unrolling - partial

A `for ... in string.gmatch(subject, pattern)` loop is emitted once per match
when both arguments are literal strings and the chunk never replaced the
`string` library or one of its members. `string.gfind` is the same function. A
pattern without a capture binds the whole match; with captures, each capture
binds one loop variable, and a position capture binds its 1-based integer. An
empty match at the end of the previous match advances one byte, exactly like
the sandbox iterator, so the emitted sequence is the one the loop would have
visited.

Subject to the same 16/512 budget and statement cap as other unrolling, the
body may not contain a `goto` or label, a `break` or `continue` that leaves the
loop, or a closure that captures a loop variable. A pattern that does not
compile, an unclosed capture or an expansion beyond the statement cap refuses
the rewrite.

### Ordered ipairs iteration unrolling - partial

A `for ... in ipairs(array)` loop is emitted once per element when the array
is a direct literal constructor or a local with exactly one table-literal
definition that never escapes. The index and value variables are replaced by
the literals `ipairs` would produce, and each copy is wrapped so the value
binding has its own scope. Dense arrays only: iteration stops at the first nil,
matching `ipairs` itself.

The array must not be written through an index, reassigned, returned, passed to
unknown code or captured by a closure that can mutate it. The global
`ipairs` must not be replaced. A `break`, `continue` or `goto` that leaves the
loop refuses the rewrite, as does a closure that captures a loop variable. The
same 16/512 budget as other loop unrolling applies.

### Dead code and unused binding elimination - partial

Unreachable statements after returns, gotos and terminating branches are
removed; unused pure locals and pure expression statements are dropped. A fresh
literal table that is only written and never read is removed together with its
pure stores, including the residual stores left after flow-sensitive table
folding, plus a modelled `table.move`, `rawset` or `setmetatable` on it. A
discarded `setmetatable` on a fresh constructor is removed as well.

The reachability proof itself is occurrence-based and is shared with the
certificates that decide whether a fold is safe. A closure literal bound
directly to a local that no expression reads, or stored as the value of a field
no expression reads of a local table whose sole definition is a constructor
followed by a contiguous literal-key store prefix, is dead: its body cannot
run, so its global reads, writes, escapes and library mutation are not evidence
against a fold. A nested constructor in an unread field makes its own fields
unread as well. The walk starts at the main chunk, never enters a dead
occurrence and treats a function with no occurrence as dead, so a helper nested
inside a dead closure is dead too. Library knowledge, the root-environment
certificate, whole-program purity, closed-region neutrality, handler recovery,
VM lifting and constant propagation all skip a dead body.

Limit: statements with observable effects are never removed. A nil or NaN table
key, a metatable that may define `__newindex` or `__gc`, an unmodelled
mutation and an unproven environment all keep the setup. Deadness is a
permission to ignore a body, never a rewrite: a bare or dynamic-key use of the
table, a field written after the construction prefix, a table captured under
two names, a `goto` or label in the function, a closure reached from a live
body, a `debug` free name or literal string in a body that can run (which
covers `_G.debug` and `debug.getlocal`), and any environment access in a body
that can run -- a `_G`, `_ENV` or `getfenv` read, or a `setfenv`, `load`,
`loadstring` or `dofile` call -- keep the body live and every conservative
refusal, because a dynamically indexed environment can select `debug`. A
mention inside a body proven dead cannot run and is ignored. `debug.getlocal`
and `debug.getupvalue` can read a binding no expression reads; a `debug` name
assembled at run time is not recognised, and the sandbox models
`debug.getlocal` as unsupported, so that case is a documented limit.
Reachability for removal stays the conservative closure-value walk.

### Independent output verification - supported

Emitted source is reparsed, re-lowered, printed to a fixed point and executed
side by side with the input under deterministic profiles. A tabled result
compares by its rendered array and hash contents, its length border, its
read-only flag and its metatable's own contents; an identity-bearing key and a
function-valued field fall back to a coarse form, because those identities
cannot be equal across two runs.

Standard output is captured as exact bytes, so the interleaving of `print` and
`io.write` and a missing final newline are part of the compared observation. A
run that exceeds the 16 MiB output budget is inconclusive, never a match.

A verification run models an empty standard input for `io.read` and records
how many reads it served. Both sides must observe the same simulation labels
before the case counts as evidence, so a rewrite that adds or drops a read stays
inconclusive. Standard input is modelled because a program that probes the host
is otherwise untestable; reading a file or the network remains unsupported.

Limit: path-based evidence, not a formal proof. Non-terminating or
environment-dependent programs are reported as unverified. Each differential
run also stops after four seconds by default (request option `verify_case_ms`,
up to sixty seconds), so a heavy payload cannot stall verification.

Limit: the two dialects render numbers differently. Luau has one number type, so
it prints the double `41` as `41`; a Lua target has to spell that exact value
`41.0` to keep it a float and then prints `41.0`. A Luau chunk converted to Lua
therefore verifies only while the exercised paths do not print an integral
number: the spelling difference is real output under the target dialect, so the
rewrite is rejected and the input kept rather than accepted. A program that is
fully folded replays the input's own print text and is unaffected, and explicit
`string.format("%.14g", x)` renders identically in both dialects.

### Runtime environment log - supported

When tracing is enabled, the sandbox records function calls, global reads and
writes, table writes, standard-library calls, `print` output, yields and every
text chunk the program passes to `load`/`loadstring`, with the source line of the
operation. A global resolved through a table captured from `getfenv` is named
too, which is how a VM usually reaches the host environment. A table read that
produces nil is recorded with its key, and a failed run ends with an `error`
event, so a class the VM looked up through a copied environment table is named
even when that table is plain data at the MIR level. `BAKA run --trace
[summary|full]` prints the log, `POST /api/v1/run` with `options.trace` returns
it, and the workspace Runtime tab shows it. During reconstruction a bounded
probe runs only when the rewritten program still references a loader; the chunks
the original builds are reported as `dynamic` evidence without changing the
verified output, and the workspace can load one into the editor for an explicit
reconstruction.

Limit: the log is observation-only and bounded. At most 32 chunks are recorded
per run, a chunk larger than 64 KiB is kept as a prefix, and the event count is
capped by `trace_cap`. A captured chunk is never injected into the
reconstructed program automatically.

### Sandboxed Lua runtime - supported

A step- and memory-limited interpreter with Lua 5.1-5.4 libraries, Luau
buffers, vectors, coroutines, metatables and a deterministic Roblox simulation. Every
string shares one live metatable whose `__index` is the string library, so
`getmetatable("abc")`, members added to that table and `__metatable` protection
behave like Lua. Numbers, booleans, functions, threads and nil each share one
metatable too, and `debug.getmetatable`/`debug.setmetatable` read and replace
them without honouring a `__metatable` guard, so a metamethod installed on a
primitive type applies to every value of it exactly as in the reference
interpreter. Ordering comparisons prefer `__le` for `<=`/`>=` and fall back
to the swapped `__lt` comparison. Closures expose their real shared upvalue
cells through `debug.getupvalue`, `debug.setupvalue`, `debug.upvalueid` and
`debug.upvaluejoin`: a handle compares equal for the same cell, works as a
table key, and joining two closures shares subsequent writes. The four entry
points are part of the Lua surface only, as in the reference.

A call in tail position is a proper tail call, as in both reference
implementations: `return f(...)`, `return obj:m(...)` and a call of a table or
userdata whose `__call` handler is a closure of the same chunk evaluate the
callee, receiver and arguments in the caller, then replace the caller's frame
instead of nesting another one. A tail-recursive function therefore runs to
the step budget, while a call whose result the caller consumes still counts
against the call-depth limit. `return (f())` and a Luau `::` assertion lower to
a truncation wrapper and stay ordinary calls, because they keep exactly one
value. A tail call into another loaded chunk or a native function is entered
through the ordinary path, so it counts as one nested call rather than
replacing a frame.

The call-depth limit is the reference's catchable `stack overflow`, not a
fatal abort: a `pcall` or `xpcall` around the overflowing call receives the
error value with its `short_src:line:` prefix and the run continues with the
depth budget restored, while an uncaught overflow reports the run as a budget
limit. A run that reaches the limit records a simulated note, so compile-time
evaluation never folds a value that depended on the sandbox limit. A recursive
`coroutine.resume` chain stops with the reference `C stack overflow` the same
way.

Error values carry the reference position. A string raised by `error`,
`assert` or a failing operation is `short_src:line: text`; nil, false, a PUC
Lua number and a table keep their identity, exactly as `lua_error` only
prefixes a string. The `error` level counts C frames like `luaL_where`: level
one is the immediate caller, so `pcall(error, "x")` is unprefixed while level
two names the frame above `pcall`, and a level that lands on a C frame adds
nothing. Luau converts a positive-level number to text and words a non-string
`assert` message as an invalid argument. A runtime operation is positioned at
its failing line and a library argument error at the Lua caller of the native
function. Chunk identities follow `luaO_chunkid` in both dialects: a `@file`
name loses the marker and keeps its tail when long, a `=literal` keeps its
text, and plain source is bracketed as `[string "..."]`; the limit is 59 bytes
for Lua and 255 for Luau. A `load` or `loadstring` chunk carries its own name
and a syntax or lowering failure is reported with that name and line.
`debug.getinfo` and `debug.info` resolve a function against its own chunk and
source map and report the raw `source` beside the printable `short_src`;
a function value uses its definition line and a live frame its current line.
Differential verification pins only root-chunk lines to zero, because a rewrite
may move a statement, and keeps a loaded chunk's real line.

Limit: the root main chunk executes from its lowered body rather than a
closure value, so `debug.getinfo(1, "f")` and `debug.info(1, "f")` at the top
level report no function handle; every Lua frame entered through a call
carries one.

The library tables are shaped to the detected dialect. A Lua chunk receives the
Lua 5.1-5.4 union without any Luau-only member (`math.round`, `table.freeze`,
`string.split`, `debug.info`, `coroutine.finally`) or global (`typeof`,
`buffer`, `vector`, and the whole Roblox layer), while a Luau chunk receives the Luau
library without `io`, `package`, `load`, `loadfile`, `dofile`, the integer-only
math helpers or Lua's `debug` introspection. A Roblox chunk additionally gets
the Roblox `utf8` extensions (`utf8.graphemes`, `utf8.nfcnormalize`,
`utf8.nfdnormalize`); standalone Luau keeps the byte-oriented 5.4 set without
them. An undetected chunk keeps the
union, because it used no dialect-specific name to prove otherwise. Host I/O
entry points (`os.execute`, `os.remove`, `os.rename`, `os.setlocale`,
`os.tmpname`, `io.open`, `io.lines`, `io.popen`, `io.output`, `debug` hooks)
exist as functions that record an unsupported note, so probing the library
shape does not change the result but no host action is simulated. Integer
argument conversion also follows the dialect: Lua rejects a fractional position
and a `table.remove` outside `[0, size+1]`, while Luau truncates the
position, stores an out-of-range `table.insert` directly and returns no values
from an out-of-range `table.remove`.

The captured standard output is the exception: `io.write` and
`io.stdout:write` append the reference string and number text to one exact
byte stream, `:flush` succeeds and `:close` closes the handle for later
writes.

A Luau chunk's library tables are frozen, as in the reference sandbox:
`table.isfrozen(string)` is true for every library and for the shared string
metatable, a plain store, `rawset` or `setmetatable` through one raises
`attempt to modify a readonly table`, a second `table.freeze` raises
`invalid argument #1 to 'freeze' (table is already frozen)`, and `table.clone`
returns a writable shallow copy with the same metatable even when the source is
frozen. A protected metatable is never exposed: `table.freeze` and `table.clone`
raise `invalid argument #1 to 'freeze'` or `'clone'` with
`(table has a protected metatable)`, and `setmetatable` checks the protection
before the frozen flag. Limit: `_G` stays writable because Roblox documents it
as a shared table; a standalone reference sandbox also freezes it.

A table constructor assigns its fields in the reference order. Luau stores every
field in source order, while PUC Lua buffers the list fields and flushes a batch
of at most 50 just before the field that follows it, so
`{ 10, [1] = 20 }` keeps the keyed 20 in Luau and the list 10 in Lua, and a
keyed `nil` field removes the key instead of being ignored.

Limit: resource limits and unsupported host APIs are reported explicitly as
budget, timeout or unsupported statuses. A Lua-dialect library argument error
follows the reference name: the local or field at a direct call site, the
module-qualified name (`string.find`) when a function is reached indirectly
through `pcall`, the method name with the receiver excluded from the argument
number and `calling '<method>' on bad self` for a bad receiver, and `no value`
for an argument that was never passed. A Luau-dialect diagnostic uses the
reference wording instead: `invalid argument #N to '<short>' (X expected, got
Y)` for a value, and `missing argument #N to '<short>' (X expected)` when a
type check hit a slot that was never filled, with the receiver counted in the
number and the function named without its library prefix. A plain range or
option error stays `invalid` even for an absent slot, as in the reference. A bare
`missing argument #N` appears where the reference omits the check, as in
`string.format`, `tonumber`, `tostring` and `pcall`. The details that differ
between the dialects are also reproduced: Luau's `invalid option '<byte>' to
'format'`, its `os.date` message without the offending specifier, its
`utf8.char` range cap at U+10FFFF and `invalid value` for `string.char`, its
`out of range` text in `utf8.codepoint`, and the two-argument
`math.random` interval error numbered by its upper bound. The rest of the
message is BAKA's own wording. A caught message is marked simulated, so a fold
never replays it.

For Luau, `string.format` reproduces the reference's C-library scan rather than
Lua 5.4's validator: all five C flags are accepted for every conversion and an
unused flag is ignored, `%s` is formatted as a C string once the form has a
modifier, a string of 100 bytes or more is appended whole when no precision is
given, width and precision take at most two digits, and the zero flag is
ignored under a precision for the integer conversions.

`os.time` validates a date table the way its dialect does. Lua reads `year`,
`month`, `day`, `hour`, `min` and `sec` in that order, requires the first three,
reports a non-integral field as `field 'X' is not an integer`, keeps every field
inside a C `int`, normalizes out-of-range fields and writes the normalized
result back into the table through the table's own read and write paths, so
`__index` and `__newindex` are honoured. Luau reads `sec` through `year`, treats
a non-number as absent, truncates every number with a C `int` cast, and returns
`nil` when its own `os_timegm` refuses the date; that algorithm adjusts the year
with a truncating division, so a negative month follows the reference instead of
a clean calendar, and every day before the epoch is refused. Local time is UTC
in both dialects; the reference's `mktime` can also refuse a date its host
cannot represent, while the sandbox computes UTC without a host range limit.
`os.date` zero-pads `%U` and `%W` to two digits.
`math.randomseed` returns the two seed halves in Lua and rejects a value without
an exact integer representation; the Luau form takes one integer and returns
nothing. `math.random` uses the dialect's own generator, so a seeded sequence
matches the reference: PUC Lua 5.4 keeps xoshiro256** with its `setseed` state
and 16 discarded priming draws, projects an integer interval with rejection
when it is not a power of two, and answers a zero argument with the full bit
pattern of one draw; Luau keeps one PCG32 word, fills a double from two words
and scales one word by a 32.32 multiply, and refuses a 32-bit span of
`UINT_MAX` as `interval is too large`. A Lua call draws before it validates its
arguments, so a caught interval error still advances the stream; a Luau call
validates first. A seedless generator starts from a fixed sandbox seed instead
of the reference's clock and stack address.

The interpreter releases its environment when a run ends. `_G` is the global
table itself for the whole run, and the self-reference is dropped on teardown so
independent runs do not accumulate the standard library. Reference cycles that a
script creates (a local function capturing its own cell, a table containing
itself) are not traced: the runtime has no collector, so such a cycle retains
the objects of its run.

### Luau buffer library - supported

`buffer.create`, `buffer.fromstring`, `buffer.tostring`, `buffer.len`,
`buffer.copy`, `buffer.fill`, `buffer.readstring`, `buffer.writestring`,
`buffer.readbits`, `buffer.writebits` and the fixed-width integer and float
accessors run on a real byte-buffer value. Offsets are zero based, integer
writes truncate like a C cast, floats are IEEE-754, overlapping copies behave as
if the source was read first, and every access is bounds checked.

Limit: buffers are non-primitive, so whole-program evaluation never folds a
returned buffer; a string or number derived from one can still fold. Allocation
is capped by the sandbox string budget, and multi-byte values use native byte
order exactly as Luau does.

### Luau vector library - supported

`vector.create`, the component-wise arithmetic operators (`+`, `-`, `*`, `/`,
`//`, unary minus), component reads (`x`/`X`, `y`/`Y`, `z`/`Z`) and the
functions `magnitude`, `normalize`, `cross`, `dot`, `angle`, `floor`, `ceil`,
`abs`, `sign`, `clamp`, `max`, `min`, `lerp`, `zero` and `one` run on a real
three-component value. Components are single precision, so every arithmetic
result rounds exactly like the reference, and `tostring` prints the promoted
values with Luau number formatting. `type`/`typeof` report `vector`, equality
compares components, and `pcall` observes the same missing/invalid argument,
index, compare, length, call and concatenation errors as the reference.

Limit: components are immutable, so a component write raises the reference
error instead of storing. Both the library and the value type are absent from
the Lua surface.

### Roblox environment simulation - partial

Instances, properties, signals, vectors, CFrames, task scheduling, JSON and
deterministic geometry stubs are available to analysis. The value types
`NumberSequence`, `NumberSequenceKeypoint`, `ColorSequence`,
`ColorSequenceKeypoint`, `Rect`, `Path2DControlPoint`, `Font`,
`PhysicalProperties`, `TweenInfo`, `DateTime`, `Faces`, `Axes`, `Vector3int16`,
`Vector2int16`, `Region3`,
`Region3int16` and `Ray` are modelled with their documented constructors,
fields and equality, and the sequence, font and slice properties of Beam,
Trail, ParticleEmitter and GUI objects carry them. `Rect:Contains`,
`Ray:ClosestPoint` and `Ray:Distance` are computed from the stored geometry.
`DateTime` converts between Unix seconds, milliseconds, ISO 8601 text, calendar
fields and `os.date`-style formats; `DateTime.now()` reads the deterministic
sandbox clock, and local time equals UTC because no timezone database exists.
`TweenService:Create` validates the `TweenInfo` and a tween runs synchronously:
`Play` applies every goal field once, moves through `Playing` to `Completed`,
and fires `Completed` with `Enum.PlaybackState.Completed`; `Pause` and `Cancel`
update `PlaybackState` without inventing a time model.

Limit: raycasts, terrain and physics return documented empty results. Unknown
members resolve to nil with a simulation note, never a fabricated value.

### AI-assisted reconstruction - unsupported

See [AI_USAGE.md](AI_USAGE.md) for the single optional model use, its inputs,
its validation and its guarantees.

Reconstruction never calls a language model or cloud service: every rewrite is
proven on the IR, and the output is verified by executing original and result in
the sandbox.

What exists is a separate, explicit naming action. In the workspace's Renamer
tab (AI builds) or through `POST /api/v1/rename`, a local embedded model, a local
`.gguf` file, GROQ, OpenRouter or a custom endpoint chosen in the settings may
suggest a readable name for a local whose spelling carries no meaning. The
suggestion only sets a printer hint: it is sanitised, checked against keywords,
globals, builtins and every other visible name, and it never changes program
behaviour.

Naming runs only when the caller asks for it: `deobfuscate`, `analyze`, `verify`
and `run` never invoke a namer, and the report's `rename` field is always null.
The normal and developer archives contain no model; the AI archives embed
SmolLM2 as the default local provider. A source build with the `slm` feature
needs a model file on the machine. Hosted providers are opt-in, keep their key
in the workspace's local storage and receive only the evidence for the locals
being named. Without the backend or a configured provider, the action is
refused with a note.

## Runtime library coverage

The sandbox implements the following as real behaviour, not stubs:

- base: `print`, `warn`, `type`, `tostring`, `tonumber`, `ipairs`, `pairs`,
  `next`, `select`, `rawget`, `rawset`, `rawequal`, `rawlen`, `setmetatable`,
  `getmetatable`, `assert`, `error`, `pcall`, `xpcall`, `unpack`,
  `collectgarbage`, `getfenv`, `load`, `loadstring`;
- `string` including byte, char, find, format, gmatch, gsub, len, lower, match,
  pack, packsize, rep, reverse, sub, unpack, upper and Lua patterns. Packing
  follows the Lua 5.4 format language (`<`, `>`, `=`, `!n`, `Xop`, `i[n]`,
  `I[n]`, `f`, `d`, `n`, `s[n]`, `c[n]`, `z`, `x`);
- `table` including concat, insert, remove, sort, pack, unpack;
- `math` including integer/float helpers, min/max, floor/ceil, abs, sqrt,
  random with a deterministic per-sandbox generator, a portable bit-exact
  `frexp`/`ldexp` pair that also covers subnormals and the range edges, a
  `clamp` that passes a NaN value through while a NaN bound raises, and Luau's
  exact Perlin `noise` field (single precision, the reference permutation and
  gradient tables);
- `os` with deterministic clock/date/time and no host process access;
- `io` with exact captured standard-output bytes (`io.write`, `io.stdout:write`,
  `:flush` and `:close`) and no host filesystem access;
- `coroutine` (stackful fibers), `utf8` (plus `graphemes`, `nfcnormalize` and
  `nfdnormalize` for Roblox, computed with real UAX #29 grapheme clusters and
  canonical normalization), `bit32`, and `debug` with `info`/`getinfo`,
  `traceback` and the raw `getmetatable`/`setmetatable` accessors. `bit32`
  follows Luau's `lbitlib`: results are unsigned 32-bit numbers, arguments are
  truncated to 32 bits, and band/bor/bxor/btest are variadic;
- number-to-text uses C `%.14g` like Lua (`tostring(1.0)` is `1.0` in Lua and
  `1` in Luau, `1/3` is `0.33333333333333`, `1e14` is `1e+14`), and
  `string.format` implements the whole C conversion set (`c`, `d`, `i`, `u`,
  `o`, `x`, `X`, `a`, `A`, `f`, `e`, `E`, `g`, `G`, `p`, `q`, `s`, `%`) with
  Lua 5.4's scanner and per-conversion validator. Width and precision take at
  most two digits, each conversion accepts only its own flags, `%a`/`%A` reject
  every modifier, unknown conversions echo the offending form in the error,
  subnormals print with a normalised leading `1` (`0x1p-1074`), a bare `%.`
  means precision zero, `#` keeps the radix point when the precision removes
  every fractional digit, and zero padding after a sign or a space follows C.
  Luau's `%*` formats any value like `tostring` and rejects a flag, width or
  precision. `%p` prints the sandbox identity and is marked simulated, so it is
  never folded;
- Luau's single number type also follows the reference compiler's constant
  power shortcut: a constant exponent of 2, 3 or 0.5 uses `x * x`, `x * x * x`
  or `sqrt(x)` (`LOP_POWK`), while a power whose two operands are both
  compile-time constants keeps the constant folder's `pow` result. A constant
  exponent is recognised through literal arithmetic, through locals that are
  never assigned (including upvalues) and through a literal table with
  constant string-keyed fields (`({a = 3}).a`, `{} and 3`). A table read
  through a local, a vector constant and any call stay unknown, and the
  distinction is carried in the MIR, so printing and re-lowering preserve it
  exactly;
- Luau: `buffer` including create, fromstring, tostring, len, copy, fill,
  string and bit-field access, and the fixed-width integer and float accessors;
- Roblox: `Instance`, `Vector3`, `Vector2`, `Vector3int16`, `Vector2int16`,
  `CFrame`, `Color3`, `UDim`, `UDim2`, `BrickColor`, `NumberRange`,
  `NumberSequence`, `NumberSequenceKeypoint`, `ColorSequence`,
  `ColorSequenceKeypoint`, `Rect`, `Path2DControlPoint`, `Font`,
  `PhysicalProperties`, `TweenInfo`, `DateTime`, `Faces`, `Axes`, `Region3`,
  `Region3int16`, `Ray`, `Enum`,
  `task`, signals and JSON encode/decode.

`load` and `loadstring` compile UTF-8 text into a lazy chunk that shares the
interpreter's string library, RNG, identity counters and remaining step budget.
`load` accepts a string, a number or a reader function, honours the `mode`
argument and applies a table environment; without one the chunk resolves the
global environment, while `loadstring` follows Lua 5.1/Luau and uses the thread
environment. An explicit nil environment installs a nil `_ENV`: a chunk that
never touches a global runs normally, a chunk that rebinds `_ENV` replaces the
cell, and the first global read or write raises. A loaded chunk may return
closures, define global functions, recurse and call closures created by the host
chunk; those closures keep the compiled module alive. At most 64 distinct
chunks are compiled per run; loaded-call nesting is bounded by that budget and
the sandbox stack depth. `string.dump` produces a synthetic prototype handle
that `load` accepts back: the restored closure keeps the prototype but starts
with fresh upvalues and resolves globals through the environment argument (or
the thread environment for `loadstring`). A non-table environment, a binary
chunk from another producer, `loadfile` and `dofile` are refused.

`getfenv` and `setfenv` model Lua 5.1/Luau function environments. A closure
inherits the environment of the function that creates it, `setfenv(1, t)`
replaces the calling function's globals and returns that function, `setfenv(0, t)`
replaces the thread environment that C functions resolve against, and stack
levels count native call frames just like the reference implementation. Global
reads and writes then go through the active environment, honouring `__index`
chains, so the common `setfenv(1, setmetatable({}, {__index = _G}))` sandbox
pattern executes faithfully; `getfenv(f)` reads back a closure's environment.

Lua 5.2+ `_ENV` is a lexical binding in the lowered shape. `local _ENV = t`
routes every unqualified free name in scope through `t`, a free read yields the
active environment table, and an assignment to the implicit upvalue rebinds a
shared chunk cell that earlier closures captured. The cell of a loaded chunk is
a real upvalue, so it survives across calls. Luau has no implicit `_ENV`; a
variable with that spelling stays ordinary there.

Limit: changing the environment of a C function is refused exactly as Luau
refuses it. `require` never loads a host module: it returns an empty table and
records an unsupported note.
`collectgarbage` is a deterministic no-op. `io` never touches the host
filesystem.

Luau generalized iteration is implemented for analysis: a plain table iterates
by raw next-key traversal, and a table with `__iter` uses the metamethod's
iterator triple.

Documented limitations inside the runtime:

- Coroutines suspend and resume on a stackful fiber. `coroutine.yield` parks
  the executing body and returns its arguments through `coroutine.resume`; the
  next resume hands its arguments back as the result of that `yield`, and a
  body that returns or raises leaves the thread `dead`. A coroutine shares the
  sandbox with its resumer: globals, captured upvalue cells, the
  step/deadline/cancel budget, captured output, the Roblox world and the
  random stream are the same objects. `resume` reports `true, ...` on a yield
  or return and `false, error` for a refused resume or a catchable body
  error; a dead thread answers `cannot resume dead coroutine`, a running or
  normal one uses the dialect wording, `status` distinguishes `running`,
  `normal`, `suspended` and `dead`, `running` returns the innermost executing
  thread (the `ismain` flag in Lua 5.4, the thread alone in Luau),
  `isyieldable` follows the dialect, `wrap` re-raises the body error, and
  `close` discards a suspended body without executing the rest, runs a
  registered finalizer once and reports a failed body's stored error once. A
  suspended body is dropped at the end of the run instead of being completed.
  Suspended resumer frames are counted in the shared stack budget, so a body
  that resumes itself stops with the reference catchable `C stack overflow`
  instead of allocating a fiber per level, and each fiber reserves native stack
  for the permitted call depth so a deep body reports the reference
  `stack overflow` error through `resume` instead of faulting the process. A
  yield from the main thread raises `attempt to yield from outside a coroutine`,
  and a yield inside a native library callback (a `table.sort` comparator, a
  `gsub` replacement, a metamethod reached from a host routine) raises the
  reference's C-boundary error (`attempt to yield across a C-call boundary`,
  or Luau's `attempt to yield across metamethod/C-call boundary`) and leaves
  the thread dead instead of parking the native frame. In Luau a yield inside
  a VM-invoked metamethod is refused with the same metamethod/C-call wording,
  because Luau's VM calls them as C functions (only `__call` is dispatched
  as an ordinary call); the Lua dialect allows a yield through its own
  metamethods. `pcall` and `xpcall` remain yieldable, and the `xpcall`
  message handler does not. A
  `task.spawn`/`task.delay` callback is executed by the task scheduler and is
  not itself a resumable coroutine.
- `os.time` without a date table and `os.clock` return deterministic sandbox
  values.
- `io` and `require` of host modules do not touch the filesystem or network.
- Loaded chunks with a non-table environment or binary bytecode are refused.
- Buffers use native byte order, exactly like Luau; a multi-byte value written
  on one architecture and read as a different integer type is not portable.
- `_ENV` follows Lua 5.2+ semantics: an explicit `local _ENV` redirects free
  names, an implicit `_ENV = t` rebinds the chunk cell, and a loaded chunk's
  cell persists across calls. Luau has no implicit `_ENV`; a variable with that
  spelling is ordinary there.
- Whole-program evaluation refuses direct table iteration because Lua and Luau
  leave iteration order unspecified.
- Raycasts, terrain, physics and real DataModel services return empty results.
  Broadening that surface is planned in [ROADMAP.md](ROADMAP.md) (M4).

## Verification methodology

1. The generated source is reparsed.
2. It is re-lowered and printed again; the printer must reach a fixed point.
3. Original and output run in fresh sandboxes under deterministic vararg
   profiles (5 by default).
4. Status, returns, captured output, normalized error text and the simulation
   labels are compared; a different set of labels makes the case inconclusive.
   A printed table, function, thread, buffer or userdata is rendered with a
   per-run ordinal in place of its process address, so the run compares the
   identity relationships the program can observe (one object keeps one
   number, two objects keep two) instead of two addresses that can never agree.
5. The original is executed twice to detect nondeterminism.

Verdicts are `Verified`, `Unverified`, `Mismatch` and `Failed`. On a mismatch the
rewrite is rejected and a faithful reprint of the input is returned with
`fallback_used = true` and `ok = false`. This is path-based evidence, not a
formal equivalence proof, and the report says so.

## Non-capabilities

BAKA does not:

- execute downloaded scripts outside the sandbox;
- lift a bytecode VM whose state depends on runtime input: a bounded loop over
  a literal instruction stream is `vm-lifting` in
  [ROADMAP.md](ROADMAP.md), and every other interpreter is preserved rather than
  guessed;
- call a cloud service, or use a language model to decide what a script means
  (the optional local naming hint only suggests identifiers for code that was
  already reconstructed deterministically; see [AI_USAGE.md](AI_USAGE.md));
- promise that an unverified output is equivalent;
- invent values for unknown Roblox members;
- keep going past its step, time or size limits.

## Limits summary

| Resource | Default |
| --- | --- |
| source bytes | 32 MiB |
| HTTP request body | 64 MiB |
| fetched body | 8 MiB |
| fixpoint rounds | 16 |
| differential profiles | 5 |
| sandbox steps per run | 5,000,000; verification and `run` use the automatic 512-per-byte budget, capped at 500,000,000 |
| compile-time evaluation steps | 2,000,000 per call |
| whole-program evaluation steps | the request budget, 5,000,000 by default |
| closed-region evaluation steps | the request budget, 5,000,000 by default per probe |
| loaded chunks per run | 64 |
| unrolled iterations per loop | 16 |
| loaded chunk nesting | bounded by the 64-chunk budget and stack depth |
| retained API jobs | 32 |

