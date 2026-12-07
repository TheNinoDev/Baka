# AI usage

BAKA recovers obfuscated Lua and Luau without a language model. This document is
the single reference for the optional naming step, what it may do, and what it
never influences.

## Short answer

| Question | Answer |
| --- | --- |
| Does a model decide what a script means? | No. Parsing, analysis, rewrites, printing and verification are deterministic. |
| Does a model see the whole script? | No. It receives one short description of a single local at a time. |
| When does a model run? | Only when you press **Rename** in the workspace (AI build) or call `POST /rename`. Never during deobfuscation, `analyze`, `verify` or `run`. |
| Is anything uploaded? | With the embedded or custom local model, no: the model runs in-process and no network call is made. With GROQ, OpenRouter or a custom HTTP provider you chose, only the per-local naming questions are sent to that provider. |
| Is AI enabled by default? | No. The normal and developer archives contain no model backend and no AI tab. The AI archives embed SmolLM2 but still rename only on demand. |
| Can a model change program behaviour? | No. Its output can only choose the spelling of an already-reconstructed local; the result is verified exactly like any other output. |
| Why is it there at all? | To give locals whose spelling carries no meaning a readable label, after reconstruction has already finished. |

## The only model use: explicit local renaming

The engine pipeline is:

```text
parse -> lower -> analyze -> transform -> print -> verify
```

Naming is not a pipeline stage. It is a second, explicit pass over the already
reconstructed source:

```text
reconstructed source -> parse -> lower -> per-local questions -> print -> reparse
```

It is implemented by the `baka-rename` crate and exposed by the workspace
**Renamer** tab and `POST /rename`. Nothing flows back into analysis or
transform, the deterministic output is never replaced, and the shortened
per-local questions are the only data a model ever sees.

- **Normal archives:** no model backend at all. `BAKA.exe` and `BAKA-dev.exe`
  never expose the Renamer tab and refuse `POST /rename` with a clear
  `rename/unavailable` error.
- **AI archives:** `BAKA-ai.exe` and `BAKA-dev-ai.exe` embed SmolLM2 and accept
  the Renamer action. They do not rename automatically, and they do not
  self-update: the normal archive has no model, so `BAKA update` asks for the
  matching AI archive instead.
- **Android AI package:** `BAKA-vX.Y.Z-ai-android-*.apk` embeds the same model
  and exposes the Renamer tab. It always runs on the CPU, because Android builds
  carry no Vulkan backend, and it updates by installing a newer APK.
- **Source builds:** compile `slm-embedded` to embed the tracked model; it
  always includes the Vulkan backend, so the default AI build is GPU-capable.
  Use `slm` for a CPU-only build with a GGUF file from the machine, or add `gpu`
  to that build for Vulkan. The Android AI flavour uses `slm-embedded-cpu`,
  the same embedded model without the GPU backend.
- **Local:** the model file is opened read-only on the same machine. An embedded
  model is written once to `%TEMP%\baka-naming-model` (the application cache on
  Android, selected by `BAKA_MODEL_CACHE`) so llama.cpp can map it, then
  reused.

## Providers

The workspace **Settings → AI** tab selects one provider:

| Provider | Model | Transport |
| --- | --- | --- |
| Local — embedded model (default) | SmolLM2-360M-Instruct Q4_K_M from the AI build | in-process llama.cpp |
| Local — custom GGUF file | the `.gguf` you pick; other files are refused | in-process llama.cpp |
| GROQ | picked automatically from the free fast models the key can see | `https://api.groq.com/openai/v1` |
| OpenRouter | `openrouter/free`, latency-sorted, reasoning disabled | `https://openrouter.ai/api/v1` |
| Custom | the model ID you type | the endpoint and headers you type |

Hosted keys are stored in the browser profile (`localStorage`) and sent only to
the provider you selected. They are never written to a log, the report, the
repository or a release. A custom provider may leave the key empty; anonymous
endpoints are supported.

Only a GGUF file is accepted for a local custom model. The file picker filters
`.gguf`, and the API refuses any other extension instead of trying to load it.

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
evidence the question is about. The answer is limited to 48 generated tokens.

For a hosted provider, that conversation is the request body. No file, path,
script text, report or key is added. If you do not want any network request, keep
one of the local providers selected.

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
  dead-code elimination, whole-program evaluation and closed-region evaluation
  never consult a model. The Renamer only accepts a source that has already been
  reconstructed and verified.
- **Verification is unchanged.** The named output is reparsed and re-lowered; a
  hint cannot make `ok` true, and the deterministic output stays available.
- **A bad answer is harmless.** Rejected suggestions keep the original spelling.
  If the model is missing, unreadable, has no usable chat template or the
  provider fails, the action reports the error and the source is unchanged.
- **Nothing is hidden.** The response exposes `namer`, `model`, `device`,
  `renamed`, `skipped`, `unavailable` and `elapsed_ms`. A feature-free build
  reports that the backend is absent instead of silently ignoring the request.

## GPU use

The local backend asks llama.cpp for every accelerator device it knows and picks
a dedicated GPU over an integrated one, then the device with the most free
memory. Every layer is offloaded (`n_gpu_layers = 16384`) and the device name is
reported in the Renamer result.

- `auto` (default): GPU when the build and the machine provide one, otherwise
  CPU. The reported device says which one was used.
- `gpu`: refuses with a diagnostic instead of silently falling back to the CPU.
- `cpu`: always the CPU; useful when the GPU is busy.

A build without an accelerator backend cannot use a GPU. The `gpu` cargo feature
compiles llama.cpp's Vulkan backend and requires the Vulkan SDK (`VULKAN_SDK`)
at build time; the Vulkan runtime is shipped by the graphics driver. The release
workflow builds the AI archives with `gpu` so the shipped AI builds use the
graphics card when one is available.

## How to use it

In the AI build, press **Rename** in the Renamer tab (or open the tab; opening it
is the explicit action). The result and the per-local diff appear beside the
reconstructed source.

API:

```http
POST /api/v1/rename
{ "source": "...", "provider": { "kind": "local" } }
```

Provider objects:

```json
{ "kind": "local" }
{ "kind": "local-gguf", "path": "C:\\models\\model.gguf", "device": "auto", "threads": 8 }
{ "kind": "groq", "api_key": "gsk_...", "model": "auto" }
{ "kind": "openrouter", "api_key": "sk-or-...", "model": "openrouter/free" }
{ "kind": "custom", "model": "my-model", "endpoint": "https://example.test/v1/chat/completions", "api_key": "...", "headers": ["X-Example: 1"] }
```

A source build can embed the tracked model:

```powershell
cargo build --release -p baka-cli --features slm-embedded
```

Or use a custom GGUF file and the Vulkan backend:

```powershell
cargo build --release -p baka-cli --features slm,gpu
```

## What the model is not used for

- deciding whether a script is obfuscated or which obfuscator produced it;
- choosing, ordering or approving rewrites;
- recovering strings, control flow, decoders or VM semantics;
- assigning the risk score or behavioural findings;
- verification or the `ok` verdict;
- automatic naming during any command.

## Code map

| Location | Role |
| --- | --- |
| `crates/baka-rename/src/lib.rs` | naming pass, validation, report types, embedded-model default |
| `crates/baka-rename/src/prompt.rs` | shared system prompt, examples and evidence rendering |
| `crates/baka-rename/src/evidence.rs` | per-local evidence used for the question |
| `crates/baka-rename/src/slm.rs` | llama.cpp backend, device selection and embedded-model extraction |
| `crates/baka-rename/build.rs` | concatenates the tracked model parts for `embedded-model` |
| `models/README.md` | model source, licence, part checksums and reassembly |
| `crates/baka-core/src/lib.rs` | `rename_source`, `local_namer`, `RenameOutcome` |
| `crates/baka-api/src/rename.rs` | local, GGUF, GROQ, OpenRouter and custom providers |
| `crates/baka-api/src/lib.rs` | `/rename`, `/rename/models`, settings and window routes |
| `crates/baka-ui/assets/app.js` | Renamer tab, settings dialog and provider forms |
| `crates/baka-codegen/src/lib.rs` | hint sanitisation, builtin reservation, collision suffix |
