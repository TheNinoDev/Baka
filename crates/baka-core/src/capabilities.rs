//! Honest description of what the engine can and cannot do.
//!
//! The capability matrix is generated from the same constants the engine uses,
//! so it cannot drift into marketing claims. Anything not implemented is
//! reported as such here and at runtime.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// Implemented and covered by behavioral tests.
    Supported,
    /// Implemented for a well-defined subset, with the limit documented.
    Partial,
    /// Recognized but not reconstructed; the construct is preserved.
    Detected,
    /// Specified and scheduled but not implemented yet. The input is preserved
    /// unchanged, and the schedule is tracked in ROADMAP.md.
    Planned,
    /// Not implemented and not planned. The input is preserved unchanged.
    Unsupported,
}

#[derive(Clone, Debug, Serialize)]
pub struct Capability {
    pub id: String,
    pub title: String,
    pub support: Support,
    pub detail: String,
    /// Concrete limitation, if any.
    pub limit: Option<String>,
}

pub const FORMATS: &[&str] = &[
    "lua-5.1",
    "lua-5.2",
    "lua-5.3",
    "lua-5.4",
    "luau",
    "roblox-luau",
];

pub fn matrix() -> Vec<Capability> {
    let mut out = Vec::new();
    let mut add = |id: &str, title: &str, support: Support, detail: &str, limit: Option<&str>| {
        out.push(Capability {
            id: id.to_string(),
            title: title.to_string(),
            support,
            detail: detail.to_string(),
            limit: limit.map(|s| s.to_string()),
        });
    };

    add(
        "syntax",
        "Lua 5.1-5.4 and Luau syntax",
        Support::Supported,
        "Hand-written lexer and parser for the union of Lua 5.1-5.4 and Luau, including type annotations, compound assignment, continue, if-expressions, interpolated strings, generics, goto/labels and long brackets.",
        Some("Luau-specific syntax is rejected when the chosen output dialect is plain Lua."),
    );
    add(
        "dialect",
        "Dialect inference",
        Support::Supported,
        "The dialect is inferred from unambiguous syntax, then from free global and library references read from the parsed tree with lexical scoping, then from masked source text and --!strict pragmas when the input does not parse. Luau-only members such as math.round, table.clear, string.split, debug.info and coroutine.finally, the Luau base globals typeof and gcinfo, member access on the Luau-only libraries buffer and vector, and Roblox member and method use select Luau; math.type, debug.getinfo, os.exit, io, package and load select Lua. Names both runtimes provide, including bit32, table.pack, table.unpack, string.gmatch, coroutine.wrap, setfenv, getfenv and the math names Luau inherits from Lua 5.1/5.2 (atan2, frexp, ldexp, log10, cosh, sinh, tanh, pow), are neutral, and a member read only counts when its base is a free global. The sandbox then shapes the executed library tables to the proven dialect.",
        Some("A plain-syntax chunk with no dialect-specific syntax and no dialect-specific library member is reported and printed as Lua while the sandbox keeps the union of the Lua and Luau libraries, because reflection through _G proves nothing statically. There is no input-dialect override; adding one would be a new CLI and API surface."),
    );
    add(
        "semantics",
        "Lua semantics preservation",
        Support::Supported,
        "Structured MIR keeps evaluation order, multiple returns, varargs, closures, upvalues, metamethods and aliasing explicit. Rewrites only run when their preconditions are proven on the MIR.",
        None,
    );
    add(
        "behavioral-risk",
        "Behavioral risk assessment",
        Support::Supported,
        "Analysis resolves API reference paths on the MIR and classifies the capabilities a program can reach: process execution, network access, filesystem, dynamic code, environment mutation, Roblox services and anti-analysis probes, plus literal URLs and webhook endpoints.",
        Some("The score measures capability breadth, not intent. A resolved path counts when it is called, passed to another function or stored as a table value (the dispatch-table shape); a path that is only tested is not counted. Runtime-computed API targets, API paths behind reassigned or captured aliases and APIs outside the modelled set are not counted, so a score of zero does not prove a script is safe."),
    );
    add(
        "constant-folding",
        "Constant propagation and folding",
        Support::Supported,
        "Flow-sensitive propagation with branch refinement; arithmetic, comparison, concat and bitwise folding with Lua number semantics. An immutable constructor is modelled recursively, so a literal read at a nested path, a missing-key nil and the length of a dense array fold while the binding never escapes; a store or a nested hand-out taints only the first-level cell it can reach, while handing out the binding itself taints every cell. A keyed integer field that names a positional field refuses the model, because PUC Lua flushes the buffered list after the keyed field while Luau keeps source order. A straight-line prefix of literal-key stores of literal-only values merges into the constructor first, at any literal-key path whose intermediate cells are themselves constructors written in place, so a table declared empty and filled once (even through a nested path such as `vm.code[1] = ...`) is modelled like an inline literal; a store that would collide with a positional key, a store of nil or a path through a missing or non-table cell stays in place.",
        Some("Values that depend on unspecified table iteration order are never folded."),
    );
    add(
        "table-flow",
        "Flow-sensitive table folding",
        Support::Partial,
        "A single-definition literal table is tracked through literal-key stores, including the t[#t + 1] append idiom, and literal-key reads, #t and table.concat are folded from the tracked contents. The model is recursive: a constructor written in a cell is tracked as a nested table at any literal-key depth, so a nested literal read, #t.a, table.concat(t.a) and a statement table.insert, table.remove, table.sort, table.move or rawset on t.a apply to the nested cells; handing a nested table out as a value makes that one cell unknown and leaves its siblings foldable; a read with a key the model cannot name makes every nested first-level cell unknown, because the read may select any of them, while a computed method receiver follows the same rule. A Luau type assertion around a receiver names the same table, so reads, stores, rawset and setmetatable behind it update the nested model. Passing the table to rawget or rawlen is a pure read and does not end tracking, and rawget(t, key), rawlen(t) or a statement rawset(t, key, value) on a tracked table folds from its raw cells; rawget never follows the __index prototype, and an unknown value leaves only its own cell unknown. A table created by setmetatable(<constructor>, { __index = prototype }) keeps its constructor cells and follows a table-valued __index prototype, so a read the raw table lacks is folded from the prototype, including a prototype local whose live contents are tracked; a raw store shadows it and storing nil reveals it again. A prototype provider keeps only literal cells, so a nested table reached through a prototype is never folded or written through. A prototype binding stays tracked only while every proxy that installs it stays confined: once a proxy is passed, returned, captured or stored, code holding it can call getmetatable and mutate the prototype through the metatable, so the prototype leaves the model with the proxy. A statement table.move(t, from, to, target) with literal integer bounds and no fifth argument applies the move to the tracked cells, reading from a snapshot so an overlapping range matches Lua. A statement table.insert or table.remove on a dense tracked array with a literal position (or the default) shifts the tracked cells in place, trailing arguments the reference ignores after the fixed ones do not stop the operation, and a default table.remove on an empty array follows the dialect's key-zero rule; an inserted value that is not provably literal leaves only its own cell unknown, so the cells around it still fold. A statement table.sort(t) with the default comparator orders a dense array whose literal cells are all numbers or all strings, so the cells read after it fold in sorted order.",
        Some("Folding stops at any escape, computed-key write, non-literal value, loop write or branch join that disagrees. #t and rawlen are folded for a dense array 1..n whose integer keys are all present and hold a non-nil literal or a modelled table, while table.concat additionally requires literal cells. A table that holds a nested table has every first-level cell made unknown when it is passed to a member that can expose an element (table.unpack), while a member that returns or retains the table itself (select, table.pack, table.create) ends tracking. A metatable is modelled only when it has exactly one __index field whose value is a table or a tracked local; any function __index, __newindex, other metamethod, cycle or unmodelled setmetatable call refuses the fold. table.insert and table.remove are only followed for a dense array 1..n with an in-range literal position, table.sort only with the default comparator over a homogeneous number or string array, and table.move only for the four-argument in-place form with literal integer bounds below 2^20, a move whose source range is not fully present in the raw cells drops a table with a modelled prototype because the move reads that range through __index, and a move that copies a nested table drops the binding because the moved table is one object at both cells."),
    );
    add(
        "string-decoder",
        "Pure string/decoder evaluation",
        Support::Partial,
        "Closures proven independent of program state are executed in the sandbox against literal arguments, including fully literal table constructors whose values may themselves be constructors, and their result is inlined: a primitive becomes a literal and a fresh literal table is rebuilt as a constructor. A run that renders an object as text aborts instead of producing an address, so no folded value depends on object identity, not even through the length of the rendered text. A certified call may therefore use tostring and string.format: primitive conversion is deterministic, while pointer text from %p, a host-spelled NaN or an object rendering refuses the result. A returned table is only rebuilt when its identity is provably its own: a table that is a captured or argument table, is shared between two returned values, has a hole or a cycle, or comes from a call through a helper is left in place. A literal metatable is reattached with an explicit setmetatable call, while a shared, cyclic, weak or non-literal metatable refuses the rebuild. A pristine library member that allocates a fresh table on every call (table.pack, Luau table.create and string.split) is executed when every argument is a primitive literal or a literal constructor written at the call site, and its result is rebuilt as a constructor; a named table argument keeps the call because the result would embed the caller's live object by identity, while a constructor argument is detached once the call is removed. Named helpers and immediately invoked function expressions are both supported. Captured locals that hold literals are bound directly, and a capture that aliases a pristine standard library (for example local S = string) resolves to the sandbox's own library. A helper whose body is one order-independent pairs reduction and whose last statement returns the integer accumulator is evaluated as well; the returned Int certifies that every entry was an exact integer. A vararg helper is evaluated when the call site supplies only literal arguments, and a trailing table-constructor field expands a multi-return library call such as table.unpack or string.byte. A factory whose only return is a closure is evaluated when that closure is invoked immediately at the call site and both argument lists are literal; the returned closure body must pass the same purity proof. A factory result stored in a local is also folded through that local when the local has a single definition, every call passes literal arguments, the closure writes no captured state, and every value it captures is a primitive literal, a proven-constant table, a pristine library path or a certified helper; such a stored result runs the closure twice with separately materialised arguments in one sandbox and folds a table result only when no table is reachable from both calls, so every rebuilt table was created by that call; a literal table argument is built again for the probe call, so a returned argument table is rebuilt as the fresh constructor the call site evaluates, while a captured or factory-created table shared between the calls, also nested inside a fresh wrapper, keeps the original call. A protected call pcall(f, args...) folds to true followed by every return of f when f is one of these certified closures and the call completes; a raising call keeps its false, message pair in place because the fold never reproduces error text. xpcall folds the same way when its message handler is an inert closure, variable or literal, because a successful call never runs it; a handler expression with an observable evaluation keeps the call. A literal load or loadstring call is executed as the chunk it creates and folded to its primitive returns when the call site supplies only literal arguments. A chunk name is ignored, the mode must permit text, and a fourth load argument may be a fully literal environment table; the chunk then reads exactly those keys or nil, so load(\"return n + 1\", \"c\", \"t\", { n = 41 })() folds to 42. An explicit nil environment installs no globals; a chunk that reads no global folds as well because both runs produce the same result. Extra loadstring arguments are never honoured because that call has no mode or environment slot.",
        Some("Only closures whose captures are literals or pristine library aliases, with no global writes and only whitelisted deterministic library calls; tostring and string.format are included because the execution certificate refuses every object rendering and every simulated text value (pointer or NaN spelling). A table argument must be a constructor whose keys are literals and whose values are literals or further constructors; a nil list value or a duplicate key refuses it. A reduction helper must return the accumulator itself, must not write its parameter and must not contain a second iteration; a float entry makes the result a float and refuses the fold. Library mutation is detected through alias-aware reachability, so an unrelated user-global write does not disable evaluation. A factory is not followed unless every return is exactly one closure: a returned library member and a returned closure that writes a global are refused. A stored factory result is refused when the second call fails or returns a different primitive value, and a table reachable from both calls is not rebuilt. Replacing the global pcall or xpcall disables compile-time call evaluation, because the callback fold and the prefix evaluator rely on the builtin. A returned closure body is re-proved for every function of its subtree: a banned call, an unknown global, a global or library write, a mutating library call or a dynamic library member refuses reuse. A loaded chunk is still refused when it writes a global (its environment persists across calls), assigns _ENV, or uses a mode that excludes text; an explicit environment must be a constructor of literal keys and values. Decoders that need runtime state, IO or randomness are left intact."),
    );
    add(
        "whole-program",
        "Whole-program evaluation",
        Support::Partial,
        "A main chunk proven closed and pure is executed once in the sandbox and replaced by the values it returns and by literal print calls for the output it produced. That single run is bounded by the request's sandbox step budget, so raising max_steps lets a heavier closed interpreter be evaluated and verification uses the same limit. A returned table is rebuilt as a constructor when its contents are literal and its geometry is exact. An order-independent reduction over a fresh table folds when every entry is combined into one integer accumulator with +, *, &, | or ~; the runtime Int type certifies exact integer arithmetic. The fresh table is a local with one constructor definition or a literal constructor written directly at the loop. The same proof covers pairs, the desugared next form and Luau generalized iteration over a table. An order-independent construction loop over a fresh table is sanctioned as well: when every iteration writes one distinct key of another fresh table from a value that depends only on the entry, the final mapping is the same in every order, and the inverse-map form out[v] = k is covered when the subject's values are distinct literals and the subject is not modified through an index store. String conversion of a primitive is folded: the certificate run aborts on any table, function, thread, userdata or buffer rendering, so no address text is ever captured, even indirectly. Output replay keeps the observable text exactly; it is refused when a line looks like an address or a runtime diagnostics marker, when the replay would be larger than the program's own expression count, or when the program errors.",
        Some("Refused for global or library writes, unknown globals, main-chunk varargs, direct table iteration outside a certified reduction, an object string conversion, functions or threads as results, address-like output, errors and any simulated or unsupported call. A reduction is refused when the subject is captured or passed to any call, the accumulator has another write, the addend calls or reads the accumulator, or the final value is not an integer. A construction loop is refused when its value calls or reads the filled table, the filled table is used as a bare value other than one direct value of the final main-chunk return, an inverse-map subject value is not a distinct literal, or an inverse-map subject is modified through an index store. A table result is refused when it carries a shared, cyclic, weak or non-literal metatable, or has a hole, an out-of-range integer key, a non-literal value, a shared subtable or a cycle. The evaluation environment is the union of the Lua and Luau libraries, so a syntactically ambiguous chunk is evaluated with Luau members available even when a deployment Lua runtime would not have them."),
    );
    add(
        "closed-region",
        "Closed-region evaluation",
        Support::Partial,
        "When the main chunk is not fully closed, every deterministic region between host boundaries is executed on its own and replaced by literal print calls plus one local declaration holding the serialised live values. The statements before a region must be environment-neutral: a checked pure statement, or a host read whose result is discarded or held in a local the region never reads, so a local host = io.read() header stays while the decoder after it is reconstructed. Primitives, literal tables with unique identity and aliases of a pristine library path are supported, so an inline decoder before or after a host dependency folds without whole-program purity. A local handler table that only receives validated pure closures may be indexed and called, a metatable built from literals and fresh local constructors is attached with setmetatable and kept on the replayed local, that metatable can be read back with getmetatable while it stays confined to the region, goto/labels execute inside the region, assert(load(literal)) is unwrapped, an order-independent reduction over a confined table (pairs, next or Luau generalized iteration) runs when its accumulator certifies as an exact integer, and a construction loop over a fresh local table runs when its shape proves the final mapping is the same in every order. A live value derived from a primitive string conversion is replayed; an object rendering aborts the certificate run. A rawset on a fresh region-local table executes like table.insert, so a register file built with rawset collapses with the region. A region that ends at a host probe may be followed by another region in a later fixpoint round. Each probe runs under the request's sandbox step budget, so raising max_steps lets a heavier region fold and verification checks it under the same allowance.",
        Some("A region ends before a global or library write, an unknown global read, a getmetatable whose argument is not a proven fresh table or a setmetatable whose target is not fresh or whose metatable is not literal, an uncertified direct table iteration, varargs, a closure passed to an unknown function, a live closure or a shared table, or a goto/label that crosses the region boundary. A host read is neutral only when its result is discarded or stored in a local the region never reads. A rawset is executed only on a fresh table the region itself declared. Address-like strings are refused. The result is still differentially verified."),
    );
    add(
        "dynamic-loading",
        "Dynamic text chunk execution",
        Support::Partial,
        "load and loadstring compile UTF-8 text in the shared sandbox. load accepts a reader function and concatenates its pieces until nil or an empty string, honours the text/binary mode, and installs a table environment; loadstring uses the thread environment. Loaded chunks can define and return closures, write globals, recurse and call closures from the host chunk.",
        Some("A custom environment must be a table; an explicit nil environment is modelled as a nil _ENV, so a global access raises. Binary chunks, loadfile and dofile are refused. At most 64 distinct chunks are compiled per run, and loaded-call nesting is bounded by the sandbox stack depth."),
    );
    add(
        "environments",
        "Per-function environments",
        Support::Partial,
        "getfenv and setfenv model Lua 5.1/Luau function environments. A closure inherits the environment of the function that creates it, setfenv(1, t) replaces the calling function's globals and returns that function, setfenv(0, t) replaces the thread environment that C functions resolve against, and stack levels include native call frames. Global reads and writes then go through the active environment, including __index chains, so the common setfenv(1, setmetatable({}, {__index = _G})) pattern runs faithfully. Lua 5.2+ _ENV is a lexical binding: local _ENV = t routes every unqualified free name through t, a free read yields the active environment table, and a write to the implicit upvalue rebinds the shared chunk cell for closures created before it. A loaded chunk keeps its _ENV cell as a real upvalue across calls.",
        Some("Changing the environment of a C function is refused with the same contract as Luau. Luau has no implicit _ENV, so there the name is an ordinary variable."),
    );
    add(
        "control-flow",
        "Flattened dispatch reconstruction",
        Support::Partial,
        "While/if, repeat/until and backward-goto state machines driven by a literal program counter are traced and rebuilt as straight-line code, including while-true loops whose exit test trails the branch chain. The state may be an integer, string, boolean or nil local, a literal cell of a fresh local table (snapshot or direct, including as the loop exit test), and the next state may come from a literal, arithmetic, another proven cell, a fresh literal transition map, a shared update after the branch chain, a default `else` arm that stores a next state (evaluated against the state the trace reaches it with), or a call to a closure that matches its first parameter against literal states and returns a literal state. That helper may be pure, so its call is folded away, or it may do real work on the way, such as writing a captured local or calling a library function; the call is then kept with the literal state as its first argument (every other argument is preserved verbatim), runs in the same iteration position as before, and the trace follows the literal it returns. The helper itself may be a second literal dispatcher: a while-true branch chain that returns a literal, a loop that rewrites its parameter through a literal branch chain until a literal exit test holds and then returns it, or the same loop reading a fresh local literal transition map (`s = next_state[s]`). A dispatch table of single-use closures is linearised in place, including one installed into a literal-key field of a fresh local table whose only other mention is the dispatcher, and redundant nested guards on a proven state are resolved. A handler body or default arm may read the state as a value or a table key; every read is replaced with the literal state the trace reached that arm with.",
        Some("Requires a finite, statically traceable transition set; escaped or mutated transition tables, non-provable conditional updates, jumps and data-dependent dispatch are preserved. A pure transition helper with an extra parameter, a non-literal comparison, a conditional or computed return, a missing branch or map key, a cycle or a non-literal inner exit test is preserved, as is an update that does not fold for the state the trace reaches, a helper that captures the dispatcher state, an effect helper argument that would read the state cell after the loop is removed, or a handler closure that is also called outside the dispatcher."),
    );
    add(
        "library-folding",
        "Pure standard-library call folding",
        Support::Partial,
        "A call to a whitelisted pure member of string, table, math, bit32 or utf8 is executed in the sandbox when every argument is a literal, a fully literal table, or a pure Lua closure. This folds table.concat over a literal array, string.gsub with a literal replacement map or a pure function callback, and chains of string.find, byte, char and sub. A callback uses the same capture and purity proof as a decoder and receives its captures in a fresh root frame.",
        Some("Only members proven independent of time, randomness, table iteration order, object identity, output and mutation. A call that records a simulation note, such as string.format with %p, is refused because its text depends on the host. Buffer functions are excluded because their arguments are non-primitive and a library result that is not primitive is never folded. A callback must not capture runtime state or write globals, and any closure it creates must itself be used only as a synchronous callback."),
    );
    add(
        "vm",
        "VM interpretation recovery",
        Support::Partial,
        "A self-contained interpreter that decodes a byte string and returns a primitive is executed in the sandbox by whole-program evaluation and replaced by that primitive, without knowing its instruction set. The randomized suite builds programs for a random opcode map and embeds them in while, repeat, table-cell, handler-table and nested-function shapes. Interpreters whose result is a table, a closure or a runtime-dependent value are preserved unchanged. A bounded dispatch loop over a literal instruction stream is additionally specialised into the arms it executes by the separate `vm-lifting` capability.",
        Some("Requires a closed, deterministic chunk with a primitive result. A VM whose opcodes stay encoded behind runtime input, that writes globals, or whose decoded payload is loaded and then reaches the host environment is not reconstructed; the decoded payload itself is recovered as a literal when the decoder call can be folded."),
    );
    add(
        "vm-handler-summary",
        "VM handler summary expansion",
        Support::Partial,
        "A call such as vm:step(state) whose method is a closure field of a literal dispatch table is replaced by a copy of the handler body, with self bound through a named local, every argument evaluated once in order into fresh temporaries, every missing parameter bound to nil and every return adjusted to the call site. A handler key may be a name, a literal integer or any other literal key, including the consecutive integer keys Lua assigns to positional constructor entries, so an opcode vector such as ops[op](vm) is expanded once unrolling has made the key literal; ops[1] = function(vm) ... end stores immediately after the declaration are collected too, and a table whose final positional entry is a call or a vararg is refused because its expansion can overwrite explicit keys after the modelled list position. A plain call that reads such a handler key and passes the same stable table as its explicit first argument, vm.step(vm, state), is the same dispatch and is expanded the same way; a plain call whose first argument is another expression binds that expression as the handler's first parameter, copies the body verbatim so a nested self call stays dynamic, and cancels the self proof for that handler because a body rewritten against one table must never be reached with another. A plain call that reads the key without passing the table, ops[1](vm), binds every parameter from the first explicit argument instead of binding the receiver, and copies a direct return site verbatim because the self-based arity proof does not apply to that call. A local table must have a single definition and is never assigned, returned, passed to a call or stored in another table; it may be captured by a closure only when the module uses no environment or debug introspection and never indexes _G or _ENV, because _G.debug, _ENV.debug, _G.getfenv, _G.setfenv and debug.upvaluejoin or debug.setupvalue could otherwise rebind the upvalue cell without a visible write. An anonymous setmetatable({...}, {}):method() receiver seeds the table for self calls inside the handler. A table declared empty may take its handlers from consecutive t.name = function(...) ... end stores immediately after the declaration, which is what function t:name() end lowers to; those stores must precede every use, the enclosing function may contain no goto or label, and any other write to a handler name refuses the table. Every handler field must stay the same closure, and a handler is copied only when it has no goto or label, except that a continue is always allowed (it binds to a loop inside the body, so it cannot skip the tail return) and a goto or label is allowed when the body has exactly one return as its last root statement and every copied label is renamed with a module-fresh name, so no jump can bypass the return or collide with a caller label; references an upvalue only when the same binding is visible at the call site, including a parameter or root-block local of an enclosing function that the call-site function does not itself use (and, for an _ENV upvalue, when it is the innermost visible environment binding), never assigns self, never lets self escape, and calls only handlers of the same table that are themselves proven not to leak self. A closure created by the handler body is copied with its own frame: its own variables are cloned, a reference to a handler local follows the copy, and an enclosing binding must be visible at the call site; a closure that captures the receiver refuses the handler. A handler body may contain loops: a return writes an internal result flag, and a check after each copied loop leaves the enclosing loops, so an early return from a nested loop ends the body exactly where the original function ended. A copied body is rewritten again with its new self binding, so a handler-to-handler chain is followed; a depth bound and the global site budget stop a mutual pair and leave the call that reaches the bound as written. At a direct return vm:step(...) site every return of the handler is distributed to the caller: when every path returns the same number of values, inferred across handler-to-handler calls, the returns are folded into one result list; otherwise the body is copied verbatim, because each copied return then returns from the caller exactly as the call did after the handler returned, including a fall-through that yields no values. A truncated (vm:step(...)) site still requires one proven value. A vararg handler is copied when the call site supplies a fixed number of extra arguments: each is bound to a temporary and replaces ..., with Lua's expansion rule, so a trailing ... expands and any other position keeps the first value. Parameter and self locals keep their source names, and a handler global whose name is shadowed by a caller local refuses the site, so errors and global reads stay identical.",
        Some("The whole table is refused when a handler key is read as a value, written through a handler key, or selected by a computed key, when the table is assigned, returned, passed to a call or used as an unknown method receiver, when it is captured in a module that uses environment or debug introspection or indexes _G or _ENV, and when any handler can change a handler field or let self escape. A handler is not copied when a closure it creates captures the receiver or a binding the call site cannot resolve, when a goto/label lies outside the one-tail-return shape, when it references an upvalue that is not visible at the call site, reads an _ENV binding other than the innermost visible one, uses a free global while a lexical _ENV is visible at the call site, uses an unknown self method, calls a handler with a first argument other than the table, reads a handler field, indexes self dynamically, calls error with a level other than 0 or 1, or uses a global in a module that can change an environment. A setmetatable-based table additionally needs a provably standard setmetatable and an untouched environment. A vararg handler is also kept at a call site whose trailing argument expands to a variable number of values, and a vararg handler without a named first parameter is never copied because the receiver arrives through ... and the self-safety scan cannot follow it. The summary exposes the handler body; it does not decode an instruction set. Specialising a bounded literal dispatch loop is the separate `vm-lifting` capability."),
    );
    add(
        "vm-lifting",
        "VM instruction lifting",
        Support::Partial,
        "A bounded dispatch loop over a literal byte stream is specialised into the arms it actually executes without knowing its instruction set. The proof requires a counter that is either a local integer declared in the same block before the loop or one literal-key cell of a single-definition literal table (local st = {1}; while st[1] <= #code). A cell shape copies the cell to a loop-local that the read, the conditions and the advance use. The counter may be a Lua integer or an integral Luau number. It further requires a literal integer bound (including #code on a literal string), a body that is exactly that read followed by one dispatch chain, a read that folds to a literal for every executed instruction, conditions that are closed literal tests, and arms that each end in one counter advance, a break or a return. A cell table may not escape, every index through it must name a literal key, and every write to the cell must be one of the terminal advances. The dispatch may also be a literal handler table: the selected local is read from a table whose one constructor (or an empty constructor followed by consecutive literal-key closure stores) is proven, whose variable is referenced nowhere else in the module beyond that construction and the one dynamic read, and whose optional `if not handler then error(...) end` guard is removed because every executed key is proven present. Each handler is copied into the arm its opcode selects, and its single-return expression becomes the next counter value when it folds to a literal. The arm the stream selects is copied, its counter and opcode reads are replaced by that iteration's literals, the counter is left at the value the loop would produce, and later passes fold the register and table effects the arms expose. The instruction set is never named and no opcode map is assumed.",
        Some("Requires a same-function while loop, either condition-first or a while true body whose leading guard breaks on the negated comparison, whose counter and stream are immutable inside it, and whose executed instruction count is at most 512, with at most 4096 emitted statements. A cell counter whose table escapes or is written outside the terminal advances, a handler table that escapes, is reassigned or has any reference beyond its construction and the one dispatch read, a handler that creates a closure, writes the counter, opcode, stream or a global, or whose returned next counter does not fold to a literal, a runtime-dependent opcode read or stream, an arm with an unmodelled jump, or a loop that would exceed the instruction cap stays a loop. A function with a goto or label is never lifted. A module that mentions dynamic compilation or loading, a module loader, a primitive metatable or environment introspection (including an index of _G or _ENV) is never lifted. The result is still differentially verified."),
    );
    add(
        "inlining",
        "Pure helper inlining",
        Support::Partial,
        "Locally bound closures whose body is a single return statement, that are never reassigned and not captured, are inlined at their call sites when evaluation order allows it. A helper that returns several expressions is inlined at a truncating site, provided every dropped return is a pure read that cannot raise. When every parameter occurs at most once across the whole return list, the complete list is spliced into a trailing assignment target list, a return list, a call's final argument, a trailing table list field or a generic-for expression list, preserving every returned expression. The final spliced expression keeps its expanding adjustment. An argument is movable only when it is a literal, a closure, a table of those, a unary operator over those or a local that no closure writes. A local initialised from a literal-key field of a local constructor table counts as such a binding when the table is never written, captured or used as a value.",
        Some("A truncating site keeps the helper when a dropped return calls, indexes, concatenates or performs arithmetic, because removing it could remove a side effect or an error. An expanding site keeps the helper when a parameter occurs more than once across the returned expressions, because the argument would be duplicated, or when the call supplies more arguments than the helper declares. A local that a closure writes is not movable, because that closure may reassign it before the substituted read. A call statement is rewritten only when the replacement is still a call statement, so no bare value is emitted as a statement."),
    );
    add(
        "loop-unrolling",
        "Bounded loop unrolling",
        Support::Partial,
        "A numeric for whose start, limit and step are integer literals, a while loop whose induction cell is compared with a literal bound, a repeat/until loop whose post-body condition tests such a cell, or a label with a trailing conditional back edge is emitted once per iteration with the cell replaced by its literal value. The cell is a local, or a literal field of a local table that is a confined constructor and is never captured, passed, returned or replaced as a whole. Each form must contain exactly one v = v + step update. A repeat body always runs once, matching the post-body test, and a goto loop runs its body before testing the back edge. The final counter value is preserved, including a final field value. Up to 16 iterations are expanded for any body; a body that writes no global and only calls proven pure library members may expand up to 512 iterations, which exposes literal bytecode interpreter loops and library-driven payload builders to constant and table folding.",
        Some("Refused when the loop variable is assigned anywhere else, a closure captures the loop variable or a body-declared local, a goto or label occurs in the body (a goto loop admits only its own label and trailing back edge), break/continue can leave the loop, the bound is dynamic, the goto label is defined or targeted more than once, or the trip count exceeds the applicable budget (16, or 512 when the body writes no global and only calls proven pure library members). A field cell is refused when the table is captured, passed to a call, indexed with a computed key, or replaced as a whole."),
    );
    add(
        "gmatch-unrolling",
        "Literal gmatch iteration unrolling",
        Support::Partial,
        "A for-in loop over string.gmatch(subject, pattern), or the 5.1 alias string.gfind, is emitted once per match when both arguments are literal strings and the chunk never replaced the string library or one of its members. A pattern without a capture binds the whole match; with captures, each capture binds one loop variable and a position capture binds its 1-based integer. Empty matches advance exactly like the sandbox iterator, so the emitted sequence is the one the loop would visit. The same statement and iteration budgets as other unrolling apply.",
        Some("Refused when the body contains a goto or label, a break or continue that leaves the loop, or a closure that captures a loop variable; when a pattern does not compile or leaves a capture unclosed; or when the expansion exceeds the budget."),
    );
    add(
        "ipairs-unrolling",
        "Ordered ipairs iteration unrolling",
        Support::Partial,
        "A for-in loop over ipairs of a literal array, or of a local whose single definition is a literal array that never escapes, is emitted once per element with the index and value replaced by their literals. The array must be dense, the loop must not break, continue or goto out, and no closure may capture a loop variable. The resulting index stores fold through the table passes.",
        Some("Refused when the array is indexed for writing, reassigned, passed to unknown code, or returned; when the global ipairs was replaced; when a break or capture occurs; or when the element count exceeds the loop-unrolling budget."),
    );
    add(
        "dce",
        "Dead code and unused binding elimination",
        Support::Partial,
        "Unreachable statements after returns, gotos and terminating branches are removed; unused pure locals and pure expression statements are dropped. A fresh literal table that is only written and never read is removed together with its pure stores and a modelled table.move, rawset or setmetatable on it, and a discarded setmetatable on a fresh constructor is removed as well. Closure bodies that no reachable expression can create are pruned, so their captures no longer block constant propagation.",
        Some("Statements with observable effects are never removed: a nil or NaN table key, a metatable that may define __newindex or __gc, an unmodelled mutation and an unproven environment keep the setup. Reachability is computed conservatively from every closure value in a reachable body."),
    );
    add(
        "verification",
        "Independent output verification",
        Support::Supported,
        "Emitted source is reparsed, re-lowered, printed to a fixed point and executed side by side with the input under deterministic profiles. A verification run models an empty standard input for io.read and records how many reads it served, so both sides must consume the same number of reads before the case counts as evidence. A tabled result compares by its rendered array and hash contents, its length border, its read-only flag and its metatable's own contents; an identity-bearing key and a function-valued field fall back to a coarse form, because those identities cannot be equal across two runs.",
        Some("Path-based evidence, not a formal proof. Non-terminating or environment-dependent programs are reported as unverified, and each differential run also stops at a wall-clock limit of four seconds by default (request option verify_case_ms, up to sixty seconds) so a heavy payload cannot stall verification. Standard input is the only host channel modelled, and only as an empty stream; reading a file or the network stays unsupported."),
    );
    add(
        "environment-log",
        "Runtime environment log",
        Support::Supported,
        "When tracing is enabled, the sandbox records function calls, global reads and writes, table writes, standard-library calls, print output, yields and every text chunk the program passes to load/loadstring, with the source line of the operation. A global resolved through a table captured from getfenv is named too, which is how a VM usually reaches the host environment. A table read that produces nil is recorded with its key, and a failed run ends with an error event, so a class the VM looked up through a copied environment table is named even when that table is plain data at the MIR level. Reconstruction enables a bounded probe only when a loader remains after deterministic rewriting, so the chunks a script builds are reported as evidence without changing the verified output.",
        Some("The log is observation-only and bounded: at most 32 chunks are recorded per run and a chunk larger than 64 KiB is kept as a prefix. Captured chunks are never injected into the reconstructed program; the caller can choose to reconstruct one explicitly."),
    );
    add(
        "runtime",
        "Sandboxed Lua runtime",
        Support::Supported,
        "A step- and memory-limited interpreter with Lua 5.1-5.4 libraries, Luau buffers, vectors and bit32, metatables and a deterministic Roblox simulation. The library tables are shaped to the detected dialect: a Lua chunk has no Luau-only member or global and no Roblox layer, a Luau chunk has no io, package, load, integer-only math helpers or Lua debug introspection, and an undetected chunk keeps the union. Number-to-text follows %.14g formatting, and bit32 follows Luau's unsigned 32-bit semantics. A table constructor assigns fields in the dialect order: Luau stores in source order, while PUC Lua flushes a buffered list batch of at most 50 before the field that follows, so a repeated key picks the reference value and a keyed nil removes the key. Every string shares one live metatable whose __index is the string library, so getmetatable(\"abc\"), custom string members and __metatable protection behave like Lua. Numbers, booleans, functions, threads and nil share one metatable per type, and debug.getmetatable/debug.setmetatable read and replace them without honouring __metatable. Roblox utf8.graphemes, utf8.nfcnormalize and utf8.nfdnormalize use real grapheme clusters and canonical normalization; standalone Luau has only the byte-oriented 5.4 utf8 set. math.noise reproduces Luau's Perlin field exactly, math.frexp/ldexp are portable and exact across the subnormal range, math.clamp matches Luau's NaN behaviour, and string.format implements Luau's %* and the reference's C-library scan, so unused flags are ignored, %s is a C string once a modifier is present, a string of 100 bytes or more is appended whole without a precision, and width and precision are limited to two digits. os.time validates and normalizes a date table per dialect: Lua reads year, month and day before the optional fields, requires an exact integer and writes the normalized result back, while Luau reads sec through year, truncates with a C int cast, uses its own os_timegm and returns nil for a date before the epoch. Local time is UTC and the reference's host mktime range is not modelled. os.date zero-pads %U and %W, and math.randomseed returns both seed halves in Lua and nothing in Luau. A library argument error is worded for the dialect: Lua reports bad argument #N to the call-site name, while Luau reports invalid argument #N to the function's short name, missing argument #N to the short name when a type check hit a slot that was never filled, and a bare missing argument #N where the reference omits the check; a range or option error stays invalid even for an absent slot, matching the reference. <= and >= prefer __le and fall back to the swapped __lt comparison.",
        Some("Coroutines are eager: yield returns its arguments and the first resume runs the body to completion, so status reports dead and a second resume is refused; such a run is marked simulated. Coroutine suspension is planned in ROADMAP.md (M4). Host I/O entry points stay unavailable by sandbox design, and unsupported APIs are reported explicitly as budget, timeout or unsupported statuses."),
    );
    add(
        "luau-buffer",
        "Luau buffer library",
        Support::Supported,
        "buffer.create, fromstring, tostring, len, copy, fill, readstring, writestring, readbits, writebits and the fixed-width integer and float accessors run on a real byte-buffer value with Luau's zero-based offsets, bounds errors, truncating integer writes and native byte order.",
        Some("Buffers are non-primitive, so whole-program evaluation refuses to fold a returned buffer; a string or number derived from one can still fold."),
    );
    add(
        "luau-vector",
        "Luau vector library",
        Support::Supported,
        "vector.create, the component-wise arithmetic operators (+ - * / // and unary minus), x/X, y/Y, z/Z component reads, and magnitude, normalize, cross, dot, angle, floor, ceil, abs, sign, clamp, max, min, lerp, zero and one run on a real three-component value with single-precision components. type and typeof report vector, equality compares by value, and the missing/invalid argument, index, compare, length, call and concatenation errors match the reference interpreter.",
        Some("Components are immutable: a component write raises the reference error instead of storing. The vector library and value type are absent from the Lua surface."),
    );
    add(
        "roblox",
        "Roblox environment simulation",
        Support::Partial,
        "Instances, properties, signals, vectors, CFrames, task scheduling, JSON and deterministic geometry stubs are available to analysis.",
        Some("Raycasts, terrain and physics return documented empty results. Unknown members resolve to nil with a simulation note, never a fabricated value."),
    );
    add(
        "ai",
        "AI-assisted reconstruction",
        Support::Unsupported,
        "Reconstruction never calls a language model or cloud service; every rewrite is proven on the IR. Readable local names are a separate, explicit action: a local embedded model, a local .gguf file, GROQ, OpenRouter or a custom endpoint chosen in the workspace settings. Suggestions are cosmetic, sanitised, checked for collisions and verified like any other output.",
        Some("Naming runs only when the caller asks for it and is never part of deobfuscate, analyze, verify or run. Hosted providers are opt-in and receive only the evidence for the locals being named; the normal archives contain no model."),
    );
    out
}

/// Runtime notes surfaced to clients alongside results.
pub fn honesty_notes() -> Vec<&'static str> {
    vec![
        "Verification compares observable behavior on deterministic execution paths; it is not a formal equivalence proof.",
        "Programs whose behavior depends on the host environment, wall clock, randomness or a real Roblox DataModel cannot be fully reproduced.",
        "When the input cannot be parsed or reconstructed safely, the original text is preserved and the failure is reported.",
    ]
}
