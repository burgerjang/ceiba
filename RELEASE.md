# Release and versioning

Ceiba uses [Semantic Versioning](https://semver.org): `MAJOR.MINOR.PATCH`.

Every push to `main` runs the full gate: format, clippy and all tests. A release is cut only when the gate passes. The version bump comes from the commit messages since the last tag, by the rules below. `.github/next-version.py` reads the `ci:bump-rules` block of this file.

## What each bump means

| Bump | When | Examples |
|---|---|---|
| MAJOR | A change that breaks users | rename or remove a command or flag; change `~/.ceiba/state.json` or the pack format so old files no longer load; drop a CLI |
| MINOR | A new capability that keeps old behavior | a new key, dialog, command, guard field or flow evidence kind |
| PATCH | No new capability | a bug fix, performance, refactor, dependency update |

When a range mixes kinds, the highest bump wins. A range with only `docs`, `chore`, `ci`, `test` or `style` commits makes no release, unless it has an exact `Release-As: X.Y.Z`.

## How to signal the bump

Start the commit subject with a [Conventional Commits](https://www.conventionalcommits.org) type: `type(scope): summary`. A `!` after the type, or a `BREAKING CHANGE:` line in the body, makes a MAJOR bump.

```text
feat: add the infra example pack        → MINOR
fix: keep the jamo in text fields        → PATCH
feat!: rename `ceiba run` to `ceiba go`  → MAJOR
docs: rewrite the install section        → no release on its own
```

To override the bump of one commit, add a trailer: `Release-As: major`, `Release-As: minor` or `Release-As: patch`.

To release an exact version, add `Release-As: X.Y.Z`. It must be newer than the last release and at least the version the commits require. All exact targets in a range must agree. Any other value fails the version step, and no release is made.

## Cutting a release by hand

A push to `main` is one way to a release. You can also cut one yourself, for any commit:

```sh
git tag v1.4.0 && git push origin v1.4.0
```

Or publish a GitHub release whose tag is `vX.Y.Z`, on the Releases page or with `gh release create v1.4.0 --generate-notes`.

`.github/workflows/release-tag.yml` then runs the gate at that tag and builds `ceiba-macos-arm64.tar.gz` and `ceiba-linux-x86_64.tar.gz`. It attaches them and `SHA256SUMS` to the release of the tag, and makes the release when there is none. These are the files `install.sh` downloads.

- The tag must be `vX.Y.Z`. A pushed tag of another form starts nothing. A release published for such a tag fails the workflow with a message.
- The binary reports the version of the tag. `Cargo.toml` in the repository is not changed.
- A release that already has `SHA256SUMS` is left as it is.
- The next push to `main` counts from the last tag in the history of `main`, also when you pushed that tag by hand.
- Both release workflows build through `.github/workflows/binaries.yml`.

## The rules CI reads

<!-- ci:bump-rules
major = breaking, major
minor = feat, feature, minor
patch = fix, perf, refactor, build, revert, deps, patch
none  = docs, chore, ci, test, style
-->
