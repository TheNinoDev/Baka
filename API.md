# API.md

The BAKA engine is available over HTTP for headless integrations. The same JSON
contract backs the desktop and Android workspaces and the CLI's `--json` output.

## Running the server

```powershell
.\\BAKA.exe serve                 # headless, 127.0.0.1:8787
.\\BAKA.exe serve --bind 0.0.0.0:9000
.\\BAKA.exe serve --token $env:BAKA_API_TOKEN
.\\BAKA.exe serve --timeout-seconds 120
.\\BAKA.exe ui                    # start and open the workspace
.\\BAKA.exe ui --bind 127.0.0.1:8788 --no-open
```

The server binds to loopback by default. A token is optional: without
`--token` (or `BAKA_API_TOKEN`) every local caller is accepted. When a token is
set, every route except `/health` requires
`Authorization: Bearer <token>`; missing or wrong credentials return
`401 auth/required` or `auth/invalid` with a `WWW-Authenticate: Bearer`
header. The bundled workspace asks for the token once and keeps it only in
`sessionStorage`; it polls job status instead of using SSE because
`EventSource` cannot send a header. A token is not transport encryption: put a
TLS reverse proxy in front of a non-loopback bind.

Every engine request has a 600-second server limit by default. Set
`--timeout-seconds 0` to wait indefinitely. A request past the limit returns
`504 server/timeout`; a reconstruction is asked to cancel and stops at its next
stage boundary, while a stage that has already started is allowed to finish.

## Conventions

- All API routes live under `/api/v1` except `/health`.
- Requests and responses are `application/json; charset=utf-8`.
- Unknown JSON fields in a request are ignored; invalid enum values return 400.
- Request bodies are limited to 64 MiB; source text to 32 MiB.
- Supply exactly one of `source` or `url`; both at once is `400 request/ambiguous`.
- Heavy work runs on bounded pools. At most four synchronous engine requests run
  at once; a request beyond that is refused with `429 server/busy` instead of
  queueing unbounded blocking work. Background jobs run on two engine workers
  with four pending slots (`429 server/busy` beyond that).
- Retry a `429` after a short delay. The envelope carries the stable code
  `server/busy` in `error.code`.
- Engine requests return `504 server/timeout` after the server limit. The
  semaphore slot is held until the engine actually stops, so a timeout cannot
  silently raise the concurrency limit.

## GET /health

```json
{
  "status": "ok",
  "version": "0.17.0",
  "engine": "baka",
  "uptime_ms": 1234,
  "requests": 7,
  "auth_required": false,
  "request_timeout_ms": 600000,
  "features": { "renamer": false, "desktop": false, "mobile": false }
}
```

`features.renamer` is true only in a build that embeds the local naming model
(the AI archives, including the Android AI package); `features.desktop` is true
when the window-control host is available. `features.mobile` is a compile-time
constant, true in an Android or iOS package. The workspace uses `renamer` to
decide whether to show the Renamer tab and the AI settings section, and
`mobile` to hide the desktop title bar, hide the updater and route exports
through the native bridge. `auth_required` says whether a bearer token is
configured; `request_timeout_ms` is `null` when the limit is disabled.

## GET /api/v1/capabilities

Returns the capability matrix, supported formats, honesty notes and limits.

```powershell
Invoke-RestMethod http://127.0.0.1:8787/api/v1/capabilities
```

## GET /api/v1/update

Compares the running version with the latest GitHub release. The answer is
cached for six hours; append `?force=1` (or `?force=true`) to ask again. A
network failure returns `502` with `error.code = "update/unavailable"`. When
`BAKA_NO_UPDATE_CHECK=1` is set, the cached path returns `409 update/disabled`;
an explicit `?force=1` still checks. A packaged Android build returns
`409 update/unsupported` because only installing a newer APK updates it.

```json
{
  "current": "0.6.0",
  "latest": "0.17.0",
  "available": true,
  "release": {
    "tag": "v0.17.0",
    "version": "0.17.0",
    "name": "BAKA 0.17.0",
    "notes": "...",
    "url": "https://github.com/TheNinoDev/Baka/releases/tag/v0.17.0",
    "publishedAt": "2026-12-05T00:00:00Z",
    "assetName": "BAKA-v0.17.0-win64.zip",
    "assetUrl": "https://github.com/.../BAKA-v0.17.0-win64.zip",
    "assetSize": 12345678,
    "assetSha256": "d0f4cfeac4b3bccf538e08252dcd5361bc011a57f7d69c6a59ca42cbac853042"
  }
}
```

When the running version is current, `available` is `false` and `release` is
`null`.

## POST /api/v1/update/apply

Downloads the archive, verifies the SHA-256 digest GitHub publishes for it, extracts the single
`BAKA.exe` member and replaces the running executable. The previous image is
kept as `BAKA.exe.old` until the updated front end is actually running (the
desktop window exists or the server listener is bound). The process then exits
and restarts the same front end. The request must come from a loopback client
and send `Content-Type: application/json`; its `Host` header must be
`localhost`, a loopback IP literal, or a name listed in `BAKA_ALLOWED_HOST`, and
a present `Origin` header must match that host. The peer check is what keeps a
`--bind 0.0.0.0` server from accepting a remote install that copies a loopback
name into `Host`. Development builds return
`409 update/development-build` instead of replacing themselves with a release
image that lacks their commands, and packaged Android builds return
`409 update/unsupported`.

```json
{ "installed": "0.17.0", "restarting": true }
```

Failures return `409 update/up-to-date`, `update/in-progress`,
`update/development-build` or `update/unsupported`, `415
update/unsupported-media-type`, `403
update/forbidden-peer` / `update/forbidden-host` / `update/forbidden-origin`,
`502 update/unavailable`, or `500 update/install-failed` /
`update/restart-failed`. The running executable is left untouched unless the
digest matches and extraction succeeds. A crash between the two renames of
the switch leaves `BAKA.exe.recover.cmd` beside `BAKA.exe.new` and
`BAKA.exe.old`; running it promotes the verified new image or restores the old
one. Installing requires write access to the directory that contains `BAKA.exe`.

## POST /api/v1/deobfuscate

Request:

```json
{
  "source": "local a = 2 * 3 + 4\nreturn a\n",
  "filename": "sample.lua",
  "options": {
    "mode": "clean",
    "dialect": "match-input",
    "verify": true,
    "differential": true,
    "evaluate_calls": true,
    "inline": true,
    "whole_program": true,
    "closed_region": true,
    "indent": 2,
    "max_rounds": 16,
    "compare_profiles": 5,
    "max_steps": 5000000,
    "verify_case_ms": 4000
  }
}
```

`source` and `url` are mutually exclusive; exactly one is required. When `url` is
used the server fetches the text with the same SSRF and size protections as the
CLI.

`options` fields:

| Field | Type | Default | Notes |
| --- | --- | --- | --- |
| `mode` | string | `clean` | `faithful`, `clean`, `aggressive`, `analysis` |
| `dialect` | string | `match-input` | `match-input`, `lua`, `luau` |
| `verify` | bool | true | run the verifier |
| `differential` | bool | true | execute original and output |
| `analysis` | bool | true | collect pre-transform metrics |
| `indent` | int | 2 | 1-8 |
| `blank_lines` | bool | true | blank lines between blocks |
| `emit_types` | bool | true | keep Luau type annotations in the output |
| `max_rounds` | int | 16 | 1-64 |
| `evaluate_calls` | bool | true | decoder evaluation |
| `inline` | bool | true | single-return inlining |
| `unroll` | bool | true | unroll short literal-bound numeric loops |
| `whole_program` | bool | true | fold a closed, pure main chunk to its primitive result and replayed output |
| `closed_region` | bool | true | fold every deterministic region of an impure chunk into literal locals |
| `fallback_on_mismatch` | bool | true | return the reprint on mismatch |
| `compare_profiles` | int | 5 | 1-16 |
| `max_steps` | int | 5000000 | 1000-500000000; pins an exact sandbox budget. Left at the default, verification and `/run` grant 512 steps per source byte (5,000,000 floor, 500,000,000 ceiling), while the closed-program and closed-region probes keep the fixed default |
| `verify_case_ms` | int | 4000 | 100-60000; wall-clock limit for each differential verification run. Left at the default, it is derived from the automatic step budget at 8,000 steps per millisecond (4,000 ms floor, 60,000 ms ceiling) |
| `dynamic` | bool | true | probe `load`/`loadstring` in the sandbox when a loader survives and return the captured chunks as evidence |
| `dynamic_depth` | int | 0 | 0-4; reconstruct each captured chunk this many levels below the input. Zero keeps the captured text as evidence only |
| `place_id` | int | 0 | `game.PlaceId` in the loader probe and differential verification; negative values clamp to 0 |
| `game_id` | int | 0 | `game.GameId` in the loader probe and differential verification; negative values clamp to 0 |
| `trace` | string | `off` | `off`, `summary` or `full`; `/run` only |
| `trace_cap` | int | 20000 | 64-2000000 trace events kept |

With `dynamic_depth` above zero the engine reconstructs at most 16 captured
chunks per request, summed across every stage. A chunk that is itself a loader
is probed again one stage lower, so `dynamic_depth: 2` follows one loader
inside a captured chunk. A chunk whose captured text is a prefix of a longer
text is reported but not reconstructed, and a chunk the sandbox refused to
compile stays text. The reconstruction of a chunk has its own status and is
never inserted into the parent output.

Response: `DeobfuscateReport`.

| Field | Meaning |
| --- | --- |
| `status` | `verified`, `unverified`, `rejected` or `error` |
| `ok` | true only for `verified` (the rewrite is proven on tested paths) |
| `language` | detected input dialect |
| `output_dialect` | dialect of `code` |
| `code` | reconstructed source, or the faithful reprint on rejection |
| `input_bytes`, `output_bytes`, `input_lines`, `output_lines` | sizes |
| `diagnostics` | `{ items: [...] }` with code, severity, message, line, column |
| `notes` | honest notes about simulations or skipped checks |
| `findings` | behavioural findings from analysis |
| `metrics_before`, `metrics_after` | programme metrics |
| `transform` | rounds, total changes, `evaluated_regions`, `evaluated_programs` and per-pass counters |
| `dynamic` | text chunks the original built and loaded during the bounded probe; evidence, never injected. With `dynamic_depth`, each compiled chunk also carries its own `recovered` engine report (and, deeper, its own `dynamic` chunks), while a truncated or failed chunk keeps its text with a `recovery_error` |
| `rename` | always null during reconstruction; naming is an explicit action ([AI_USAGE.md](AI_USAGE.md)) |
| `verification` | full verifier report, or null when disabled |
| `fallback_used` | true when a failed rewrite was replaced by the reprint |
| `timings` | parse/analyze/transform/rename/codegen/verify/total milliseconds |

A parse error is a successful HTTP request with `status = "error"`, `ok = false`,
empty `code` and a diagnostic. Only malformed requests return 4xx.

## POST /api/v1/analyze

Same request shape. Response: `AnalysisOutcome`.

```json
{
  "ok": true,
  "report": {
    "language": "lua",
    "lines": 12,
    "bytes": 180,
    "functions": [{ "name": "main", "params": 0, "statements": 3 }],
    "calls": [{ "from_name": "main", "to": "dec", "via": "direct", "line": 7 }],
    "globals": ["print"],
    "literals": { "distinct_strings": 4, "strings": [] },
    "findings": [],
    "risk": {
      "score": 25,
      "level": "medium",
      "capabilities": [
        { "category": "network", "api": "HttpService:PostAsync", "severity": "medium",
          "line": 7, "count": 1, "detail": "…" }
      ],
      "endpoints": [{ "kind": "webhook", "value": "https://…", "line": 7 }],
      "summary": ["Network access through HttpService."],
      "notes": ["Runtime-computed API targets are not resolved."],
      "loaded": [
        { "line": 9, "bytes": 18, "score": 15, "level": "low",
          "capabilities": [{ "category": "dynamic_code", "api": "load", "severity": "low",
            "line": 1, "count": 1, "detail": "…" }],
          "endpoints": [], "loaded": [] }
      ]
    },
    "metrics": { "statements": 9, "cyclomatic": 3, "obfuscation_score": 41 },
    "notes": []
  },
  "diagnostics": { "items": [] },
  "elapsed_ms": 1.2
}
```

### Behavioral risk

`risk` is a capability inventory, not a verdict. It classifies API reference
paths that are proven reachable from a local or global binding
(`os.execute`, `io.open`, `loadstring`, `HttpService:PostAsync`, debug probes)
into the categories `process`, `network`, `filesystem`, `dynamic_code`,
`environment`, `roblox` and `anti_analysis`.

| Field | Meaning |
| --- | --- |
| `score` | 0–100, capability breadth only |
| `level` | `none`, `low`, `medium`, `high`, `critical` |
| `capabilities` | one entry per resolved API path, with line and reference count |
| `endpoints` | literal URLs and webhook endpoints found in the source |
| `loaded` | literal `load`/`loadstring` chunks, assessed recursively |
| `summary` | one sentence per present category |
| `notes` | the honest limits of the assessment |

Scoring weights are process 30, network 25 (plus 15 for an explicit webhook),
filesystem 15, dynamic code 15, environment 10, Roblox 10 and anti-analysis 5,
capped at 100. A score of 0 does not prove a script is safe: APIs outside the
modelled set are not counted. Line numbers are 1-based; values that the program
computes at runtime are not resolved.

A resolved path counts when it is called and when it is passed to another
function, so `pcall(os.execute, ...)` is a process capability. A path that is
only tested (`if os.execute then`) is not counted, because the argument rule
never treats a bare reference as a call. Endpoints come from individual string
literals: a URL assembled by concatenation is reported as its literal
fragments. The `notes` array repeats these limits in the response.

`loaded` follows a chunk passed literally to `load` or `loadstring`: the text is
parsed, lowered and assessed like a top-level module, including chunks loaded by
that chunk. A local whose only definition is one string literal counts as
literal; a reassigned local or a computed expression does not. The walk is
bounded to 8 chunks, 256 KiB of chunk text and 3 nesting levels. Chunk line
numbers are relative to the chunk text, and the outer `line` is the load call.
A chunk that does not parse is skipped, not reported as safe.

## POST /api/v1/verify

Compare arbitrary original and generated text without running the transform
pipeline.

```json
{ "original": "return 1 + 1", "generated": "return 2" }
```

Response: `VerificationReport` with `status`, `method`, `scope`, `reparsed`,
`relowered`, `printer_fixed_point`, `cases`, counts and `findings`. Verdicts are
`verified`, `unverified`, `mismatch` and `failed`.

## POST /api/v1/run

Execute a script in the sandbox. Same request shape as `/deobfuscate`.

```json
{
  "status": "completed",
  "steps": 42,
  "elapsed_ms": 0.8,
  "returns": ["5"],
  "stdout": "hi\n",
  "output": ["hi"],
  "error": null,
  "simulated": [],
  "notes": [],
  "trace": null
}
```

Statuses: `completed`, `error`, `budget_exceeded`, `timeout`, `cancelled`,
`unsupported`.

Set `options.trace` to `summary` or `full` to record the environment log. The
response then carries an object with the same counters the workspace shows:

```json
{
  "trace": {
    "level": "full",
    "events": [
      { "kind": "global_read", "line": 2, "detail": "tostring", "depth": 0 },
      { "kind": "call", "line": 2, "detail": "print", "depth": 1 }
    ],
    "counters": {
      "calls": 4, "returns": 4, "stdlib_calls": 1, "global_reads": 3,
      "global_writes": 0, "table_writes": 0, "table_reads": 0, "errors": 0
    },
    "truncated": false,
    "chunks": [
      {
        "bytes": 10, "lines": 1, "via_load": true, "compiled": true,
        "truncated": false, "text": "return nil"
      }
    ],
    "chunks_truncated": false
  }
}
```

A `table_read` event names a source-level table read that produced nil, and
a failed run ends with an `error` event carrying the message, so the absent key
behind a later index error is visible in the log. `trace_cap` bounds the number
of events. Each captured chunk is the text the
program passed to `load` or `loadstring`, not a rewrite: reconstruction reports
such chunks separately as `dynamic` evidence and never inserts them into the
verified output. This is observation-only and may be refused or empty when the
program never builds a chunk.

## POST /api/v1/rename

Suggest readable names for already-reconstructed locals. Naming is explicit and
never runs as part of `/deobfuscate`, `/analyze`, `/verify` or `/run`.

```json
{
  "source": "...",
  "provider": {
    "kind": "local",
    "model": "smollm2-360m-instruct-q4_k_m.gguf",
    "endpoint": null,
    "key": null,
    "headers": null,
    "device": "auto",
    "threads": 4
  }
}
```

`provider.kind` is `local` (embedded model in an AI build), `local-gguf` (a
server-local `.gguf` path in `model`), `groq`, `openrouter` or `custom` (with
`endpoint` and `key`). Hosted keys are supplied per request and are never
stored by the server. Response: `RenameOutcome`.

| Field | Meaning |
| --- | --- |
| `code` | the reprint with accepted hints applied |
| `language` | detected dialect |
| `namer` | backend description |
| `model` | model identifier, when known |
| `device` | `gpu`, `cpu` or null as reported by the backend |
| `renamed` | accepted `{ from, to }` hints |
| `skipped` | locals the namer declined |
| `unavailable` | backend error, when the provider is not usable |
| `elapsed_ms` | wall time |

## POST /api/v1/rename/models

Ask a hosted provider which model would be used. The body is the same provider
object.

```json
{ "kind": "groq", "key": "..." }
```

Response: `ModelSelection`.

| Field | Meaning |
| --- | --- |
| `provider` | backend that answered |
| `selected` | model the workspace should use (a fast free model when available) |
| `models` | every model the provider listed, with optional name and context |
| `note` | why a fallback was chosen, when relevant |

## POST /api/v1/fetch

```json
{ "url": "https://example.com/script.lua" }
```

Returns the fetched document:

| Field | Meaning |
| --- | --- |
| `requested_url` | URL as supplied |
| `final_url` | URL after redirects |
| `status` | HTTP status |
| `content_type` | response header, if any |
| `encoding` | `utf8` or `latin1` |
| `source` | decoded text |
| `bytes` | body bytes read |
| `sha256` | lowercase hex digest of the raw body |
| `redirects` | every hop, in order |

Errors: `fetch/invalid-url`, `fetch/unsupported-scheme`, `fetch/blocked-host`,
`fetch/too-large`, `fetch/too-many-redirects`, `fetch/http-error`,
`fetch/network`, `fetch/decode`.

## POST /api/v1/share

```json
{ "content": "local x = 1", "title": "sample.lua (input)" }
```

Uploads the text to `https://pastefy.app/api/v2/paste` as an **unlisted** paste
and returns its links. This is the only route that sends request text to a third
party, and it runs only when the user presses Upload or confirms an issue
report; the engine never calls it. The host is fixed, the connection uses HTTPS
and the response is bounded to 256 KiB.

`content` is limited to 8 MiB; a larger body is `413 share/content`. `title` is
optional, flattened to one line and cut at 200 characters.

| Field | Meaning |
| --- | --- |
| `id` | paste identifier |
| `url` | `https://pastefy.app/<id>` |
| `raw_url` | `https://pastefy.app/<id>/raw` |
| `title` | title stored by pastefy.app |

Errors: `share/content` for empty or oversized text, and `share/upload` when the
service refuses the paste, times out or returns a payload without a usable
identifier. No retry is attempted.

## POST /api/v1/window/open

```json
{ "url": "https://github.com/TheNinoDev/Baka/issues/new?template=obfuscation.yml" }
```

Opens a link in the system browser through the desktop window host. Only an
`https` link on `github.com` whose path names this repository's issues, or a
pastefy paste/raw link, is accepted; credentials, a non-default port and every
other host are refused. Returns `{"opened": true}`.

Errors: `window/unavailable` when the workspace is not running in the desktop
window, `window/url` for a link outside the allowlist, and `internal/error` when
the shell cannot start a browser. Android uses its own bridge instead of this
route; a plain browser workspace opens a tab and, if the popup is blocked,
shows the link for copying.
## Jobs

For long inputs, create a background job. Jobs are executed by a fixed pool of
two engine workers with at most four jobs pending behind them, and they retain
every progress event. Submitting beyond that capacity is refused with
`429 server/busy`; the work is neither dropped silently nor queued forever.

### POST /api/v1/jobs

```json
{
  "kind": "deobfuscate",
  "source": "...",
  "filename": "script.lua",
  "options": { "mode": "clean" }
}
```

`kind` is `deobfuscate` or `analyze`. Response: `202 Accepted`.

```json
{ "id": "job-000001", "state": "queued" }
```

### GET /api/v1/jobs/{id}

```json
{
  "id": "job-000001",
  "kind": "deobfuscate",
  "state": "done",
  "ok": true,
  "events": [{ "stage": "verify", "fraction": 0.9, "detail": "differential run" }],
  "result": { "status": "verified" },
  "error": null,
  "elapsed_ms": 82.3,
  "filename": "script.lua"
}
```

States: `queued`, `running`, `done`, `error`, `cancelled`. Up to 32
finished jobs are retained; a cancelled job keeps the progress events it had
already recorded and no result.

### POST /api/v1/jobs/{id}/cancel

Requests cancellation. A queued job becomes `cancelled` immediately because no
engine work started. A running reconstruction sets a cooperative token: the
current stage finishes, then the engine stops at the next stage boundary and the
job becomes `cancelled` with an `error` string and no result. Cancelling an
unknown job is `404 job/unknown`; cancelling a finished one is
`409 job/finished` so a recorded result is never rewritten. Response: the job
snapshot.

### GET /api/v1/jobs/{id}/events

Server-sent events. Each `progress` event carries `{stage, fraction, detail}`.
Exactly one terminal event follows: `result` with the job snapshot, `cancelled`
with the cancelled snapshot, or `failed` with the error. A keep-alive comment is
sent every 20 seconds. When authentication is enabled, use polling
(`GET /api/v1/jobs/{id}`) instead of `EventSource`, which cannot attach an
`Authorization` header.

```javascript
const events = new EventSource("/api/v1/jobs/job-000001/events");
events.addEventListener("progress", e => console.log(JSON.parse(e.data)));
events.addEventListener("result", e => console.log(JSON.parse(e.data).result));
```

## Errors

All API errors use one envelope:

```json
{
  "error": {
    "code": "options/mode",
    "message": "unknown output mode 'turbo'",
    "status": 400,
    "details": null
  }
}
```

Stable codes include `options/mode`, `options/dialect`, `options/indent`,
`request/source`, `api/unknown`, `job/unknown`, `job/finished`,
`auth/required`, `auth/invalid`, `server/timeout`, `internal/error`, the
`fetch/` family and the engine diagnostic codes (`parse/invalid-syntax`,
`input/empty`, `input/binary`, `input/too-large`, `lower/failed`,
`verify/rejected`, `engine/cancelled`).

## Static workspace

| Path | Content |
| --- | --- |
| `/` | workspace shell |
| `/app.css` | monochrome stylesheet |
| `/app.js` | client |
| `/logo.svg` | Baka Sans colour mark; also served for `/favicon.svg` and `/favicon.ico` |
| `/baka-sans.ttf` | bundled Baka Sans Regular used by the wordmark |

Unknown non-API paths return the workspace shell (single-page behaviour).
Unknown `/api/...` paths return the JSON 404 envelope.

## Security notes

- A configured bearer token is compared byte by byte without an early exit,
  and the token is never written to a log. `/health` stays open; `/update/apply`
  additionally requires a loopback peer and a matching Host/Origin.
- Analyzed scripts never execute outside the sandbox.
- Fetching refuses credentials in URLs, non-HTTP schemes, private/loopback/
  link-local/multicast/reserved addresses and bodies above the cap. The
  addresses that passed the check are pinned for the connection, so a DNS
  answer that changes between the check and the dial cannot reach a blocked
  network (DNS rebinding).
- `/run` executes with step and time limits and captures output.
- `/share` is the only route that sends request text to a third party. It is a
  fixed pastefy.app endpoint, it is called only by an explicit workspace action,
  and it never runs during reconstruction, analysis, verification or a job.
- `/window/open` starts the system browser only for an allowlisted GitHub issue
  or pastefy link, and only when the desktop window host is attached.
- The server has no shell, file-write or arbitrary process endpoint.
- The workspace document is served with `X-Content-Type-Options: nosniff`,
  `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` and a
  `Content-Security-Policy` that allows only same-origin script, style and
  connection (`default-src 'self'; frame-ancestors 'none'`).
- Analyzed text is rendered as text, never as markup: the workspace never
  injects script content into the document.
