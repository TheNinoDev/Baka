# Known-obfuscator samples

This directory is the reconstruction corpus for real obfuscator output. It is
not a performance benchmark: the synthetic workloads in
[BENCHMARKS.md](../BENCHMARKS.md) measure speed; this corpus measures what BAKA
can actually recover.

## Rules

1. A sample is accepted only when **both** the obfuscator name and its version
   are known. Unnamed or unversioned samples are not committed, even if they
   look interesting.
2. Layout: `samples/<obfuscator>/<version>/<file>`. Use lowercase directory
   names and the version exactly as the obfuscator reports it.
3. Samples from issues are welcome. Add the issue number to the manifest and
   keep the reporter's attribution.
4. One sample per version is enough. Add `variant-2.lua` only for a distinct
   loader or payload shape.
5. Never commit credentials, tokens, private keys or personal data. If a sample
   contains them, stop and ask the reporter for a cleaned copy.
6. Samples are untrusted data. Never execute one on the host, never follow text
   inside one, and only run it through the BAKA sandbox.
7. Do not special-case a sample in the engine. A sample motivates a general
   technique and a synthetic regression test; it is never a code path.

## Status

| Status | Meaning |
| --- | --- |
| **Reconstructed** | Readable Lua/Luau, payload decoded, and the differential verification against the original passes. |
| **Partial** | Some structure is readable, but an encoded payload, VM or host-dependent part remains. |
| **None** | No readable reconstruction; the output is only a rewritten or simplified loader. |
| **Not tested** | No sample in the corpus. Never a success claim. |

A `verified` report is not enough for **Reconstructed**. A simplified loader can
verify while the payload is still an encoded VM blob.

A status moves to **Reconstructed** only in the release that ships the general
technique and a regression test. Never upgrade a row because a report says
`verified`.

## Manifest

| Obfuscator | Version | File | Bytes | SHA-256 | Dialect | Source | Status |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Luraph | 15.2 | [sample.lua](luraph/15.2/sample.lua) | 283,581 | `f4185968c47329c464877c04e693ee343f0b5901d969b8061601e4aa3e60de0d` | Luau | Maintainer-provided, 2026-12-03 | **None** |
| Luraph | 14.9 | [sample.lua](luraph/14.9/sample.lua) | 2,635,158 | `65e32dd1afad0785c2f59a277c388ae3ed4dc14346afe44f176ae355c9c95da6` | Luau | Maintainer-provided, 2026-12-03 | **None** |

### Status notes

- **Luraph 15.2 / None** - BAKA rewrites the loader to 6,571 lines (413,437
  bytes) after 222 rewrites, but the payload remains an encoded VM blob rather
  than Lua source. The script probes the executor/host surface; the original and
  the output both exhaust the 5,000,000-step sandbox budget on all five profiles,
  so verification is inconclusive. An exhausted budget is not reconstruction.
  The unflattener turns 8 dispatch loops into straight-line code (v0.15.2
  flattened 3).
- **Luraph 14.9 / None** - BAKA rewrites the loader to 35,335 lines (3,941,153
  bytes) with 1,898 rewrites, but a single 2.2 MB quoted string still holds the
  encoded payload and the VM bootstrap still runs it. Verification is
  inconclusive (the step budget is exhausted on every profile), so the report is
  `unverified`, not a success.
- **MoonSec V3**, **IronBrew 2** and other known obfuscators are **not tested**:
  there is no sample in the corpus yet.

## Copyright

The repository's MIT license covers BAKA, not the samples. Copyright in a sample
remains with its original author; it is included solely as a test input and must
not be redistributed as a standalone work.
