# Security Policy

## Supported Versions

Security fixes are applied to the latest release on the `master` branch.

| Version | Supported |
| ------- | --------- |
| `0.1.x` | Yes       |

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Instead, please report them privately using GitHub's Private Vulnerability Reporting:

1. Go to the **Security** tab of `okayfine996/Tabula`.
2. Click **Report a vulnerability** to open a private security advisory.

Please include:

- A clear description of the vulnerability and its potential impact.
- Minimal steps to reproduce (or a proof of concept).
- Affected platform(s), database driver(s), and Tabula version.

We aim to acknowledge reports within 72 hours and will coordinate a fix and disclosure timeline with you.

## Security Scope & Best Practices

Tabula handles sensitive database credentials, SSH tunnels, connection sync bundles, SQL drafts, and exported datasets:

- Prefer least-privilege or read-only database accounts when browsing production databases.
- Remembered passwords are stored in the OS credential store (macOS Keychain, Windows Credential Manager, or Linux Secret Service).
- Only load plugins from sources you trust.
- Client-side read-only and safe-mode checks are guardrails and do not replace server-side database permissions.
