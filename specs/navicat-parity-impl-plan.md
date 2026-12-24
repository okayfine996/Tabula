# Implementation Plan: Tabula — Open-Source Navicat Premium Parity

Derived from [navicat-parity-prd.md](navicat-parity-prd.md).

## Milestones & Dependency Order

| Milestone | Scope | Primary Modules | Status |
| --- | --- | --- | --- |
| **M0** | Fix baseline compile error/warning + parity PRD & impl plan | `src/studio/charts/filter.rs`, `src/ui/studio/charts/controls.rs`, `specs/` | Done |
| **M1** | First-class `MariaDb`, `Oracle` (ORDS + ODBC-backed), `Snowflake` (SQL REST API v2); HTTP Tunnel & SOCKS5/HTTP Proxy; Connection Colors, Nested `/` Folders, Timeouts/Charset/InitSQL; Navicat `.ncx` import/export | `src/config/{connection,http_tunnel,proxy,ncx,keyring,credentials,sync}.rs`, `src/engine/{oracle,snowflake,network}`, `src/db/{mod,http_tunnel,proxy,ddl,explain,schema_diff,sql_splitter,sql_tools/mod}.rs`, `src/ui/{style,sidebar,connections,connections/tunnel_form,connection_sync,chrome}.rs` | Done |
| **M2** | Data Grid & Record Viewing (summary bar, inline Form toggle + Add/Delete, inline FK lookup + jump, inline `Cmd+F` Find/Replace w/ regex, grouped AND/OR filters + saved presets, XML/HTML/Geometry viewers) | `src/ui/{grid,results,records/*,table_query,inspector/*}.rs` | Done |
| **M3** | Full Table Designer (FK/Check/Triggers/Options/Composite PK/SQLite rebuild/MSSQL `sp_rename`), expandable Object Tree, Object Info pane, context menus, visual object designers & Execute Routine dialog | `src/db/ddl.rs`, `src/ui/{designer,ddl,field_editor,structure,sidebar,catalog}.rs`, `src/studio/object/*` | Done |
| **M4** | SQL formatter profiles, fuzzy/CTE/multi-dialect completion, interactive snippets, SQL/NoSQL Console REPL, Visual Query Builder canvas + reverse parser, 2D Explain graph + comparison + MySQL profiler, Debugger upgrades | `src/db/{sql_splitter,explain*,sql_tools/*}.rs`, `src/sql_completion.rs`, `src/studio/{builder,debugger/*}.rs`, `src/ui/{editor*,plan,studio/builder,studio/debugger/*}.rs` | Done |
| **M5** | Full Data Modeler (Crow's Foot/IDEF1X/UML, multi-diagram, layers, notes/shapes, full constraint editing, views/NoSQL, model conversion, bidirectional DB sync, multi-page PDF) | `src/studio/model/*`, `src/ui/studio/model/*` | Done |
| **M6** | Import/Export wizards + saved profiles, Run SQL File modal (`.sql.gz`, `GO`, continue-on-error), streaming Transfer/Sync, Backup archives, 50+ Generators & Masking, Batch Jobs (cron, CLI `run-job`, OS scheduler export) | `src/import*`, `src/export/*`, `src/restore.rs`, `src/studio/{transfer,bulk,compare*,synthesis,jobs/*,maintenance}.rs` | Done |
| **M7** | Interactive BI Charts (tooltips, cross-filter, multi-series/stacked/dual-axis/2D heatmap/Pivot/BoxPlot, slicers, PDF/PNG), Dictionary PDF & full objects, Profiling enhancements, Cross-engine Search | `src/studio/{charts/*,dictionary,profile,search}.rs`, `src/ui/studio/{charts/*,dictionary,profile,search}.rs` | Done |
| **M8** | Server Monitor sparklines & engine topics, Access Control (Mongo/Redis ACL, `CREATE USER`, privilege matrix), MongoDB Studio (Table view, GridFS, Schema Validation, Views, Indexes, Pipeline preview, `mongosh`), Redis Studio (Namespace tree, Bitmap/HLL/Geo/JSON, Consumer Groups, BigKeys, Slowlog, MONITOR) | `src/studio/{monitor,access,mongo/*,redis/*}.rs`, `src/ui/studio/{monitor,access,documents,mongo/*,redis/*}.rs` | Done |
| **M9** | Dockable/tabbed Studio views, native menus (`连接`/`工具`/`收藏`), toolbar dropdown & shortcuts, bilingual i18n (`zh-CN`/`en-US`), READMEs & final verification | `src/app_menu.rs`, `src/shortcuts.rs`, `src/i18n.rs`, `src/ui/{chrome,workspace,preferences,studio/mod}.rs`, `README*.md` | Done |
| **M10** | Remaining non-cloud gaps, verified against real servers in Docker | `src/engine/oracle/`, `src/studio/{debugger,charts,dictionary,model,object,jobs}/`, `src/studio/{server_backup,mail}.rs`, `scripts/docker-tests.py` | Done, with the limits listed below |
| **M11** | One directory per database engine; a second comparison with Navicat for the open-source databases | `src/engine/`, `src/ui/{profiles,sidebar,table_query}.rs`, `scripts/docker-tests.py` | Done |

## Verification Gate Per Milestone

Before marking any milestone complete:
1. `cargo test --workspace --all-targets --all-features` — 0 failures.
2. `cargo +nightly fmt --all -- --check` — clean formatting.
3. `cargo clippy --workspace --all-targets --all-features -- -D warnings` — 0 warnings/errors.
4. Security & hygiene audit on `git diff` (no `unsafe`, no `unwrap`/`expect`/`todo!`, no plaintext secrets).

## Milestone M1 Detailed Checklist

- [x] M1.1 First-class `DatabaseKind::{MariaDb, Oracle, Snowflake}` with helper predicates (`is_mysql_family`, `is_relational`), URI parsing, and exhaustive match updates across `db`, `import`, `export`, `studio`, `ui`.
- [x] M1.2 Pure-Rust `SnowflakeDriver` (`src/engine/snowflake/driver.rs`) using Snowflake SQL REST API v2 (`/api/v2/statements`) with TLS, SSH tunnel, proxy, HTTP tunnel, polling, partition reading, cancellation, and typed `DbValue` mapping.
- [x] M1.3 Pure-Rust `OracleDriver` (`src/engine/oracle/driver.rs`) supporting ORDS (`/_/sql`) and ODBC-backed full Oracle catalog queries.
- [x] M1.4 Transport layer: `HttpTunnelConfig` + `ProxyConfig` (HTTP `CONNECT` & SOCKS5 with RFC 1929 auth), keyring/credentials/sync integration, `src/db/proxy.rs` + `src/db/http_tunnel.rs` with loopback mock server tests.
- [x] M1.5 Connection colors (`#RRGGBB`), nested `/` folder tree with drag-and-drop, per-connection tuning (`connect_timeout_secs`, `query_timeout_secs`, `keepalive_secs`, `charset`, `init_sql`), Navicat `.ncx` import/export (`src/config/ncx.rs`), and UI integration (`connections.rs`, `tunnel_form.rs`, `connection_sync.rs`, `sidebar.rs`, `chrome.rs`, `style.rs`).

## Milestone M3 Detailed Checklist

- [x] M3.1 `src/db/ddl.rs`: Composite PKs, `auto_increment`, column comments, FKs, CHECK constraints, table options, SQL Server `sp_rename`, and transactional SQLite table-rebuild DDL (`sqlite_rebuild_sql`) preserving data, indexes, and foreign keys.
- [x] M3.2 `src/ui/{ddl,designer}.rs`: 6-tab Table Designer (`字段`, `索引`, `外键`, `检查约束`, `表选项`, `SQL 预览`), `duplicate_table_sql`, `DdlDesignerForm`, and MariaDB/Oracle/Snowflake table action support.
- [x] M3.3 `src/ui/sidebar.rs`: Object category header context menus (`新建表`, `新建视图`, `打开对象设计器`, `刷新对象目录`), enhanced table context menu (`设计表`, `复制表（仅结构/结构与数据）`, `重命名表…`), and compact `object_info_strip`.
- [x] M3.4 `src/studio/object/{mod,catalog,draft}.rs` & `src/ui/studio/object/mod.rs`: PostgreSQL `EnumType` & `Extension` support, configurable Sequence/Event drafts, `Object::refresh_sql` (MatView), `Object::toggle_enabled_sql` (Trigger/Event), `Object::execute_sql` (Function/Procedure with `;` guard), SQL Server `sp_rename`/Oracle `RENAME`, and Studio Object UI controls.

## Milestone M4 Detailed Checklist

- [x] M4.1 `src/db/sql_splitter.rs`, `src/ui/{editor,editor_commands}.rs`: SQL Server `GO`/`GO <count>` batch splitting, `FormatProfile` (`standard`/`compact`/`expanded`) with leading commas & CASE indentation, wired into editor format menu.
- [x] M4.2 `src/sql_completion.rs`: Ranked fuzzy subsequence matching, CTE name & column inference, and `SqlServer`/`Clickhouse` dialect keywords & functions.
- [x] M4.3 `src/db/sql_tools/refactor.rs`, `src/ui/studio/refactor.rs`: Added `qualify_columns` (skipping ambiguous/declaration tokens) and `extract_to_cte`, wired into Refactor Studio 4-mode toolbar.
- [x] M4.4 `src/db/sql_splitter.rs`, `src/studio/parameters.rs`, `src/ui/{parameters,sidebar}.rs`: Multi-syntax parameters (`:name`, `@name`, `$name`, `{{name}}`), `Date`/`DateTime`/`List` types, bounded last-value memory, built-in dialect snippet templates, and insert-at-cursor.
- [x] M4.5 `src/studio/builder.rs`, `src/ui/studio/builder.rs`: `JoinKind` (`Left`/`Inner`/`Right`/`Full`/`Cross`), `NotLike`/`In`/`NotIn`/`Between`, `offset`/`having`, and `Query::from_sql` reverse parser wired into Builder UI.
- [x] M4.6 `src/db/explain.rs`, `src/db/explain/outline.rs`, `src/ui/plan.rs`: Safe non-ANALYZE DML explain, `Plan::diff` baseline comparison, and interactive 2D node-flow graph toggle.
- [x] M4.7 `src/studio/debugger/{mod,session}.rs`, `src/ui/studio/debugger/view.rs`, `src/db/console.rs`, `src/ui/query.rs`: `Command::StepOut` loop + button, console meta-commands (`\dt`, `\dv`, `\dn`, `\l`, `\d <table>`), and MongoDB `db.<coll>.find`/`countDocuments` shorthand.

## Milestone M5 Detailed Checklist

- [x] M5.1 `src/studio/model/mod.rs`: `Notation` (`CrowsFoot`, `Idef1x`, `Uml`, `Simple`), `DiagramNote`, `DiagramPage`, `Entity.color` (`#RRGGBB` validation), `add_note`, `align_to_grid`, and `promote_level`.
- [x] M5.2 `src/studio/model/drawing.rs`: Relationship `identifying`/`nullable` metadata, notation-specific SVG rendering (`CrowsFoot` crow's foot + circle/bar, `Idef1x` dot + dashed non-identifying, `Uml` cardinalities, `Simple` arrow), sticky note SVG rendering, and header colors.
- [x] M5.3 `src/studio/model/physical.rs`: `MariaDb`/`Oracle`/`Snowflake` DDL support, safe MySQL/MariaDB inline `COMMENT '...'` & PostgreSQL/Oracle `COMMENT ON COLUMN`, and full bidirectional `Document::sync_plan` (opt-in destructive `DROP COLUMN`/`DROP TABLE`).
- [x] M5.4 `src/ui/studio/model/{mod,canvas,edit,storage}.rs`: Notation picker, grid toggle & align-to-grid button, level promotion button, sticky notes canvas cards, column default/comment inputs, entity color swatches, and bidirectional sync toggle (`允许删除`).

## Milestone M6 Detailed Checklist

- [x] M6.1 `src/studio/maintenance.rs`, `src/ui/studio/mod.rs`: Enabled `MariaDb` maintenance parity plus MongoDB (`compact`, `validate`, `reIndex`) and Redis (`INFO memory`, `BGSAVE`, `BGREWRITEAOF`, `MEMORY PURGE`) maintenance tasks.
- [x] M6.2 `Cargo.toml`, `src/restore.rs`: Added `flate2 1.1.11` (`rust_backend`) and bounded `CappedReader` (2 GiB cap) for streaming `.sql.gz` restore & safety scanning (with `GO` support via `sql_splitter`).
- [x] M6.3 `src/studio/synthesis.rs`: Added 16 new generators (`Company`, `Address`, `City`, `Country`, `CreditCard` w/ Luhn checksum, `Iban`, `Ipv4`, `Url`, `Lorem`, `Status`, `Currency`, `Percentage`, `Semver`, `Username`, `ColorHex`) and 4 masking rules (`NumericNoise`, `DateShift`, `HashToken` SHA-256, ReDoS-safe `RegexMask`).
- [x] M6.4 `src/studio/jobs/schedule.rs`, `src/ui/studio/jobs/panel.rs`: Added 5-field `Schedule::Cron` parser & next-fire calculator, `export_crontab`, and XML-escaped `export_launchd_plist`, wired into Jobs UI.
- [x] M6.5 `src/runtime.rs`, `src/studio/jobs/{mod,manager}.rs`, `src/main.rs`: Added `tabula list-jobs` and `tabula run-job <name-or-id> [--allow-write]` headless CLI subcommands using `HeadlessConnector` & `Hub::run_once`.
- [x] M6.6 `src/export/{formats,mod}.rs`, `src/studio/compare/sync.rs`, `src/ui/studio/compare.rs`: Added `CsvOptions` (default `null_text = "NULL"`), batched `format_multi_row_inserts` (single-row for Oracle), and opt-in `ALTER COLUMN`/`DROP COLUMN` structure sync (`含改列`/`含删列`).
- [x] Finished in M10 (deferred from M6): Fixed-width TXT / HTML-table import parsers, saved import/export profile presets, and keyset streaming transfer beyond the existing 100k row safety cap.

## Milestone M7 Detailed Checklist

- [x] M7.1 `src/studio/charts/{scene,filter}.rs`, `src/ui/studio/charts/{plot,board}.rs`: Added `Scene::datum_at` hit-testing, `Filter::from_group` & `period`, and click-to-cross-filter `plot_clickable` wired into BI chart boards.
- [x] M7.2 `src/studio/profile.rs`, `src/ui/studio/profile.rs`: Added `sum`, `variance`, `stddev`, `q1`, `q3`, `duplicates`, `TextStats`, `Summary::to_csv`, UI stat cards, and CSV export.
- [x] M7.3 `src/studio/search.rs`, `src/ui/studio/search.rs`, `src/ui/studio/mod.rs`: Added `MatchMode` (`Contains`, `Exact`, `StartsWith`, `EndsWith`, `WholeWord`, ReDoS-safe `Regex`), `case_sensitive`, `MariaDb`/`Clickhouse`/`Oracle`/`Snowflake` support, `Report::to_csv`, and UI controls.
- [x] M7.4 `src/studio/dictionary.rs`, `src/ui/studio/dictionary.rs`: Populated `extra_objects` (triggers, functions, procedures, sequences, matviews), rendered in Markdown/HTML, and added `Dictionary::to_pdf` (`svg2pdf`) vector export.
- [x] Finished in M10 (deferred from M7): Dual-axis, BoxPlot, and Candlestick chart types, and standalone dashboard slicer widgets.

## Milestone M8 Detailed Checklist

- [x] M8.1 `src/ui/studio/monitor.rs`: Added bounded metric history sparkline strip (`SPARKLINE_LIMIT = 40`, min/latest/max) cleared on topic switch.
- [x] M8.2 `src/studio/access.rs`, `src/ui/studio/access.rs`: Added SQL Server `Action::Deny`, `sql_with_options(..., grant_option)` emitting `WITH GRANT OPTION`, UI switch, and unit test.
- [x] M8.3 `src/studio/redis/mod.rs`, `src/ui/studio/redis/mod.rs`: Added `group_by_namespace(&[(String, String)], ':')` and `tree_view` (`分组`/`列表`) toggle chip in `keys_list`.
- [x] M8.4 `src/studio/mongo/mod.rs`, `src/ui/studio/mongo/mod.rs`: Added `coll_mod_validator_cmd` and `"校验规则"` button in `mongo_bar`.
- [x] Finished in M10 (deferred from M8): MongoDB GridFS browser, tabular view, and full `mongosh` REPL; Redis Bitmap/HLL/Geo/JSON editors, Consumer Groups UI, BigKeys/Slowlog views, and live `MONITOR` stream; MongoDB/Redis ACL user editors.

## Milestone M9 Detailed Checklist

- [x] M9.1 `src/i18n.rs`, `src/config/settings.rs`, `src/main.rs`: Added `Locale` (`ZhCn` / `EnUs`), atomic active locale state, `t(locale, key)` lookup with fallback, persistent `AppSettings.locale`, startup sync, and unit test.
- [x] M9.2 `src/app_menu.rs`: Added macOS native `连接` / `Connection` and `工具` / `Tools` menus reusing existing `ui::*` actions and localized all native menu titles/items via `i18n::t`.
- [x] M9.3 `src/ui/preferences.rs`: Added `语言 / Language` toggle (`简体中文` / `English`) wired to `i18n::set_current`, menu refresh, and settings persistence; localized core appearance/editor/SQL-format headings.
- [x] M9.4 `README.md`, `README.zh-CN.md`: Added Oracle and Snowflake rows to Supported Databases and summarized `.ncx`, tunnels, CLI batch jobs, `.sql.gz` restore, Data Modeler notations/sync, interactive charts, and Dictionary PDF export.
- [x] Finished in M10 (deferred from M9): the whole interface is available in Chinese and English, including the studio pages, messages and the `list-jobs`/`run-job` output. Dockable studio tabs are done.

## Milestone M10 Detailed Checklist

- [x] M10.1 Native Oracle driver (Oracle Net, pure Rust) next to ORDS and ODBC: catalog, paging, scripts, transactions, cancellation, import, export, transfer, table design, structure sync and explain.
- [x] M10.2 PL/SQL debugger on `DBMS_DEBUG` for standalone and package routines: breakpoints, conditions, watches, assignment, stepping and frames. See `docs/oracle-debugger.md`.
- [x] M10.3 Server-side backup: Oracle Data Pump and SQL Server `BACKUP`/`RESTORE`.
- [x] M10.4 Batch jobs: script, SQL file, structure sync and maintenance steps, and e-mail notifications.
- [x] M10.5 Access (`.mdb`, `.accdb`) import, and copying tables between connections.
- [x] M10.6 Model: Barker notation and changing fields of several entities at once.
- [x] M10.7 Dashboard: charts on a query that runs again on refresh, and page filters applied to all pages.
- [x] M10.8 Object designer: domains, composite types, aggregates, rules, partitions and tablespaces for PostgreSQL; partitions for MySQL and MariaDB; packages, object types and synonyms for Oracle.
- [x] M10.9 Dictionary: templates (title, note, color, content) and a complete multi-page PDF.
- [x] M10.10 MySQL and MariaDB: `SHOW PROFILE` for the current query.
- [x] M10.11 Defects found by the live tests: structure sync between databases of the same kind no longer replaces a type it does not know with a text type, and Data Pump exports use a change number, because `FLASHBACK_TIME` left out rows committed in the last few seconds.
- [x] M10.12 Oracle access: create, change and drop logins, and edit system, role and object grants, tested against Oracle in Docker.
- [x] M10.13 Sign-in through LDAP (PostgreSQL) and PAM (PostgreSQL and MariaDB), tested against real servers with `--accounts`.
- [x] M10.14 ODBC catalog, paging and import, tested on Linux with Debian's `odbc-postgresql` driver. The driver manager needs a UTF-8 locale, which the macOS bundle now sets. See `docs/odbc.md`.
- [x] M10.15 English interface: texts are looked up in `src/i18n/en-US.json`. See *Interface text* in `CONTRIBUTING.md`.
- [x] M10.16 Kerberos sign-in for PostgreSQL and MongoDB with the tickets of the system, tested with a real KDC through `--kerberos`. See `docs/kerberos.md`.
- [x] M10.17 SQL Server: a driver with separate editor and browser sessions, `GO` batches, defaults, column comments, types and synonyms, tested against SQL Server 2022, including transfers in both directions with PostgreSQL, MySQL, MariaDB and Oracle.

## Milestone M11 Detailed Checklist

- [x] M11.1 Every database is an engine in `src/engine/`, and shared code asks it instead of matching on the kind. See [database-engine-design.md](database-engine-design.md). A test keeps it that way.
- [x] M11.2 Connection profiles: several sets of settings, each with its own credentials, below one connection.
- [x] M11.3 Table profiles: filter, order, hidden and frozen columns, and widths.
- [x] M11.4 MongoDB: an inline `mapReduce` counts as a read, runs in scheduled jobs and shows its rows.
- [x] M11.5 Defects found by new live tests: a file with `true` and `false` could not be imported into the table that Tabula made for it in MySQL and MariaDB; tables drawn in the model designer were refused by ClickHouse; a proxy set in the system replaced the SSH tunnel, HTTP tunnel or SOCKS5 proxy of connections that use HTTP.
- [x] M11.6 Valkey runs the whole Redis suite. TiDB was checked by hand as MySQL: browsing, editing, import, models, structure sync and jobs work. The lock list, the InnoDB status, triggers and routines do not, because TiDB lacks them.

### Known limits

- The SQL Server image needs `ACCEPT_EULA=Y`, which only the person running the tests can accept, so the default test run leaves it out: `ACCEPT_EULA=Y python3 scripts/docker-tests.py sqlserver`. Named instances and Windows sign-in are not supported.
- Snowflake has no container, so its driver is only tested against a mock server.
- Kerberos sign-in is not offered for SQL Server, because it cannot be tested here, and it has not been tested on Windows. PostgreSQL refuses it there.
- The sample database and its queries, generated sample names, and log lines stay in Chinese when the interface is English.
