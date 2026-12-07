# RELEASING.md

BAKA uses semantic versioning with a `vX.Y.Z` tag. While the major version is
`0`, a minor release may change the report schema or a recovery precondition.

Releases are frequent and small rather than rare and huge:

- **Patch (`0.0.Z`)** - fixes, documentation, tests and contained improvements.
  Ship one whenever a meaningful set of fixes is on `main`; do not hoard them.
- **Minor (`0.Y.0`)** - the normal feature release: new recovery capabilities,
  libraries or schema changes.
- **Major (`X.0.0`)** - breaking or architectural changes, or a product-level
  milestone.

Every release state is published, never just tagged locally. A release is done
only when all of the following are true:

1. the workspace version, changelog and documentation describe the same version;
2. CI is green on the exact commit that is tagged, and the release workflow
   builds all four archives and the three Android packages from it;
3. the benchmark workflow was run for that release line and the numbers are
   recorded;
4. four Windows archives and three APKs are attached to the GitHub release, each
   with the SHA-256 digest GitHub publishes for it;
5. the source, tag and release notes are on GitHub.

The four archives are:

| Archive | Executable | Contents |
| --- | --- | --- |
| `BAKA-vX.Y.Z-win64.zip` | `BAKA.exe` | normal build, no model |
| `BAKA-vX.Y.Z-dev-win64.zip` | `BAKA-dev.exe` | developer commands, no model |
| `BAKA-vX.Y.Z-ai-win64.zip` | `BAKA-ai.exe` | normal build plus the embedded naming model |
| `BAKA-vX.Y.Z-dev-ai-win64.zip` | `BAKA-dev-ai.exe` | developer commands plus the embedded naming model |

The AI archives also carry `LICENSE-SmolLM2.txt` and `MODEL.md` because they
distribute the model weights.

The Android packages are:

| Asset | Contents |
| --- | --- |
| `BAKA-vX.Y.Z-android.apk` | normal build, no model, universal APK |
| `BAKA-vX.Y.Z-ai-android-arm64-v8a.apk` | AI build, embedded model, phones and tablets |
| `BAKA-vX.Y.Z-ai-android-x86_64.apk` | AI build, embedded model, x86_64 emulators |

Every APK is signed with the same release key, so a newer package installs over
an older one. The AI packages are split per ABI because the embedded GGUF makes
the library very large, and they run the naming model on the CPU.

Only the normal archive is used by self-update. Developer and AI builds tell the
user to install the matching archive manually, because the normal archive lacks
their extra commands or model. Android packages refuse the in-app update routes
and are updated by installing a newer APK.

## Checklist

### 1. Prepare the tree

- Update `version` in the `[workspace.package]` table of `Cargo.toml`.
- Rename `## [Unreleased]` in `CHANGELOG.md` to
  `## [X.Y.Z] - YYYY-MM-DD`, add a short release summary and update the link
  definitions at the bottom of the file.
- Sweep every document for drift: `README.md`, `API.md`, `ARCHITECTURE.md`,
  `AI_USAGE.md`, `BENCHMARKS.md`, `ENGINE_CAPABILITIES.md`, `ROADMAP.md` and
  this file. Fix version references, stale commands and capability claims in the
  same commit.
- Commit the prepared tree on a short-lived release branch.

### 2. Verify on CI

Do not build or test locally. Push the release branch, open a pull request into
`main` and wait for the required `test and release build` check to pass. Review
the full diff, resolve every thread and merge. `main` is protected, so the
release preparation follows the same rule as any other change.

Dispatch the `Benchmark` workflow for the merged commit and copy the numbers into
`BENCHMARKS.md` when they differ meaningfully from the previous release. Open a
small follow-up pull request for that documentation update, merge it and wait
for CI on the final SHA. A regression is a release blocker until it is
understood.

The release workflow installs the Vulkan SDK with Chocolatey and builds the AI
archives from the tagged commit. The runtime driver comes from the graphics
card. On Windows the first clean GPU build can stop in the Vulkan shader
ExternalProject because MSBuild runs its install step before configure; the
workflow finishes that target serially and retries automatically. A local
reproduction is diagnosis only.

Its Android job cross-compiles the standard and AI packages on Ubuntu and
requires four repository secrets: `KEYSTORE_BASE64`, `KEYSTORE_PASSWORD`,
`KEY_ALIAS` and `KEY_PASSWORD`. The keystore is a PKCS12 file with a 2048-bit
RSA key; the job fails rather than publish an unsigned APK when the secret is
missing. The keystore is written outside the repository and never committed.

The AI builds concatenate the model parts under
`models/smollm2-360m-instruct-q4_k_m/` at compile time. The assembled
`models/smollm2-360m-instruct-q4_k_m.gguf` is not required and is ignored by
git. If a part is missing, the build fails with the path it expected.

### 3. Package

The release workflow builds and packages all four archives on a clean Windows
runner and the three APKs on a clean Ubuntu runner. Local packaging is not part
of the process; the workflow is the published artefact. The standard APK is
built with `--apk`; the AI package is built with `--split-per-abi --features
slm-embedded-cpu` and both ABI outputs are uploaded. The APKs are verified with
`apksigner` and each AI package must exceed 200 MB, which catches a silently
empty model before publication.

### 4. Tag and publish

The release commit is already on `main` and green. Tag exactly that commit:

```powershell
git tag -a "vX.Y.Z" -m "BAKA vX.Y.Z"
git push origin "vX.Y.Z"
gh release create "vX.Y.Z" --title "BAKA vX.Y.Z" `
  --notes "Release assets are built by GitHub Actions." --verify-tag
```

Publishing the GitHub release starts `.github/workflows/release.yml`, which
builds the four Windows variants on a clean Windows runner and the three APKs on
a clean Ubuntu runner. Each build job uploads its packages as a workflow
artifact; a final `publish` job runs only when both builds succeeded, downloads
all seven assets together with the changelog section that
`scripts/release-notes.ps1` extracted, uploads them to the existing release and
then replaces the placeholder notes. A failed Android build therefore leaves
the release without any new asset or notes, never a partial set. No separate
checksum files are uploaded: GitHub publishes a SHA-256 digest for every asset
and the self-updater reads that digest from the release metadata.

The workflow needs the model parts committed under `models/`. They are split
because GitHub rejects files larger than 100 MiB; see
[models/README.md](models/README.md) for the checksums and the reassembly
script.

### 5. Confirm

- The release page contains all four archives; every archive shows a SHA-256
  digest next to it, and `BAKA update --check --json` reports the same digest.
- The release page also contains the three APKs, each shows a SHA-256 digest,
  and `apksigner verify --print-certs` on a downloaded APK prints the release
  certificate.
- The normal archive still contains `BAKA.exe`; self-update selects only that
  archive.
- The AI archives contain `BAKA-ai.exe` and `BAKA-dev-ai.exe`, and
  `BAKA-ai.exe version` prints the `-ai` suffix.
- `BAKA.exe --version` inside the normal archive prints `X.Y.Z`.
- The README release badge resolves to the new tag.
- The changelog link definitions point at the right tags.

## Notes

- Never publish a build from a dirty tree.
- Never claim `verified` for a release check that was skipped.
- A documentation-only fix still gets a patch release when it is published,
  because the archive and the source tree must match.
- Changing the naming model means replacing the six parts, updating the hashes
  in `models/README.md` and `scripts/join-model.ps1`, and bumping `CACHE_ID` in
  `crates/baka-rename/src/slm.rs` so an old extracted copy is not reused.
