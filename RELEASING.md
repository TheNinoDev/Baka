# RELEASING.md

BAKA uses semantic versioning with a `vX.Y.Z` tag. While the major version is
`0`, a minor release may change the report schema or a recovery precondition.

Every release state is published, never just tagged locally. A release is done
only when all of the following are true:

1. the workspace version, changelog and documentation describe the same version;
2. the binaries were built from that tree and the full test suite passed;
3. the benchmark suite was rerun and its numbers are recorded;
4. four checksummed Windows archives are attached to the GitHub release;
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

Only the normal archive is used by self-update. Developer and AI builds tell the
user to install the matching archive manually, because the normal archive lacks
their extra commands or model.

## Checklist

### 1. Prepare the tree

- Update `version` in the `[workspace.package]` table of `Cargo.toml`.
- Rename `## [Unreleased]` in `CHANGELOG.md` to
  `## [X.Y.Z] - YYYY-MM-DD`, add a short release summary and update the link
  definitions at the bottom of the file.
- Update version references in `README.md`, `API.md`, `ROADMAP.md` and
  `ENGINE_CAPABILITIES.md`.
- Update `RELEASING.md` only if the process itself changed.

### 2. Verify

```powershell
cargo test --workspace --locked
cargo build --release -p baka-cli --locked
cargo build --release -p baka-cli --features dev --locked
# The AI builds include the Vulkan backend; set VULKAN_SDK to a local SDK first.
cargo build --release -p baka-cli --features slm-embedded,gpu --locked
cargo build --release -p baka-cli --features dev,slm-embedded,gpu --locked
.\target\release\BAKA.exe bench --runs 5
```

The AI builds compile llama.cpp's Vulkan backend, so `VULKAN_SDK` must point at
an installed Vulkan SDK (the release workflow installs it with Chocolatey). The
runtime driver comes from the graphics card. Without `gpu`, the embedded model
only runs on the CPU.

On Windows the first clean GPU build can stop in the Vulkan shader
ExternalProject because MSBuild runs its install step before configure. Rerun
the same build; the release workflow finishes that target serially and retries
automatically.

Record the benchmark result in `BENCHMARKS.md` when it differs meaningfully
from the previous release. A regression is a release blocker until it is
understood.

The AI builds concatenate the model parts under
`models/smollm2-360m-instruct-q4_k_m/` at compile time. The assembled
`models/smollm2-360m-instruct-q4_k_m.gguf` is not required and is ignored by
git. If a part is missing, the build fails with the path it expected.

Run the AI binary once without a model flag to confirm the embedded model works:

```powershell
.\target\release\BAKA.exe deobfuscate script.lua --stdout --stats
```

The stderr summary must contain a `rename (local model)` line, and
`--no-slm` must remove it.

### 3. Package

The release workflow builds and packages all four archives on a clean Windows
runner. Local packaging is only a reproducibility check; the workflow is the
published artefact.

### 4. Commit, tag and publish

```powershell
git add -A
git commit -m "release: vX.Y.Z"
git tag -a "vX.Y.Z" -m "BAKA vX.Y.Z"
git push origin main
git push origin "vX.Y.Z"
gh release create "vX.Y.Z" --title "BAKA vX.Y.Z" `
  --notes "Release assets are built by GitHub Actions." --verify-tag
```

Publishing the GitHub release starts `.github/workflows/release.yml`, which
builds the four variants on a clean Windows runner, extracts the matching
CHANGELOG section with `scripts/release-notes.ps1`, packages the archives,
writes one `.sha256` file per archive and uploads everything to the existing
release. It then replaces the placeholder notes with the changelog section.

The workflow needs the model parts committed under `models/`. They are split
because GitHub rejects files larger than 100 MiB; see
[models/README.md](models/README.md) for the checksums and the reassembly
script.

### 5. Confirm

- The release page contains all four archives and their `.sha256` files.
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
