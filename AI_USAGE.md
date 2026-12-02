# AI usage

BAKA recovers obfuscated Lua and Luau without a language model. This document is
the single reference for the one optional place where a model can appear, what
it is allowed to do, and what it never influences.

## Short answer

| Question | Answer |
| --- | --- |
| Does a model decide what a script means? | No. Parsing, analysis, rewrites, printing and verification are deterministic. |
| Does a model see the whole script? | No. It receives one short description of a single local at a time. |
| Is anything uploaded? | No. The model runs in-process, from a local file or from bytes embedded in the AI build; there is no network call. |
| Is AI enabled by default? | Only in the AI archives. The normal and developer archives contain no model backend. `BAKA-ai.exe` and `BAKA-dev-ai.exe` embed SmolLM2 and name locals by default; `--no-slm` (CLI) or `slm_enabled: false` (API) turns it off. |
| Can a model change program behaviour? | No. Its output can only choose the spelling of an already-reconstructed local; the result is verified exactly like any other output. |
| Why is it there at all? | To give locals whose spelling carries no meaning a readable label, after reconstruction has already finished. |

## The only model use: optional local naming

The engine pipeline is:

```text
parse -> lower -> analyze -> transform -> [optional naming] -> print -> verify
```

Only the bracketed step can use a model. It runs after every semantic rewrite and
before printing, and it is implemented by the `baka-rename` crate. Nothing flows
back into analysis or transform; the verifier sees the hint only as part of the
printed output it checks, exactly like every other code-generation decision.

- **Normal archives:** disabled. `BAKA.exe` and `BAKA-dev.exe` do not compile
  llama.cpp, contain no model and behave exactly as if the feature did not
  exist.
- **AI archives:** enabled. `BAKA-ai.exe` and `BAKA-dev-ai.exe` embed the
  SmolLM2 GGUF and run the naming step by default.
- **Opt-out:** pass `--no-slm` on the CLI or `slm_enabled: false` in an API
  request to skip naming even when the build embeds a model.
- **Source builds:** compile the `slm` cargo feature and pass a local GGUF file
  with `--slm-model <file.gguf>` (CLI) or `slm_model` (API), or compile
  `slm-embedded` to embed the model parts tracked under `models/`.
- **Local:** the model file is opened read-only on the same machine. An
  embedded model is written once to `%TEMP%\baka-naming-model` so llama.cpp can
  map it, then reused. There is no download, upload, telemetry or cloud
  service.

AI builds do not self-update: the normal release archive has no model, so
`BAKA update` refuses and asks for the matching AI archive instead.

## What the model receives

For one local at a time, `baka-rename` builds a short clause from that local's
evidence: its initializer, later assignments, member reads, calls, and flags such
as parameter, loop variable, closure capture or function. The local itself is
replaced by `?` in printed fragments. The clause is capped at 240 bytes.

The conversation is:

1. a system instruction to answer with one lowercase snake_case name;
2. two worked examples;
3. that one clause.

The model never receives the file as a whole, the file path, the execution
environment, or output of previous runs. A fragment can mention identifiers and
literals that occur in the expression being described, because that is the
evidence the question is about. The answer is limited to eight generated tokens.

## What the model may return

A completion is reduced to a single candidate identifier: ASCII snake_case,
2-40 characters, starting with a letter, not a stopword or question vocabulary.
Anything else is refused instead of coerced.

An accepted candidate is then validated against:

- Lua and Luau keywords;
- globals of the module;
- runtime builtins;
- every existing local name;
- names already suggested in this run.

Only a suggestion that survives every check is stored as a printer hint
(`Var.hint`). The printer sanitises the hint again, reserves builtin names and
suffixes collisions (`value`, `value2`, ...). All references to the local are
printed with the same chosen spelling.

## What is guaranteed

- **Reconstruction stays model-free.** Detection, constant propagation, folding,
  inlining, dispatcher recovery, loop unrolling, decoder evaluation,
  dead-code elimination, whole-program evaluation and closed-prefix evaluation
  never consult a model.
- **Verification is unchanged.** The named output is reparsed, re-lowered,
  printed to a fixed point and executed against the original under the same
  deterministic profiles. A naming hint cannot make `ok` true; it can only make
  the source easier to read.
- **A bad answer is harmless.** Rejected suggestions keep the original spelling.
  If the model is missing, unreadable or has no usable chat template, the engine
  emits `rename/unavailable`, continues with the deterministic reprint and still
  verifies normally.
- **Nothing is hidden.** The report exposes `rename.namer`, `rename.renamed`,
  `rename.skipped`, `rename.device` and `rename.unavailable`, plus
  `timings.rename_ms`. A feature-free build reports that the model backend is
  absent instead of silently ignoring the option.

## How to use it

The AI archive runs naming without any extra flag:

```powershell
.\BAKA-ai.exe deobfuscate script.lua
.\BAKA-ai.exe deobfuscate script.lua --no-slm   # deterministic reprint only
```

A source build can embed the model parts from `models/`:

```powershell
cargo build --release -p baka-cli --features slm-embedded
.\target\release\BAKA.exe deobfuscate script.lua
```

A source build can instead use a custom GGUF file:

```powershell
cargo build --release -p baka-cli --features slm
.\target\release\BAKA.exe deobfuscate script.lua `
  --slm-model C:\models\smollm2-360m-instruct-q4_k_m.gguf `
  --slm-device cpu --slm-threads 4
```

API request options:

| Field | Type | Default | Meaning |
| --- | --- | --- | --- |
| `slm_model` | string | null | server-local path to a GGUF file; overrides an embedded model |
| `slm_device` | string | `auto` | `auto`, `cpu` or `gpu` |
| `slm_threads` | int | null | CPU threads when the model runs on the CPU |
| `slm_enabled` | bool | null | false skips naming even when a model is embedded |

`auto` prefers a llama.cpp accelerator and falls back to the CPU; `gpu` fails
with a diagnostic when no accelerator exists; `cpu` always runs on the CPU.

## What the model is not used for

- deciding whether a script is obfuscated or which obfuscator produced it;
- choosing, ordering or approving rewrites;
- recovering strings, control flow, decoders or VM semantics;
- assigning the risk score or behavioural findings;
- verification or the `ok` verdict;
- any network request, cloud reconstruction service or model download.

## Code map

| Location | Role |
| --- | --- |
| `crates/baka-rename/src/lib.rs` | naming pass, validation, report types, embedded-model default |
| `crates/baka-rename/src/evidence.rs` | per-local evidence used for the question |
| `crates/baka-rename/src/slm.rs` | llama.cpp backend and embedded-model extraction |
| `crates/baka-rename/build.rs` | concatenates the tracked model parts for `embedded-model` |
| `models/README.md` | model source, licence, part checksums and reassembly |
| `crates/baka-core/src/lib.rs` | pipeline placement, timing and diagnostics |
| `crates/baka-api/src/lib.rs` | `slm_model`, `slm_device`, `slm_threads`, `slm_enabled` validation |
| `crates/baka-cli/src/main.rs` | `--slm-model`, `--slm-device`, `--slm-threads`, `--no-slm` |
| `crates/baka-codegen/src/lib.rs` | hint sanitisation, builtin reservation, collision suffix |
