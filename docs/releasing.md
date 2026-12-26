# Releasing Tabula

The requirements and the release gate are in [the product release PRD](../specs/product-release-prd.md). This is the procedure.

## Once per project

Without these secrets the release still builds, but macOS users see a warning when they open the app. Add them under *Settings → Secrets and variables → Actions*:

Signing secrets (required together to enable signing):

| Secret | Value |
| --- | --- |
| `APPLE_CERTIFICATE` | The *Developer ID Application* certificate as `.p12`, encoded with `base64 -i certificate.p12` |
| `APPLE_CERTIFICATE_PASSWORD` | The password of the `.p12` file |
| `APPLE_SIGNING_IDENTITY` | The full name, such as `Developer ID Application: Name (TEAMID)` |

Notarization secrets — provide **either** option 1 (recommended) **or** option 2:

| Option | Secret | Value |
| --- | --- | --- |
| Option 1 (API Key) | `APPLE_API_KEY` | App Store Connect API Key ID (e.g. `ABC123DEFG`) |
| Option 1 (API Key) | `APPLE_API_ISSUER` | App Store Connect Issuer ID (UUID) |
| Option 1 (API Key) | `APPLE_API_KEY_CONTENT` | Contents of `AuthKey_<ID>.p8`, either raw PEM or single-line base64 |
| Option 2 (Apple ID) | `APPLE_ID` | The account that submits the app for notarization |
| Option 2 (Apple ID) | `APPLE_PASSWORD` | An app-specific password of that account |
| Option 2 (Apple ID) | `APPLE_TEAM_ID` | The team ID |

When `APPLE_CERTIFICATE` exists, the workflow signs, notarizes and staples both `Tabula.app` and the `.dmg`, and stops if the signing secrets or notarization secrets are incomplete.

Windows packages are not signed. Signing needs a certificate, and `sign-command` in the `[windows]` section of `Packager.toml`.

## Each release

1. Set the same version in `Cargo.toml` and `Packager.toml`, run `cargo check` to update `Cargo.lock`, and run `make check-version`.
2. Run `make ci`, `make check-workflows`, and `make test-docker`.
3. Run `make changelog`, which drafts the entry from the commits, and edit it. For 0.1.0 the entry exists: give it the version and date instead. Name what is not verified, and whether the packages are signed.
4. Merge to `master`, and wait for the *build* workflow to pass its static checks (`ubuntu-22.04`) and native build/test jobs (`ubuntu-22.04`, `macos-15`, `windows-2022`).
5. Run `make release` on `master`. It tags the commit, for example `v0.1.0` (or a pre-release such as `v0.1.0-rc.1`), and pushes the tag. The *Package* workflow checks that the tag matches the version, runs validation on `ubuntu-22.04`, builds the six targets, verifies all expected assets exist, writes `SHA256SUMS.txt`, extracts the matching `CHANGELOG.md` section into the release notes, and creates a **draft** release. Tags containing `-` are marked as pre-releases automatically.
6. Download each package from the draft. On a computer without the development tools, install it, open the sample store, connect to a database, and look at *Settings → About* for the version and commit.
7. Publish the draft. From then on, the update check in the app finds the version.

If a package is broken after publishing, do not replace its file: checksums would change. Mark the release as a pre-release, which hides it from the update check, and publish a new patch version.

## Manual packaging runs

You can trigger the *Package* workflow manually without creating a tag:

```sh
# Package all 6 platforms
gh workflow run package.yml

# Package a single target, optionally skipping validation if build.yml already passed
gh workflow run package.yml -f target=windows-x64 -f skip_validate=true
```

Valid `target` values are `all`, `macos-arm64`, `macos-x64`, `windows-x64`, `windows-arm64`, `linux-x64`, and `linux-arm64`.

## Try it locally

```sh
make package FORMATS=app,dmg OUT_DIR=/tmp/tabula-package
```

This needs `cargo install cargo-packager --version 0.11.8 --locked`. `OUT_DIR` must be an absolute path. Local packages have an ad hoc signature.

Release packages ship stripped binaries to stay small. Separated debug symbols are archived alongside each draft release as `tabula-symbols-<version>-<target>.{tar.gz,zip}` (`.dSYM` on macOS, `tabula.exe` + `.pdb` on Windows, compressed `.debug` on Linux). Resolve a user's crash report offline with:

```sh
make symbolicate REPORT=/path/to/crash.txt
```

## After the first public release

Homebrew Cask and Winget manifests need the address and checksum of a published package, so they can only be written then.
