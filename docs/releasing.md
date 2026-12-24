# Releasing Tabula

The requirements and the release gate are in [the product release PRD](../specs/product-release-prd.md). This is the procedure.

## Once per project

Without these secrets the release still builds, but macOS users see a warning when they open the app. Add them under *Settings → Secrets and variables → Actions*:

| Secret | Value |
| --- | --- |
| `APPLE_CERTIFICATE` | The *Developer ID Application* certificate as `.p12`, encoded with `base64 -i certificate.p12` |
| `APPLE_CERTIFICATE_PASSWORD` | The password of the `.p12` file |
| `APPLE_SIGNING_IDENTITY` | The full name, such as `Developer ID Application: Name (TEAMID)` |
| `APPLE_ID` | The account that submits the app for notarization |
| `APPLE_PASSWORD` | An app-specific password of that account |
| `APPLE_TEAM_ID` | The team ID |

The workflow signs, notarizes and staples the app when `APPLE_CERTIFICATE` exists, and stops if another of the six is missing. This path has not run yet, because the project has no certificate.

Windows packages are not signed. Signing needs a certificate, and `sign-command` in the `[windows]` section of `Packager.toml`.

## Each release

1. Set the same version in `Cargo.toml` and `Packager.toml`, run `cargo check` to update `Cargo.lock`, and run `make check-version`.
2. Run `make ci` and `make test-docker`.
3. Run `make changelog`, which drafts the entry from the commits, and edit it. For 0.1.0 the entry exists: give it the version and date instead. Name what is not verified, and whether the packages are signed.
4. Merge to `master`, and wait for the *build* workflow to pass on macOS, Linux and Windows.
5. Run `make release` on `master`. It tags the commit, for example `v0.1.0`, and pushes the tag. The *Package* workflow checks that it matches the version, builds the six targets, writes `SHA256SUMS.txt`, and creates a **draft** release.
6. Download each package from the draft. On a computer without the development tools, install it, open the sample store, connect to a database, and look at *Settings → About* for the version and commit.
7. Publish the draft. From then on, the update check in the app finds the version.

If a package is broken after publishing, do not replace its file: checksums would change. Mark the release as a pre-release, which hides it from the update check, and publish a new patch version.

## Try it locally

```sh
make package FORMATS=app,dmg OUT_DIR=/tmp/tabula-package
```

This needs `cargo install cargo-packager --version 0.11.8 --locked`. `OUT_DIR` must be an absolute path. Local packages have an ad hoc signature.

The program keeps its symbol names, about a fifth of its size, because crash reports need them.

## After the first public release

Homebrew Cask and Winget manifests need the address and checksum of a published package, so they can only be written then.
