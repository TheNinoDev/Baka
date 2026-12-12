<div align="center">

# BAKA

**Universal semantic recovery for obfuscated Lua and Luau.**

Parses. Proves. Rewrites. Prints. Verifies. — locally and deterministically. No model is involved in reconstruction ([details](AI_USAGE.md)).

<p>
  <a href="https://github.com/TheNinoDev/Baka/releases"><img src="https://img.shields.io/github/v/release/TheNinoDev/Baka?style=for-the-badge&label=release&color=2ea44f" alt="Latest release"></a>
  <a href="https://github.com/TheNinoDev/Baka/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/TheNinoDev/Baka/ci.yml?branch=main&style=for-the-badge&label=CI" alt="CI status"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/TheNinoDev/Baka?style=for-the-badge&label=license&color=blue" alt="MIT license"></a>
  <a href="https://github.com/TheNinoDev/Baka"><img src="https://img.shields.io/badge/Rust-1.85%2B-orange?style=for-the-badge&logo=rust&logoColor=white" alt="Rust 1.85+"></a>
  <a href="https://github.com/TheNinoDev/Baka/releases"><img src="https://img.shields.io/badge/platform-Windows%20x64%20%C2%B7%20Android-0078D6?style=for-the-badge&logo=windows&logoColor=white" alt="Windows x64 and Android"></a>
  <a href="AI_USAGE.md"><img src="https://img.shields.io/badge/AI-off%20by%20default-critical?style=for-the-badge" alt="No AI in reconstruction"></a>
</p>

<p>
  <a href="#quick-start">Quick start</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#capabilities">Capabilities</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="ARCHITECTURE.md">Architecture</a> ·
  <a href="ENGINE_CAPABILITIES.md">Capability matrix</a> ·
  <a href="AI_USAGE.md">AI usage</a> ·
  <a href="ROADMAP.md">Roadmap</a>
</p>

</div>

---

BAKA reconstructs obfuscated Lua and Luau programs by proving facts about their
data flow and control flow on a structured intermediate representation. It is
not a signature scanner, not an unpacker for one obfuscator family, and not a
wrapper around a language model. The only optional model use is a cosmetic
naming hint after reconstruction; see [AI_USAGE.md](AI_USAGE.md). Every rewrite
carries an explicit precondition,
and every result is checked by running the original and the generated program
side by side in a resource-limited sandbox.

If BAKA cannot prove a rewrite, it keeps the input. If verification fails, it
returns a faithful reprint and reports `ok = false`. There are no guessed
outputs.

## Why BAKA

| Principle | What it means in practice |
| --- | --- |
| **No AI in reconstruction** | Recovery is deterministic analysis; nothing is uploaded during recovery and no model decides what a script means. The normal archives contain no model. Separate AI archives embed SmolLM2 and can suggest readable names for already-reconstructed locals — cosmetic, local, and verified like any other output ([AI_USAGE.md](AI_USAGE.md)). An Upload or Report action sends text only when you press it. |
| **No obfuscator signatures** | There are no string fingerprints, name heuristics or per-family rules. Recovery comes from syntax, data flow and literal values. |
| **Proof-gated rewrites** | A transform runs only when its precondition is proven on the MIR; goto, captures, aliasing, metamethods and unknown globals force refusal. |
| **Differential verification** | Output is accepted only when it reproduces the original's returns, output and errors under deterministic execution profiles. |
| **Honest reporting** | `verified`, `unverified`, `rejected` and `error` are separate states. Only `verified` is success. |
| **Single executable** | The CLI, HTTP API and workspace are embedded in one `BAKA.exe`; the desktop window is drawn natively with Rune, and the Android package uses the system WebView. No Node, Python or JIT. |

## Demo

<table>
<tr><th>Input</th><th>Output</th></tr>
<tr><td>

```lua
local payload = "\100\102\110\113"
local function decode(s)
  local out = {}
  for i = 1, #s do
    out[i] = string.char(s:byte(i) - 3)
  end
  return table.concat(out)
end
print(decode(payload))
```

</td><td>

```lua
print("ackn")
```

</td></tr>
</table>

```text
verified lua | 197 -> 14 bytes | 4 changes | 47 ms
```

The decoder, the loop, the encoded payload and the call are all gone. The
result was verified by executing both programs, not by pattern-matching the
decoder or its strings.

## Quick start

### Prebuilt binary

Download `BAKA-v0.17.0-win64.zip` from
[Releases](https://github.com/TheNinoDev/Baka/releases), extract it, and either
double-click `BAKA.exe` for the desktop workspace or run:

```powershell
.\BAKA.exe .\script.lua        # writes .\script.deobf.lua
```

Every release ships four Windows archives:

| Archive | Executable | Purpose |
| --- | --- | --- |
| `BAKA-v0.17.0-win64.zip` | `BAKA.exe` | normal build, no model |
| `BAKA-v0.17.0-dev-win64.zip` | `BAKA-dev.exe` | adds `verify`, `serve`, `capabilities` and `bench` |
| `BAKA-v0.17.0-ai-win64.zip` | `BAKA-ai.exe` | normal build plus the embedded SmolLM2 naming model |
| `BAKA-v0.17.0-dev-ai-win64.zip` | `BAKA-dev-ai.exe` | developer commands plus the embedded naming model |

The AI archives embed the model, so they are much larger. They unlock the
Renamer tab and the AI settings section: naming is always an explicit action,
never part of reconstruction. Developer and AI builds do not self-update -
install the matching archive manually. See [AI_USAGE.md](AI_USAGE.md) for
exactly what the model does.

### Android APK

Every release also ships the workspace as an Android package (Android 7.0 or
newer):

| Asset | Contents |
| --- | --- |
| `BAKA-vX.Y.Z-android.apk` | normal build, no model, one universal APK |
| `BAKA-vX.Y.Z-ai-android-arm64-v8a.apk` | AI build with the embedded naming model, phones and tablets |
| `BAKA-vX.Y.Z-ai-android-x86_64.apk` | AI build for x86_64 emulators and devices |

The APK hosts the HTML/CSS/JS workspace in the system Android WebView and runs
the same engine on a loopback port. The AI package executes the naming
model on the CPU; the GPU backend stays Windows-only. Install the APK with the
system installer (it is not distributed through Google Play) and update by
installing a newer package: the in-app updater refuses to run on Android.

### Build from source

Requires Rust 1.85 or newer.

```powershell
cargo build --release -p baka-cli
.\target\release\BAKA.exe --version
```

Add `--features slm-embedded` for the AI build. It concatenates and embeds the
model parts tracked under `models/` and always compiles the Vulkan backend, so
the default AI build is GPU-capable; the normal build has no model and no
llama.cpp. The AI build needs the Vulkan SDK when compiling (set `VULKAN_SDK`).
The build produces one self-contained executable. The desktop window is drawn
by Rune on the GPU and needs no webview; the CLI and headless API run without a
window.

The Android package is the same `baka-desktop` crate built as a shared library.
It needs the Android SDK platform 37.0, build tools 37.0.0, NDK 29.0.13846066,
both Rust Android targets and Tauri CLI 2.13.0:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
export ANDROID_HOME=$HOME/Android/Sdk NDK_HOME=$ANDROID_HOME/ndk/29.0.13846066
cargo tauri android build --apk
cargo tauri android build --apk --features slm-embedded-cpu --split-per-abi
```

The generated Android project is tracked under
`crates/baka-desktop/gen/android`, so the manifest, launcher icons, network
security policy and Gradle signing configuration are source rather than build
output. Release signing reads `keystore.properties` beside the project; see
[RELEASING.md](RELEASING.md).

## Front ends

### CLI

```text
BAKA.exe [OPTIONS] [FILE] [COMMAND]

Commands:
  deobfuscate   Reconstruct a script and write NAME.deobf.lua
  analyze       Report structure, findings and metrics without rewriting
  run           Execute a script inside the sandbox
  fetch         Download source text with size and SSRF protections
  ui            Open the desktop workspace in its own window
  version       Print the version and check for updates
  update        Download and install the latest release
  guide         Show a guided tour of every command
```

The developer archives add `verify`, `serve`, `capabilities` and `bench`.

`BAKA --version`, `BAKA version` and every interactive command check the latest
GitHub release and print a one-line suggestion when a newer one exists. The
check is cached for six hours, and `BAKA_NO_UPDATE_CHECK=1` disables it.
`BAKA update` downloads the portable Windows archive, verifies it against the
SHA-256 digest GitHub publishes for that asset, replaces the running executable
and keeps the previous image as `BAKA.exe.old` until the next start. `--check` reports without
installing, `--json` prints the check result, and `--yes` skips the prompt.
Developer and AI builds refuse self-update because the normal archive lacks
their extra commands or model. A build up to 0.6.0 requires a `.sha256` sidecar
that later releases no longer publish; install the current release manually
once, after which the updater verifies the digest GitHub publishes for the
archive.

Common examples:

```powershell
# Reconstruct: writes sample.deobf.lua next to the input
BAKA.exe sample.lua

# Short alias, print instead of writing a file
BAKA.exe deobf sample.lua --stdout

# Full JSON report, including pass counts and verification evidence
BAKA.exe deobfuscate sample.lua --json

# Structure, metrics and behavioral risk findings
BAKA.exe analyze sample.lua

# Execute untrusted code inside the sandbox
BAKA.exe run sample.lua --json

# Record the environment log: calls, globals, output and chunks built at runtime
BAKA.exe run sample.lua --trace full

# Fetch a remote source with SSRF protection, then reconstruct
BAKA.exe deobfuscate --url https://example.com/script.lua
```

Exit codes and the report schema are documented in [API.md](API.md) and the
CLI's `--help`.

### Headless API

The HTTP API ships in both developer archives:

```powershell
BAKA-dev.exe serve --bind 127.0.0.1:8787
BAKA-dev.exe serve --token $env:BAKA_API_TOKEN   # require a bearer token
```

```powershell
curl -X POST http://127.0.0.1:8787/api/v1/deobfuscate `
  -H "Content-Type: application/json" `
  -d '{"source":"local a = 2 * 3 + 4; print(a)","filename":"sample.lua"}'
```

The server exposes `/health`, `/api/v1/capabilities`, `/deobfuscate`,
`/analyze`, `/verify`, `/run`, `/fetch`, `/share` for an explicit
`pastefy.app` upload, background jobs with cancellation and server-sent
progress events. Requests are bounded by fixed worker pools
and a 600-second default limit; `--token` requires
`Authorization: Bearer <token>` on everything except `/health`. See
[API.md](API.md) for the full schema.

### Desktop workspace

Double-click `BAKA.exe`, or run:

```powershell
BAKA.exe ui
```

The workspace opens in its own native window, drawn by Rune on the GPU with the
engine running in the same process, never in a browser tab and with no WebView2
dependency: live progress, diagnostics with jump-to-line, analysis tables, a
verification view, the capability matrix, file opening and drag-and-drop, URL
loading and local persistence. The Upload button in either pane header sends the
visible input or output to `pastefy.app` as an unlisted paste, and Report opens
the obfuscation issue form already filled with the run's version, language,
status and diagnostics, with optional input and output paste links attached.
Both are explicit actions; reconstruction itself never leaves the machine. The
window checks for a newer release at startup; the About dialog shows the result
and, when one exists, an Update now button that downloads, verifies and installs
it, and the new version takes effect on the next start.

### Android workspace

The APK opens the HTML workspace full screen in the Android WebView. The
activity is edge-to-edge, the system bars and keyboard pad the page, the desktop
title bar and window buttons are hidden, and the two editor panes stack
vertically on a phone. Open and Load URL work through the system file picker
and the engine fetcher; Copy uses the clipboard, and Download/Export writes the
file to `Downloads/BAKA` through a small native bridge because Android WebView
has no download manager for Blob URLs. Upload and the GitHub report open their
links through a browser intent. The About dialog states that updates are
installed as a newer APK.

## How it works

```text
                     ┌──────────────┐
  source ──► parse ──►│ structured   │──► analyze ──► transform (fixpoint)
                     │ MIR          │                     │
                     └──────────────┘                     │
                                                          ▼
        verified output ◄── verify ◄── print (Lua/Luau) ◄──┘
              │
              └── on any doubt: faithful reprint, ok = false
```

1. **Parse** the union of Lua 5.1-5.4 and Luau into an AST.
2. **Lower** to a structured MIR with globally unique variables and functions,
   explicit evaluation order and resolved captures.
3. **Analyze** definitions, reads, captures, the call graph, metrics and
   behavioral findings.
4. **Transform** to a fixpoint: constant propagation and folding, table
   folding, decoder evaluation, inlining, loop unrolling, dispatcher recovery,
   closed-region evaluation, whole-program evaluation and DCE.
5. **Print** precedence-aware source in Lua or Luau.
6. **Verify** by reparsing, re-lowering, checking the printer fixed point and
   executing original and output under deterministic profiles.
7. **Report** status, timings, diagnostics, pass counts and evidence.

| Crate | Responsibility |
| --- | --- |
| `baka-parser` | Lua 5.1-5.4 + Luau lexer, parser, AST, dialect detection |
| `baka-ir` | structured MIR and AST-to-MIR lowering |
| `baka-analysis` | facts, call graph, metrics, findings, behavioral risk |
| `baka-transform` | proof-gated rewrite passes |
| `baka-codegen` | precedence-aware Lua/Luau printer |
| `baka-verify` | reparse, fixed point, sandboxed differential execution |
| `baka-runtime` | bounded MIR interpreter, standard library, Roblox simulation |
| `baka-fetch` | hardened HTTP(S) fetching with SSRF and size limits |
| `baka-update` | release check, checksum verification and self-replacement |
| `baka-diagnostics` | stable diagnostic codes and caret rendering |
| `baka-core` | engine orchestration and report schema |
| `baka-api` | axum router, job store, SSE, embedded workspace |
| `baka-cli` | argument parsing, terminal output, benchmark suite |
| `baka-ui` | workspace assets compiled into the binary |
| `baka-desktop` | native Rune desktop window with the engine in process, and the Android Tauri package against a loopback API |

The dependency direction is acyclic:
parser → ir → analysis → transform → codegen → verify → core → api/cli.

## Verification

A rewrite is not considered done when the code prints; it is done when the
sandbox reproduces the original's observable behavior.

| Status | Meaning |
| --- | --- |
| `verified` | Structural checks passed and every differential profile matches. |
| `unverified` | Output was produced, but verification was disabled or inconclusive. Not a success claim. |
| `rejected` | Verification found a difference; the faithful reprint is returned instead. |
| `error` | The input could not be processed. |

Verification executes both programs with bounded steps, memory and output, no
filesystem, no process and no network access. The original is run twice per
profile to detect nondeterminism. A tabled result is compared by rendering its
array and hash contents, its length border, its read-only flag and its
metatable's own contents; a cycle becomes a cycle marker, while a table whose
keys carry identity (a table, function or userdata key) and a function-valued
field are compared only coarsely, because those identities cannot be equal
across two runs. This is path-based evidence, not a formal proof.

## Proof against known obfuscators

Honest coverage, not a marketing claim. **Reconstructed** means the payload is
decoded to readable Lua/Luau and verifies against the original. A `verified`
report alone is not enough: a simplified loader can verify while its payload is
still an encoded VM blob.

| Obfuscator | Version | Reconstructed | What actually happens |
| --- | --- | --- | --- |
| Luraph | 15.2 | **None** | BAKA rewrites the loader to 6,571 lines (413,437 bytes) after 222 rewrites, but the payload stays an encoded VM blob rather than Lua source. Both the original and the output exhaust the sandbox's 5,000,000-step budget on every profile, so verification is inconclusive and the report is `unverified`. The unflattener turns 8 dispatch loops into straight-line code (v0.15.2 flattened 3). No readable Luau is recovered. |
| Luraph | 14.9 | **None** | BAKA rewrites the loader to 35,335 lines (3,941,153 bytes) with 1,898 rewrites, but a single 2.2 MB quoted string still holds the encoded payload and the VM bootstrap still runs it. Verification is inconclusive, so the report is `unverified`. No readable Luau is recovered. |
| MoonSec | V3 | Not tested | No sample in the corpus yet. |
| IronBrew | 2 | Not tested | No sample in the corpus yet. |

Both Luraph samples are committed:
[`samples/luraph/15.2/sample.lua`](samples/luraph/15.2/sample.lua)
(283,581 bytes, SHA-256
`f4185968c47329c464877c04e693ee343f0b5901d969b8061601e4aa3e60de0d`) and
[`samples/luraph/14.9/sample.lua`](samples/luraph/14.9/sample.lua)
(2,635,158 bytes, SHA-256
`65e32dd1afad0785c2f59a277c388ae3ed4dc14346afe44f176ae355c9c95da6`).
Corpus rules and update policy are in
[samples/README.md](samples/README.md); the method and evidence are in
[BENCHMARKS.md](BENCHMARKS.md#known-obfuscator-coverage).

## Capabilities

The authoritative matrix lives in
[ENGINE_CAPABILITIES.md](ENGINE_CAPABILITIES.md) and is printed by
`BAKA-dev.exe capabilities`. It tracks 29 capabilities with explicit limits
(10 supported, 18 partial, 1 unsupported) across parsing, MIR,
analysis, transforms, runtime fidelity, verification, fetching and the front
ends. Planned means specified in the roadmap and not implemented yet; the input
is preserved until it is.

Recovery highlights:

- **Constants and branches** — flow-sensitive propagation, arithmetic,
  comparison, concat, bitwise and boolean folding, branch refinement, DCE.
- **Tables** — a single-definition literal table is tracked through literal-key
  stores and reads, `t[#t + 1]` appends, `#t`, `table.concat`, `rawget`,
  `rawlen`, `rawset`, `table.insert`/`remove`/`sort`/`move` and a modelled
  `__index` prototype at any nested literal-key depth, so `vm.code[1]` and
  `#vm.code` fold after a write or a mutating statement. Handing a nested table
  out — by value, computed key, `table.unpack` or a move — makes only the cells
  the model can no longer prove unknown. Table-valued results are rebuilt as
  constructors, and a table declared empty and filled by a straight-line prefix
  of literal stores is folded like an inline literal.
- **Decoders** — pure closures and callbacks executed in the sandbox against
  literal arguments, including `gsub` replacement maps and function callbacks.
- **Whole-program evaluation** — closed, pure chunks folded to their returned
  values and replayed output; order-independent table reductions certified by
  the runtime integer type, and construction loops that fill a fresh table with
  one distinct key per entry.
- **Closed-region evaluation** — every deterministic region of an impure chunk
  folds into literal locals and replayed output, including order-independent
  table folds and construction loops before a host boundary.
- **Control flow** — literal dispatchers and state machines linearised,
  numeric/while/repeat loops unrolled, backward-goto loops traced, single-use
  helpers inlined.
- **Dynamic code** — `load`/`loadstring` of literal text executed in the sandbox
  with closures, globals and recursion preserved. A bounded probe captures the
  chunks a script builds at runtime, and an optional loaded-code depth
  reconstructs each captured chunk and follows a loader inside it one stage per
  level.
- **VM interpretation** — a closed interpreter that decodes a byte string and
  returns a primitive is executed and replaced by that primitive without an
  opcode table.
- **VM instruction lifting** — a bounded `while` or `repeat`, including a
  `while true` body with a leading exit guard or a one-test choice that breaks
  or returns, whose counter, bound and opcode stream are literal is specialised
  into the arms the stream actually selects. A handler-table dispatch whose
  table and handlers are proven literal is replaced by the copied handler
  bodies. The counter may be a Lua integer or an integral Luau number, as a
  local, in one literal cell of a confined table (`while st[1] <= #code` with
  `local pc = st[1]` in the body), or as a decreasing counter. The stream may
  be a direct literal table or a field reached through literal keys
  (`local vm = { code = {...} }; local op = vm.code[pc]`), with every table on
  the path a constructor of literals or further such constructors that never
  escapes as a value. A stream element read through one pure local decoder
  (`local function dec(x) ... end; local op = dec(code[pc])`) folds per
  iteration when the decoder captures only proven literal locals and its body
  (straight-line locals, then one return) lies in the closed constant domain. The instruction set is
  never named: the pass reads the program's own comparisons and copies each
  selected arm with that iteration's counter and opcode literals. A runtime-dependent read, a cell table that
  escapes or a store to the cell outside the terminal advances, a function with
  a goto or label, or a module that loads code or indexes `_G` or `_ENV` leaves
  the loop untouched.
- **Dispatch-table handlers** - a call through a provably stable literal
  handler table is replaced by the exact handler body, preserving visible
  upvalues, handler-to-handler chains, loop early returns, the handler's
  return arity, a fixed vararg argument list, the explicit `vm.step(vm, ...)`
  spelling, plain `ops[1](vm)` calls to literal integer or positional keys,
  tables filled by consecutive `function vm:step()` or `t[1] = function`
  stores or from a single-definition local function, and captured tables in
  modules without environment or debug introspection, and without `_G` or
  `_ENV` indexing.

What BAKA does **not** claim:

- A VM whose counter, bound or opcode read depends on runtime input is executed
  and folded, not lifted back to readable instructions.
- A yield inside a native library callback raises the reference C-boundary
  error; `pcall` and `xpcall` stay yieldable, the `xpcall` handler does not.
  In Luau, a yield inside a VM-invoked metamethod is refused the same way
  (except `__call`); the Lua dialect allows it.
- Roblox geometry (raycasts, terrain, physics) returns documented empty results.
- Verification is path-based evidence on deterministic inputs, not a formal proof.

## Benchmarks

The developer binary ships the reproducible benchmark suite:

```powershell
.\BAKA-dev.exe bench --runs 5
.\BAKA-dev.exe bench --runs 5 --json
```

Current release results on the reference machine (AMD Ryzen 5 5500, Windows 11):
35,836 bytes processed in 72.34 ms, **0.50 MB/s per full pipeline pass**
including verification. All seven workloads verified. Results, per-stage
breakdowns and reproduction instructions are in [BENCHMARKS.md](BENCHMARKS.md).

## Testing

CI runs `cargo test --workspace --locked` on every push and pull request. A
green GitHub Actions run is the only accepted evidence; a local run may diagnose
a failure but never proves one fixed.

The suite contains over 900 test functions across 16 crates, including:

- pipeline tests for every transform, with positive and refusal cases;
- a randomized obfuscation suite that generates dispatchers, loops, decoders
  and payloads from random opcode maps;
- a printer round-trip fuzzer and a 20,000-case stress run;
- HTTP integration tests for the API, jobs and SSE;
- an Android workflow that builds both APK variants, verifies the packages and
  launches the standard APK in an emulator;
- an optional Lua 5.4 differential oracle (`crates/baka-runtime/tests/lua_oracle.rs`)
  that runs a conformance corpus against a real `lua` binary when one is
  available and skips honestly when it is not.

## Security model

Analyzed scripts are never executed on the host. The sandbox has bounded steps,
stack depth, memory, string and output budgets, and no filesystem, process or
network access. `require` returns an empty table with an unsupported note,
`loadfile` and `dofile` are refused, `getfenv`/`setfenv` are modelled over live
closures, and network fetching is a separate hardened client with SSRF
protection, per-hop redirect validation and a body cap. The API binds to
loopback by default and runs engine work on fixed pools.

Bugs in a deobfuscator are still bugs. Do not execute reconstructed output from
an untrusted source outside a sandbox.

## Repository layout

```text
crates/
  baka-parser/      lexer, parser, AST, dialect detection
  baka-ir/          MIR and lowering
  baka-analysis/    facts, call graph, metrics, findings
  baka-transform/   rewrite passes
  baka-codegen/     Lua/Luau printer
  baka-verify/      differential verification
  baka-runtime/     sandboxed interpreter and libraries
  baka-fetch/       hardened HTTP(S)
  baka-diagnostics/ shared diagnostic type
  baka-core/        engine and report
  baka-api/         HTTP API and embedded workspace
  baka-cli/         CLI and benchmarks
  baka-ui/          workspace assets
  baka-desktop/     native Rune desktop and Android window
    gen/android/    tracked Android project (manifest, icons, Gradle signing)
samples/
  README.md         known-obfuscator corpus rules, manifest and status
  luraph/15.2/      versioned sample, immutable test input
docs:
  ARCHITECTURE.md   engine design and invariants
  ENGINE_CAPABILITIES.md  authoritative capability matrix
  ROADMAP.md        milestones, failure backlog and known limits
  BENCHMARKS.md     reproducible performance history
  API.md            HTTP API reference
  AI_USAGE.md       what the optional local model does and does not do
  CHANGELOG.md      release history
  RELEASING.md      release checklist and version cadence
  AGENTS.md         binding operating rules for maintainers and agents
  CONTRIBUTING.md   issue and pull request workflow
  SECURITY.md       private vulnerability reporting
```

## Contributing

Issues and pull requests are welcome. Before changing the engine, read
[CONTRIBUTING.md](CONTRIBUTING.md), [AGENTS.md](AGENTS.md) and
[ARCHITECTURE.md](ARCHITECTURE.md). The [wiki](https://github.com/TheNinoDev/Baka/wiki)
holds the short issue, development, release and security guides. The hard rules
are short: never execute untrusted code outside the sandbox, never fake a
result, never add an obfuscator signature or a sample-specific fix, and keep
the capability matrix current.

- [Software issue](https://github.com/TheNinoDev/Baka/issues/new?template=software.yml) -
  a defect, regression, documentation error or feature in BAKA itself.
- [Obfuscation issue](https://github.com/TheNinoDev/Baka/issues/new?template=obfuscation.yml) -
  a sample that is still unreadable or only simplified; attach the original and
  the BAKA output.
- [Security report](SECURITY.md) - privately, never as a public issue.

Every pull request is expected to keep the workspace warning-free and include a
refusal test for any new rewrite. CI runs the full workspace suite and the AI
build check; a green GitHub Actions run is the only accepted test evidence.

## License

MIT © 2026 TheNinoDev. See [LICENSE](LICENSE).
