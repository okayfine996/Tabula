# Contributing to Tabula

Thank you for your interest in contributing to Tabula! We welcome bug reports, feature proposals, documentation improvements, and pull requests.

## Getting Started

### Prerequisites

- **Rust**: Pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (Rust 2024 edition). `rustup` will install the exact toolchain automatically when you run `cargo`.
- **Nightly `rustfmt`**: Used for consistent import grouping (`rustup toolchain install nightly --profile minimal --component rustfmt`).
- **Linux system libraries**: If building on Linux, install the GUI/X11/Wayland packages listed in [`.github/workflows/package.yml`](.github/workflows/package.yml).
- **Optional recommended tools**:
  - [`cargo-nextest`](https://nexte.st/) for fast test execution
  - [`cargo-deny`](https://embarkstudios.github.io/cargo-deny/) and [`cargo-audit`](https://rustsec.org/) for dependency and security checks
  - [`pre-commit`](https://pre-commit.com/) for local git hooks (`pre-commit install --install-hooks`)

### Local Development

```sh
# Run the application
cargo run --locked

# Format code
make fmt

# Run lint checks (rustfmt + clippy)
make lint

# Run tests
make test
```

If you do not have `cargo-nextest` installed, you can run `cargo test --locked --all-targets`.

## Engineering Standards

Please follow the project guidelines in [`AGENTS.md`](AGENTS.md) / [`CLAUDE.md`](CLAUDE.md):

- Keep `unsafe` forbidden (`unsafe_code = "forbid"` in `Cargo.toml`).
- Avoid `.unwrap()`, `.expect()`, `dbg!`, `println!`, and `todo!()` in production code.
- Use `tokio::fs` / `tokio::process` instead of blocking `std::fs` / `std::process::Command` in async code (enforced via [`clippy.toml`](clippy.toml)).
- Add unit or integration tests for bug fixes and new behavior.
- Keep `AGENTS.md` and `CLAUDE.md` in sync (verified by `make check-agent-sync`).

### Interface text

The interface is available in Chinese and English. Sources are written in Chinese.

- Fixed text: `tr("中文")`, with the English in `src/i18n/en-US.json`. A test fails when an entry is missing.
- Text with values: `tf!("中文 {name}", "English {name}")`.
- Text that is saved, compared or sent to a server stays in Chinese. Translate it where it is shown.
- English is often longer, so check changed pages in both languages.

### Website

The website in `site/` is plain HTML, CSS and JavaScript without a build step. Preview it with `make site`. Change the English page (`site/index.html`) and the Chinese page (`site/zh/index.html`) together. A push to `master` that touches `site/` publishes it to GitHub Pages.

## Commit Messages & Pull Requests

- Use [Conventional Commits](https://www.conventionalcommits.org/) (for example: `feat(sql): add statement splitter support for ...`, `fix(grid): preserve selection on sort`, `docs: clarify ODBC setup`).
- Keep pull requests focused on one logical change.
- Run `make lint` and `make test` before opening a PR.
- Include screenshots or short screen recordings for UI changes when helpful.

## Reporting Issues

- For bugs, please use the **Bug Report** issue template and include your OS, database engine/version, and minimal reproduction steps.
- For feature ideas, please use the **Feature Request** template and describe the workflow or problem you are trying to solve.
- For security vulnerabilities, **do not** open a public issue — see [`SECURITY.md`](SECURITY.md).

## Licensing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Tabula by you, as defined in the Apache-2.0 license, shall be dual-licensed under the **MIT License** and **Apache License, Version 2.0**, without any additional terms or conditions.
