# RELEASING.md

BAKA uses semantic versioning with a `vX.Y.Z` tag. While the major version is
`0`, a minor release may change the report schema or a recovery precondition.

Every release state is published, never just tagged locally. A release is done
only when all of the following are true:

1. the workspace version, changelog and documentation describe the same version;
2. the release binary was built from that tree and the full test suite passed;
3. the benchmark suite was rerun and its numbers are recorded;
4. a checksummed Windows archive is attached to the GitHub release;
5. the source, tag and release notes are on GitHub.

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
.\target\release\BAKA.exe bench --runs 5
```

Record the benchmark result in `BENCHMARKS.md` when it differs meaningfully
from the previous release. A regression is a release blocker until it is
understood.

### 3. Package

```powershell
$version = "vX.Y.Z"
$stage = "dist/BAKA-$version-win64"
New-Item -ItemType Directory -Force -Path $stage | Out-Null
Copy-Item target/release/BAKA.exe $stage/
Copy-Item README.md, LICENSE, CHANGELOG.md, ARCHITECTURE.md, API.md,
  ENGINE_CAPABILITIES.md, BENCHMARKS.md $stage/
Compress-Archive -Path "$stage/*" -DestinationPath "dist/BAKA-$version-win64.zip" -Force
$hash = (Get-FileHash "dist/BAKA-$version-win64.zip" -Algorithm SHA256).Hash.ToLower()
"$hash  BAKA-$version-win64.zip" | Set-Content "dist/BAKA-$version-win64.zip.sha256" -Encoding ascii
```

### 4. Commit, tag and push

```powershell
git add -A
git commit -m "release: vX.Y.Z"
git tag -a "vX.Y.Z" -m "BAKA vX.Y.Z"
git push origin main
git push origin "vX.Y.Z"
```

Pushing the tag starts `.github/workflows/release.yml`, which rebuilds the
binary on a clean Windows runner, extracts the matching CHANGELOG section with
`scripts/release-notes.ps1`, packages the archive and publishes the GitHub
release. The local package above is the reproducibility check; the workflow is
the published artefact.

### 5. Confirm

- The release page contains the archive and its `.sha256` file. The self-update
  path refuses an archive without the checksum, so the two assets stay together.
- The README release badge resolves to the new tag.
- `BAKA.exe --version` inside the archive prints `X.Y.Z`.
- The changelog link definitions point at the right tags.

## Notes

- Never publish a build from a dirty tree.
- Never claim `verified` for a release check that was skipped.
- A documentation-only fix still gets a patch release when it is published,
  because the archive and the source tree must match.
