# Release promotion: build once, publish that build

A release used to be built twice: once by hand as a dry run (hours, nothing
published), and again when the tag was pushed. The tag run now has a
counterpart that doesn't build again:

1. **Stage** (`release.yml`, run by hand with a `version`): builds and signs
   everything from the branch's commit, exactly as a tag run would, and
   publishes nothing users can see.
2. **Promote** (`release-promote.yml`, run by hand): checks that the stage was
   fully green on this very commit, and publishes that same build.

The tag path (pushing `vX.Y.Z`) is unchanged and keeps working; see
[updates.md](updates.md). A run of `release.yml` by hand without a `version`
is still a plain dry run.

## Stage

Actions › release › Run workflow, on the release branch, with `version` =
`X.Y.Z`. The `route` job refuses a version that has a tag or a published
release, and a ref that isn't a branch. Then, as in a tag run:

- the driver shards and the app jobs build with the version set in
  `Cargo.toml` and `tauri.conf.json`, so the hosts' `min_app`, the installers
  and the updater signatures carry the real version;
- each platform's `tauri-action` adds its installers, their signatures and its
  part of `latest.json` to a **draft** release `vX.Y.Z`. A draft has no tag
  and is not offered to anyone, and installed apps read the *latest published*
  release;
- the Android job adds the signed APK to that draft;
- the new driver hosts, their manifests and the index they produce are kept as
  workflow artifacts (`dbine-drivers-<platform>`), and `stage-info` records the
  version, the commit and the run id. **Nothing is uploaded to the `drivers`
  release and no index is signed or written.**

Every shard must succeed (a plain dry run tolerates a lost shard; a stage
doesn't, because that is the build that will be published). If a job fails,
re-run the failed jobs of the same run: the draft is filled in again.

## Promote

Actions › release-promote › Run workflow, on **the same branch and commit**,
with the version and the stage run's id.

`verify` (read only in practice; it has `contents: write` only because GitHub
lists draft releases to callers with push access) refuses to go on unless:

- the run is on a `release/*` branch;
- the stage run is a finished, fully green run of `release.yml`, started by
  hand, on this commit (`GITHUB_SHA`), with the same version in its
  `stage-info`; the four app jobs, `android`, `android-upload` and all twenty
  driver shards succeeded;
- the draft `vX.Y.Z` is the only release of that version, still a draft, with
  the installer of every platform, each `.sig`, the dmgs, the `.deb`/`.rpm`,
  the APK and `latest.json`;
- the tag doesn't exist, or already points to this commit (an annotated tag is
  followed to its commit; only a 404 counts as "no tag", any other API failure
  stops the run). A tag never moves.

`scripts/release_promote.py` holds these checks, with tests
(`scripts/test_release_promote.py`).

`promote` waits for the approval of the `release-promotion` environment, then:

1. **Driver hosts, per target:** uploads the staged `.gz` files to `drivers`
   (their ids are their versions, so a repeat uploads the same bytes), then
   merges the staged index into the *currently published* one
   (`driver_index.py publish`), signs it with the updater key and uploads it.
   Files go before the index that points to them, and all four targets before
   the app.
2. **Tag:** creates `vX.Y.Z` on the staged commit through the API, reads it
   back and stops unless it is on that commit.
3. **Release:** writes the release page (`scripts/release_page_notes.py`, the
   same text the tag path writes) and publishes the draft as the latest
   release, with `--verify-tag`. Installed apps see the update from this moment.

Then, as separate jobs: pruning the `drivers` release, the build provenance,
and the packaging workflows (`flathub`, `winget`, `aur`), which are started
with `gh workflow run` because a release published with `GITHUB_TOKEN` starts
no other workflow. That is also why the tag created in step 2 doesn't start a
second `release.yml` run.

### Failure and repeating

A published index can't be taken back (apps refuse an older index), so the
order above is the safety: nothing is visible to users until step 3. Each step
is safe to repeat:

- a failure in step 1 leaves some targets' new hosts in their index with
  `min_app` = this version, which no installed app uses; repeat with
  *Re-run failed jobs*;
- a failure after step 2 leaves a tag on the staged commit and a draft; repeat
  the same way (`verify` passes again: the draft is still a draft and the tag
  is on this commit);
- after step 3, `verify` refuses the version (already published). Re-run only
  the failed later jobs (`prune-drivers`, `provenance`, `packaging`); they don't
  need `verify` again.

If the stage is wrong after all, delete the draft release and the stage's
artifacts and stage again. Nothing was published.

## What changes in the repository's settings

- **`windows-signing` environment:** its deployment branch policy allows only
  the tags `v*`. A run from a branch can't enter it: the Windows app job fails
  in its first second with "Branch is not allowed to deploy to windows-signing"
  (it did in the dry run of 1.9.0). A stage builds the Windows installer and
  signs it, so the environment needs a branch policy for the release branches
  (`release/*`) as well. Until then, a stage can't pass.
- **`release-promotion` environment (before the first promotion):** GitHub
  creates it the first time the workflow runs, with no protection. Create it
  first, add the owner as a **required reviewer** and limit it to `release/*`
  branches: that approval is what stands between a green stage and a published
  release. The workflow doesn't rely on it alone: `verify` refuses any run that
  isn't on a `release/*` branch, and the commit has to be the stage's. It
  can't tell whether the reviewer exists, so check the environment's settings
  once.

## Limits and things not verified

This flow had not run end to end when it was written. A first stage has to
confirm, in this order:

- that the Windows job can enter its environment from a branch and that
  Certum's one-time code (`CERTUM_OTP`) is valid in a run started by hand;
- that macOS signing and notarization behave the same outside a tag run;
- that `tauri-action` creates the draft `vX.Y.Z` on a branch run (its
  `tagName` points to a tag that doesn't exist yet) and that the draft's
  `latest.json` holds the final download URLs;
- that `gh release edit --draft=false --verify-tag` publishes a draft whose tag
  was created beforehand, and that the release is "Latest";
- that `gh run download` finds the artifacts of the stage run from another
  workflow;
- that the three packaging workflows accept the dispatch (`tag`, `dry_run`).

Known differences from the tag path:

- **Provenance** is generated by the promotion run, over the files as they are
  on the release. It names this workflow and commit, not the stage run that
  built them. The stage run's logs and artifacts keep the build's own record.
- **Artifact retention:** the stage's driver artifacts and `stage-info` live as
  long as the repository's retention setting (90 days by default). A stage must
  be promoted within that time.
- **Drivers published meanwhile:** the staged index is merged into the one
  published at promotion time, so another driver release in between is kept.
  The new hosts' `min_app` was computed at stage time; if the app ↔ host code
  changes after the stage, stage again (the freeze rule of the release
  procedure already says so).
