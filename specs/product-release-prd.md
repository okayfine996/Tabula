# Product Release

What separates a feature-complete build from a product that people can install, trust and get help with. This document lists the requirements, the release gate, and the steps that only the owner of the project can take.

## Principles

- **Local first.** Tabula sends nothing on its own. The update check is off until the user turns it on or asks for it. Crash reports stay on the computer until the user attaches one to an issue.
- **No data in diagnostics.** Logs and crash reports hold no SQL, values, host names, user names or passwords.
- **Say what is not verified.** Release notes and the README name what was tested only against a mock, and packages that are not signed.

## Requirements

| # | Area | Requirement | Acceptance |
| --- | --- | --- | --- |
| R1 | Identity | Settings has an About page with version, commit, platform, license and links. `tabula --version` and `--help` work without opening a window | UI test, CLI run |
| R2 | Logs | Own events go to a size-limited log file in the application data directory as well as to stderr | Unit tests for rotation and the size limit |
| R3 | Crashes | A panic, native OS crash (via out-of-process crash-handler sidecar; `windows-arm64` falls back to panic + unclean-exit sentinel), or unclean exit writes a local `Format: 2` report with version, target, fingerprint, breadcrumbs, and ASLR-independent `module+0xoffset` frames. Dynamic panic messages, raw `.dmp` files, registers, and stack memory are never kept. Release builds separate debug symbols for offline `make symbolicate`. The next launch notifies the user, who can preview, copy, open the folder, or open a pre-filled GitHub issue | Unit & native crash tests, symbolication check, UI test |
| R4 | Updates | A manual check and an optional check at launch compare the version with the latest GitHub release. Tabula opens the release page and never downloads or installs anything | Tests against a mock server: newer, same, older, none, invalid, too large |
| R5 | Help | The macOS menu and the command palette offer the guide, issue form, logs and update check | UI test, visual check |
| R6 | First launch | The language follows the system until the user chooses one | Unit test |
| R7 | Large results | Every engine refuses a result over 250,000 rows or 8 million cells with a message, instead of filling the memory. A manual transaction survives the refusal | Tests against real servers |
| R8 | Packages | macOS, Windows and Linux packages carry the publisher, homepage, license and dependency licenses | Build and install |
| R9 | Release | A tag must match the version in `Cargo.toml`. A release has SHA-256 checksums. Signing and notarization run when the secrets exist | Workflow lint, local dry run |
| R10 | CI | Tests run on macOS, Linux and Windows | First green run on GitHub |
| R11 | Documents | Install instructions for each system, a user guide, troubleshooting, a privacy statement, and a changelog entry for the version | Link check, proofreading |
| R12 | Downgrade | A connections file that this version cannot read is reported at launch and copied before it is replaced | Unit test, visual check |

## Release gate

A version is ready to tag when all of these hold:

1. `make ci` passes, and `make test-docker` passes for the open-source engines.
2. CI is green on the three systems.
3. The packages for macOS and Linux start on a clean machine, and the Windows installer has been tried once by hand.
4. `CHANGELOG.md` has an entry for the version, and `Cargo.toml` has the same version.
5. The known limits in the user guide are current.

## Owner's steps

These need an account, a certificate or a decision, so no agent takes them:

| Step | Needed for |
| --- | --- |
| Join the Apple Developer Program and add the signing secrets listed in [the release runbook](../docs/releasing.md) | macOS packages that open without a warning |
| Get a Windows code signing certificate | Windows installers without a SmartScreen warning |
| Push the branch, merge it and push the `v*` tag | The release |
| Enable private vulnerability reporting on GitHub | The process in `SECURITY.md` |

## Out of scope

Automatic download and installation of updates, telemetry, accounts, license keys and cloud services.
