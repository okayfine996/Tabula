# PRD: Tabula — Open-Source Navicat Premium Parity (Non-Cloud)

| Field | Value |
| --- | --- |
| **Status** | Active |
| **Scope** | All Navicat Premium non-cloud features |
| **Excluded** | Navicat Cloud SaaS (cloud sync, team collaboration workspaces, license server, cloud backup hosting) |
| **Tech Stack** | Rust 2024 + GPUI Kit (`#![forbid(unsafe_code)]`, local-first, OS keyring) |

## 1. Objective

Transform Tabula into a fast, native, open-source equivalent of Navicat Premium covering every local and client-server database administration, modeling, BI, migration, automation, and debugging workflow—while keeping Tabula's strengths: zero-cloud privacy, millisecond startup, pure-Rust memory safety, and transactional change preview.

## 2. Explicit Exclusions (Cloud SaaS)

The following Navicat Cloud features are intentionally out of scope:
- Navicat Cloud account login, cloud-hosted connection/query/model sync, and cloud collaboration projects.
- Hosted Navicat URI / cloud backup storage and subscription/license activation services.
- Note: Tabula's existing opt-in, passphrase-encrypted local folder sync (`tabula-sync.json`, Argon2id + AES-256-GCM) remains supported for user-owned folders (Git, iCloud, WebDAV).

## 3. Domain Parity Matrix & Acceptance Criteria

### 3.1 Database Engines & Connectivity (M1)
| Feature | Baseline | Target Parity |
| --- | --- | --- |
| Relational engines | SQLite, PostgreSQL, MySQL (MariaDB aliased), SQL Server, ClickHouse, ODBC | First-class `MariaDb`, pure-Rust `Oracle` (ORDS + ODBC-backed catalog), pure-Rust `Snowflake` (SQL REST API v2) |
| NoSQL engines | MongoDB, Redis (Direct/Cluster/Sentinel) | Retain full coverage and deepen studio workflows (M8) |
| SSH Tunnel | Agent / Password / Key + SHA-256 fingerprint / `known_hosts` | Retain + proxy chaining |
| HTTP Tunnel | Missing | HTTP/HTTPS `CONNECT` tunnel forwarder with Basic/Bearer auth and custom CA |
| Proxy | Missing | SOCKS5 (RFC 1928/1929) & HTTP `CONNECT` proxy for TCP and HTTP drivers |
| Connection organization | Single-level folders, 4 env colors | Nested `/` folders, custom `#RRGGBB` connection color picker |
| Connection tuning | Hardcoded timeouts | Per-connection connect timeout, query timeout, keepalive, charset, init SQL |
| Navicat `.ncx` | Missing | Import/export `.ncx` (v11–17) without persisting plaintext passwords |

### 3.2 Data Grid & Record Viewing (M2)
- Selected-cells live summary bar (Count, Non-Null, Distinct, Sum, Avg, Min, Max).
- Inline Grid/Form view toggle inside table tabs with Add/Delete row, binary/multiline support, and FK lookup.
- Inline FK lookup dropdown and "Jump to referenced record" from Data Grid cells.
- Inline `Cmd/Ctrl+F` Find & Replace bar with regex, case sensitivity, and numeric/date/text replace.
- Grouped `AND`/`OR` visual filter builder (`BETWEEN`, `NOT LIKE`, `NOT IN`, regex) and saved filter presets.
- Rich cell viewers: JSON, Hex, Image, Memo/Text, DateTime, plus XML tree, HTML/Web preview, and Geometry (WKT/GeoJSON).

### 3.3 Table Designer & Object Browser (M3)
- Table Designer tabs: Fields (composite PK, auto-increment/identity, comments, column reorder, SQLite table-rebuild, SQL Server `sp_rename`), Indexes, Foreign Keys, Check Constraints, Triggers, Options (engine/charset/collation/comment/tablespace), SQL Preview.
- Multi-database expandable Object Tree (Databases → Schemas → Tables/Views/MatViews/Functions/Procedures/Triggers/Events/Sequences/Indexes/Users/Queries/Models/Backups).
- Persistent Object Info metadata pane and full object context menus (Design, Rename, Duplicate, Truncate, Dump SQL, Import Wizard).
- Visual designers for Views, Functions, Procedures, Triggers, Events, Sequences, plus Execute Function/Procedure dialog.

### 3.4 SQL Editor, Query Builder, Explain, Debugger & Console (M4)
- Recursive SQL formatter with configurable profiles (clause breaks, comma style, alignment, casing).
- Fuzzy/subsequence code completion covering SQL Server, ClickHouse, Oracle, Snowflake, `schema.table`, CTE columns, and function hints.
- Interactive Snippets (insert at cursor, categories, tab-stop placeholders, built-in dialect library).
- Interactive SQL/NoSQL Console (REPL) tab inside the workspace.
- Visual Query Builder: drag-to-join canvas, `RIGHT`/`FULL`/`CROSS` joins, multi-column joins, `HAVING`, `UNION`/`INTERSECT`/`EXCEPT`, grouped boolean logic, expressions, SQL-to-Builder reverse parser.
- Explain: interactive 2D node-graph plan view, side-by-side plan comparison, MySQL `SHOW PROFILES` / status-delta tab.
- Debugger: PL/pgSQL Step Out, Watch expressions, runtime variable modification (`pldbg_deposit_value`), conditional breakpoints, global listener, plus MySQL/SQL Server routine trace runner.

### 3.5 Data Modeler (M5)
- Notations: Crow's Foot (IE), IDEF1X, UML, Barker with cardinality and identifying/non-identifying lines.
- Visual canvas: drag-to-connect relationships, orthogonal routing, multiple diagrams per model, layers, notes/shapes/subject areas, alignment tools, minimap.
- Full column/constraint/index/FK editing, Views/Triggers/NoSQL modeling, Conceptual → Logical → Physical conversion.
- Full bidirectional Model ↔ Database Synchronization (ALTER/DROP/CREATE tables, columns, indexes, FKs) and multi-page PDF printing.

### 3.6 Import/Export, Transfer, Sync, Backup, Synthesis & Batch Jobs (M6)
- Import/Export wizards: Fixed-Width TXT, HTML tables, Update/Delete/Copy modes, custom match keys, Continue-on-Error, custom date/number formats, streaming imports, export encoding/delimiter/NULL/codec options, multi-sheet XLSX, saved profiles.
- Run SQL File modal: encoding picker, continue-on-error, transaction wrap, SQL Server `GO` splitter, `.sql.gz` streaming.
- Streaming Data Transfer & full Data/Structure Sync (custom comparison keys, WHERE filters, ALTER/DROP DDL, views/triggers/routines/events/sequences).
- Backup archives (`.zip`/`.sql.gz` + manifest) with selective object restore, single-snapshot SQL dump, multi-row inserts, triggers/routines.
- Data Generation & Masking: 50+ locale-aware generators, NULL rate, uniqueness, multi-table FK generation, numeric noise, date shift, deterministic hashing.
- Batch Jobs: cron schedules, Structure Sync / Data Sync / Multi-statement SQL / Maintenance / Restore steps, webhooks/hooks, output templates/retention, headless `tabula run-job` CLI + OS scheduler config export.

### 3.7 BI Charts, Data Dictionary, Profiling & Search (M7)
- Interactive Charts: mouseover tooltips, click cross-filtering, drill-down, multi-series/stacked/dual-axis, 2D matrix heatmap, Pivot/Crosstab, Box Plot, Candlestick, calculated fields, slicer & Markdown widgets, Dashboard PDF/PNG export.
- Data Dictionary: PDF export (cover/TOC/headers/footers), triggers/functions/procedures/sequences/ER diagrams, customizable templates.
- Data Profiling: stddev/variance/quartiles, mixed-column handling, string length/patterns, date distributions, server-side profiling, HTML/CSV export.
- Full DB Search: cross-database/multi-schema, routines/triggers/events, Regex/Whole-Word/Case-Sensitive, click-to-open results, CSV/JSON export.

### 3.8 Server Monitor, Access Control, MongoDB Studio & Redis Studio (M8)
- Server Monitor: live time-series sparklines/gauges, MySQL Replication/Slowlog/InnoDB, PG `pg_stat_statements`/WAL/Vacuum, Mongo `currentOp`/ReplSet/Profiler, Redis Slowlog/Config/BigKeys/Cluster, ClickHouse Kill/Merges.
- Access Control: MongoDB Users/Roles, Redis ACL, `CREATE USER`, password/attributes/limits, full privilege matrix (`GRANT OPTION`, schema/column/routine grants, PG RLS).
- MongoDB Studio: Table view alongside Tree/JSON, inline Tree field edit, GridFS browser, Schema Validation editor, View designer, full Index Manager, Aggregation per-stage live preview, `mongosh` shorthand parser.
- Redis Studio: `:` namespace tree, Bitmap/HyperLogLog/Geo/RedisJSON editors, Stream Consumer Groups & `XTRIM`, value formatters (JSON/MsgPack/Gzip), BigKeys/Memory analyzer, Slowlog, live `MONITOR`, DB switcher with key counts.

### 3.9 Workspace UX, Menus, Shortcuts & i18n (M9)
- Optional dockable/tabbed Studio tool views alongside SQL/Grid splits (in addition to modal quick access).
- Expanded native app menu bar (`连接`, `工具`, `收藏`), toolbar Tools dropdown, and comprehensive shortcuts.
- Full bilingual i18n (`zh-CN` / `en-US`) with live Settings toggle.
- Updated documentation (`README.md`, `README.zh-CN.md`, `CHANGELOG.md`) and full release audit.

## 4. Non-Functional & Security Requirements

- `#![forbid(unsafe_code)]` across the crate.
- Zero `unwrap()`, `expect()`, `todo!()`, `unimplemented!()`, `dbg!()`, `println!()` in production code.
- Validate all external/file/URI/XML inputs with explicit byte-length and collection caps.
- Never write passwords, tokens, passphrases, or proxy/tunnel secrets to TOML, JSON, `.ncx`, or logs; store secrets strictly in OS keyring.
- Use `rustls` (`aws-lc-rs`) for all TLS; constant-time comparison where applicable; `tokio::time::timeout` on all network/disk I/O.
