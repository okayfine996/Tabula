# Tabula

**English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/okayfine996/Tabula/actions/workflows/build.yml/badge.svg)](https://github.com/okayfine996/Tabula/actions/workflows/build.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Rust 2024](https://img.shields.io/badge/rust-2024%20edition-orange.svg)](rust-toolchain.toml)

Tabula is a fast, native, cross-platform database client built with Rust and GPUI. Browse connections, schemas, and query history on the left; manage SQL tabs, data grids, and table structure in the center; inspect rich cell values on the right; and expand the query log at the bottom. Supports System, Light, and Dark appearances.

![Tabula dark workspace with SQL editor and query results](docs/screenshots/workspace.png)

## Supported Databases

| Data Source | Capabilities |
| --- | --- |
| **SQLite** | Local files and `:memory:` databases; data grid, schema, inline editing, import/export |
| **PostgreSQL** | Database and schema switching, SQL execution, data editing, structure, explain plans, and [debugger docs](docs/postgres-debugger.md); LDAP, PAM and [Kerberos](docs/kerberos.md) sign-in |
| **MySQL / MariaDB** | Native MySQL protocol, schema browsing, SQL workspace, and transactional table editing. TiDB works as MySQL, without the objects it does not have, such as triggers and routines |
| **Oracle** | Native connection without a client library, plus ORDS HTTPS and ODBC; data editing, table design, import/export, Data Pump, and a PL/SQL debugger ([docs](docs/oracle-debugger.md)) |
| **Snowflake** | Pure-Rust SQL REST API v2 (`/api/v2/statements`) driver with TLS, polling, and typed result mapping; tested against a mock server only |
| **SQL Server** | SQL logins over TDS; `GO` batches, data editing, table and object design, structure and data sync, import/export, server backup, explain plans, and monitoring |
| **ClickHouse** | HTTP interface queries and object browsing |
| **Redis** | Key browser and Redis command execution. Valkey works as Redis |
| **MongoDB** | Collection browsing and JSON command document queries; [Kerberos](docs/kerberos.md) sign-in |
| **ODBC** | Generic ODBC connections (see [ODBC guide](docs/odbc.md)) |

> Object types, explain plans, DDL, transactions, and dump capabilities depend on the data source. Interactive SQL on PostgreSQL and MySQL-family connections uses a dedicated session separate from grid browsing and imports.

## Install

Download a package for macOS, Windows or Linux from [Releases](https://github.com/okayfine996/Tabula/releases). The [user guide](docs/user-guide.md) covers installation, first steps, limits, privacy and troubleshooting. If there is no release for your system yet, [build from source](#building-from-source).

## Quick Start with the Built-in Demo Store

On first launch (with no saved connections, drafts, or workspace), Tabula opens an in-memory SQLite sample store containing 8 tables, 2 views, and 425 orders. Its names, products, and order statuses follow the interface language:

1. Open `orders` from the sidebar, type `amount >= 300` in the filter bar, and press `Enter`. Click column headers to sort (`Shift` + click for multi-column sort).
2. Double-click a cell to edit and press `Enter` to stage, or drag / `Shift`-select a rectangular range and paste from a spreadsheet. Edits are staged locally on the current page.
3. Click **Preview & Commit** to review the target connection, table, and generated SQL before committing the transaction — or **Discard** to drop staged drafts.
4. Switch to **Structure → Relationships** and click any related table to inspect foreign keys.
5. Open the Command Palette (`⌘ K` / `Ctrl K`) and search for the sample store at any time.

![Light data grid with staged edits highlighted](docs/screenshots/grid.png)

## Key Features

### Multi-Statement SQL Workspace & Transactions

- Syntax highlighting, schema-aware table/column completion, find & replace, formatting, multi-result sets, script open/save, favorites, snippets, and query history.
- Split panes via drag-and-drop tabs, and resizable editor/results splitters.
- Execute the current statement or selection (`⌘ Enter`) or the entire script (`⌘ Shift Enter`), with per-statement result tracking and row/affected counts.
- Explicit manual transaction controls (**Start Transaction**, **Commit**, **Rollback**) on SQLite, PostgreSQL, and MySQL-family connections, sharing a single console session across SQL tabs for that connection.

![Entity relationship diagram showing foreign key links](docs/screenshots/relationships.png)

### Table & Index Designer

- Open **Structure → Design Table** to rename or modify columns, add new fields with types and defaults, and define single or composite indexes with explicit column ordering.
- Review generated DDL in **SQL Preview** before applying. On SQLite and PostgreSQL, table design changes run inside a single transaction.

![Table structure designer](docs/screenshots/designer.png)

### Data Grid, Inspector & Import/Export

- **Data Grid**: Pagination, raw `WHERE` and visual filters, multi-column sorting, pinned/hidden columns, and resizable column widths. Save filter, order and columns as a profile of the table. Copy rows as TSV, CSV, JSON, Markdown, or `INSERT` statements.
- **Batch Paste & Write-back**: Rectangular paste aligned to visible columns (with `NULL` / `\NULL` handling and hex editing for binary values). Updates and deletes target original primary keys and abort the batch if a single-row mutation matches zero or multiple rows.
- **Cell Inspector**: Collapsible JSON viewer, timestamp & hex inspection, inline image preview, paginated long-text reading, and save-to-file.
- **Import & Export**: Import CSV and JSON (UTF-8 / GBK) with column mapping, type inference (for table creation), and conflict handling. Export results, pages, or full tables to CSV, JSON, NDJSON, SQL, and XLSX, plus logical schema/data dumps and streaming `.sql.gz` restore.
- **Connections & Tunnels**: Nested `/` connection folders with drag-and-drop and color tags, several profiles for one connection, HTTP `CONNECT` / SOCKS5 proxies and HTTP tunnels (TLS via `rustls` + `aws-lc-rs`), and Navicat `.ncx` XML import/export without plaintext secrets.
- **Agent**: Ask about a database, and the agent looks at its tables, keys, indexes and query plans in steps that you can follow and stop. With your permission, it also runs read-only queries, and changes data after you confirm each statement. See the [guide](docs/user-guide.md#agent).
- **SQL Assistant**: Optional, with your own Anthropic or OpenAI-compatible service, or Ollama. Press `⌘ I` in the editor to write, change, fix, explain or optimize SQL, and accept the proposal as a comparison. It selects the relevant tables, logs exactly what was sent, and checks the names in the reply against the database. It never runs SQL. See the [guide](docs/user-guide.md#sql-assistant).
- **Interface**: Chinese and English, switched in Settings without a restart.
- **Modeling, BI & Automation**: Data Modeler supporting Crow's Foot / IDEF1X / UML / Simple notations, notes, and bidirectional DDL sync; interactive cross-filtered BI charts; Data Dictionary export (Markdown, HTML, PDF); profiling & cross-engine search; cron-scheduled batch jobs with headless CLI (`tabula list-jobs` / `tabula run-job`).

## Keyboard Shortcuts

Replace `⌘` with `Ctrl` on Windows and Linux. Customize workspace shortcuts in **Settings → Shortcuts**.

| Action | Default Shortcut |
| --- | --- |
| Command Palette | `⌘ K` |
| Search database objects | `⌘ P` |
| New connection / New query | `⌘ Shift N` / `⌘ N` |
| Open SQL file | `⌘ O` |
| Close tab / Reopen closed query | `⌘ W` / `⌘ Shift T` |
| Run current statement or selection / Run all | `⌘ Enter` / `⌘ Shift Enter` |
| Cancel execution | `⌘ .` or `Esc` |
| Trigger completion | `Ctrl Space` |
| Save SQL / Preview staged table edits | `⌘ S` |
| Refresh | `⌘ R` or `F5` |
| Toggle sidebar / inspector / query log | `⌘ B` / `⌘ Shift I` / `⌘ Shift J` |
| Undo / Redo staged grid edits | `⌘ Z` / `⌘ Shift Z` |
| Open Settings | `⌘ ,` |

## Local Data & Security

- Connection profiles, layout, SQL drafts, and history are stored in the OS application data directory.
- Remembered passwords are stored in the native OS credential store (macOS Keychain, Windows Credential Manager, Linux Secret Service), or you can prompt on every connect.
- For production databases, prefer read-only database accounts alongside Tabula's read-only mode, safe mode, and production environment badge.
- Connection sync, AI assistant, plugins, and the update check at launch are strictly opt-in. There is no telemetry; see [Privacy](docs/user-guide.md#privacy).

## Building from Source

Tabula uses the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (Rust 2024 edition). Nightly `rustfmt` is used for import grouping. Keep `.cargo/config.toml`, `vendor/`, and `Cargo.lock` intact. For Linux system dependencies, see [`.github/workflows/package.yml`](.github/workflows/package.yml).

```sh
# Run in development mode
cargo run --locked

# Format & lint
cargo +nightly fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Run tests
cargo test --locked --all-targets

# Build release binary
cargo build --locked --release
```

### Packaging on macOS

```sh
cargo install cargo-packager --version 0.11.8 --locked
make package FORMATS=app,dmg
codesign --verify --deep --strict dist/Tabula.app
hdiutil verify dist/Tabula_*.dmg
```

> Local builds use ad hoc signing without Developer ID notarization. See [Releasing](docs/releasing.md) for signed builds. External database integration tests are skipped by default; see [docs/performance-validation.md](docs/performance-validation.md) for validation details.

## Contributing

Contributions are welcome! Please read [`CONTRIBUTING.md`](CONTRIBUTING.md) and [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) before submitting issues or pull requests. To report a security issue, see [`SECURITY.md`](SECURITY.md).

## License

Tabula is dual-licensed under either of:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.

Non-Windows builds include vendored unixODBC under LGPL-2.1; see [docs/licenses/unixODBC-LGPL-2.1.txt](docs/licenses/unixODBC-LGPL-2.1.txt).
