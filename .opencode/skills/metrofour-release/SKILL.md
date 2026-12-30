---
name: metrofour-release
description: Cut a MetroFour release — bump versions in sync, push an annotated vX.Y.Z tag, let CI build both OS bundles and draft the GitHub Release, polish the notes spaph-style, publish, and smoke-test the assets. Use when releasing MetroFour or asked how a MetroFour release is made.
---

# MetroFour release

Conventions mirror spaph's manual release practice: annotated semver tag
`vX.Y.Z` with message `Release vX.Y.Z`, GitHub Release titled by the tag,
not a prerelease, hand-polished notes, per-platform zip assets named
`<name>-<platform>.zip`. Automation (`.github/workflows/build.yml`,
release job): a `v*` tag push builds Ubuntu+Windows bundles at the tagged
commit and creates a **draft** release with auto-generated notes — you
edit and publish it.

## Prerequisites

- `main` is green in CI (latest push run succeeded on both OS legs).
- Clean working tree; the tag must point at the exact commit you intend
  to release (CI builds the tagged commit, whatever `main` does later).

## Procedure

1. **Bump versions in sync** (all currently `0.1.0`):
   - `version` in `crates/metrofour/Cargo.toml`
   - both `"Version"` fields in the `MODULEINFO_JSON` template in
     `crates/xtask/src/main.rs` (top-level and class-level)
   - `Cargo.lock` updates itself on the next build — commit it too.
2. **Verify locally**: `cargo test -p metrofour`, then commit the bump
   (`chore: bump version to X.Y.Z`) and push `main`; wait for CI green.
3. **Tag and push** (annotated, spaph style):
   ```sh
   git tag -a vX.Y.Z -m "Release vX.Y.Z"
   git push origin vX.Y.Z
   ```
4. **Let CI run**: the Build workflow triggers on `v*` tags, builds both
   OS bundles, zips them, and the release job creates a **draft** GitHub
   Release titled `vX.Y.Z` with auto-generated notes and assets
   `metrofour-linux-x86_64.vst3.zip` + `metrofour-windows-x86_64.vst3.zip`.
5. **Polish the draft**: replace the auto-generated notes with
   spaph-style prose — first line `Release vX.Y.Z`, then short themed
   sections with bullets (e.g. `## Behaviour:`, `## Fixes:`). Verify both
   assets are attached (roughly 2–3 MB each) and spot-check one zip:
   `unzip -l` must show `metrofour.vst3/Contents/…` intact at the top level.
6. **Publish** the release (leave prerelease unchecked unless this is a
   preview build).
7. **Smoke-test the published asset** (Linux): download the zip, unzip,
   `spaph --probe <path>/metrofour.vst3` should load it cleanly.

## Gotchas

- The release job has no checkout step, so its `gh` step needs
  `GH_REPO: ${{ github.repository }}` in env — do not remove it.
- Never pre-zip before `upload-artifact@v7`: with `archive: false` the
  action unpacks zip inputs into the artifact, and `Compress-Archive`
  backslash entries arrive as literal backslash filenames on Linux.
  Upload the bundle *directory* instead (default archive mode); the
  release job downloads with `merge-multiple: true` (both platforms merge
  under `artifacts/metrofour.vst3/Contents/…`) and re-zips per platform
  with Python `zipfile` (forward slashes guaranteed). Keep these in sync.
- Windows bundle layout (Steinberg convention, as produced by
  nice-plug-xtask): `Contents/x86_64-win/metrofour.vst3` — arch dir is
  `x86_64-win` (not `x86_64-windows`) and the binary keeps the `.vst3`
  name (not `.dll`). Linux: `Contents/x86_64-linux/metrofour.so`. The
  prepare script's platform list must use these exact dir names.
- Re-running the workflow for a tag whose draft release already exists
  fails at `gh release create`. Edit the existing draft instead; if the
  assets themselves are wrong, delete the draft in the web UI and re-run.
- Never move a published tag. A bad release is fixed by a new patch tag
  (`vX.Y.(Z+1)`), not byretagging.
- The workflow file must already be on the tagged commit for the release
  job to exist — push workflow changes to `main` before tagging.
- Tag/Cargo-version mismatch is silent: CI builds whatever the tag points
  at, so bump first (step 1), tag second (step 3).
