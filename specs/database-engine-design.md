# Database Engine Architecture

How Tabula supports database engines. The code follows this design since December 2026.

The goal is to make adding a database cheap and safe for the maintainer. Third-party drivers, plugin processes and dynamic loading are out of scope: every engine is compiled in.

The step-by-step procedure for adding or changing an engine lives in the `database-engine` skill (`.agents/skills/database-engine/`, mirrored in `.claude/skills/`). This document holds the design.

## Aims

Behavior used to be selected by matching on `DatabaseKind` at the point of use, in about 50 files. A new engine compiled and silently inherited what had been written for another database: how strings are escaped, which statements count as writes, how rows are matched.

The design has two aims: one place per engine, and no inherited default where a wrong answer corrupts data or weakens a safety check.

## Structure

```text
┌──────────────────────────────────────────────────────────────┐
│ ui/            renders; asks the engine what it supports      │
└───────────────┬──────────────────────────────────────────────┘
                ▼
┌──────────────────────────────────────────────────────────────┐
│ studio/  import  export  restore  sql_completion              │
│ engine-neutral features, driven by the engine contracts       │
└───────────────┬──────────────────────────────────────────────┘
                ▼
┌──────────────────────────────────────────────────────────────┐
│ engine/                                                       │
│   mod.rs      Engine trait, registry, DatabaseKind::engine()  │
│   connect.rs  secrets, HTTP tunnel, proxy, timeouts           │
│   info.rs     EngineInfo and its enums (plain data)           │
│   dialect.rs  data.rs  design.rs  objects.rs  monitor.rs  …   │
│               one contract per file                           │
│   network/    sqlx driver of PostgreSQL, MySQL and MariaDB    │
│   mysql/      mod.rs  dialect.rs  data.rs  design.rs  …       │
│   oracle/     the same, with its own driver.rs                │
└───────────────┬──────────────────────────────────────────────┘
                ▼
┌──────────────────────────────────────────────────────────────┐
│ db/                                                           │
│   contracts   DatabaseDriver, DbValue, TableSchema            │
│   algorithms  splitter, DDL, diff, explain                    │
│   transport   SSH tunnel, HTTP tunnel, proxy                  │
└───────────────┬──────────────────────────────────────────────┘
                ▼
┌──────────────────────────────────────────────────────────────┐
│ config/        ConnectionConfig, DatabaseKind, keyring, sync  │
└──────────────────────────────────────────────────────────────┘
```

The two lower layers read an engine through `DatabaseKind`: `config` needs schemes and ports to parse an address, and the algorithms in `db` need the text rules. They never name a single engine. `EngineInfo` and the rules are static data and do not reference `studio` or `ui`.

## Contracts

`src/engine/mod.rs` defines `Engine`. The doc comments there and in the file of each contract are the reference. This is the overview:

| Method | Contract | Answers | If missing |
| --- | --- | --- | --- |
| `info` | `EngineInfo` | Name, address schemes, port, transport, data model, form, namespaces, connection options | Required |
| `rules` | `SqlRules` | `LexicalRules`: how a script is read. `GuardRules`: what writes and what is dangerous. `TextRules`: quoting, strings, paging, name limits | Required. Every field is listed, so none is inherited |
| `connect` | `DatabaseDriver` | Opens a connection | Required |
| `commands` | `CommandLanguage` | Splits, formats and classifies commands of an engine without SQL. Its `reading` lists the commands that the agent may run | The engine speaks SQL. Without `reading`, the agent cannot read data |
| `data` | `TableData` | Literals, column types, row matching, conflicts, generated columns | Import, transfer and row edits are refused |
| `design` | `TableDesign` | Creating and changing tables, comparing and modeling structures | The designer is hidden |
| `objects` | `Objects` | Views, routines, triggers and other objects | The object browser is hidden |
| `explain` | `Explain` | Reading and rendering plans | Plans are hidden |
| `monitor` | `Monitor` | Sessions, locks, statements, replication | The monitor is hidden |
| `maintenance` | `Maintenance` | Vacuum, analyze, check and similar tasks | The tasks are hidden |
| `accounts` | `Accounts` | Accounts, roles and privileges | Access control is hidden |
| `server_backup` | `ServerBackup` | Backups on the disk of the server | The page is hidden |
| `parser`, `editor`, `console` | Editor help | Highlighting, completion, snippets, `\d` shortcuts, checking the names in AI replies | A generic answer, because these only advise. `EditorRules::names` is `None`, so names are not checked |

`stored_port`, `uri_options`, `implied_ssl_mode`, `split_path` and `uses_http` have defaults and exist for engines whose addresses need more than `EngineInfo` can say.

Most contracts have two parts: a static struct of rules, which shared code reads, and a few methods for what does not fit a template. Prefer a field when the difference is a word or a yes or no, and a method when it is an algorithm.

`engine::open` resolves the secrets, opens the HTTP tunnel or proxy, calls `connect`, and adds the query limit and the keep-alive. An engine never reads the keyring. SSH is different: each driver opens its own `SshTunnel`, because it must keep verifying TLS against the remote host name rather than the loopback address. A driver that sends HTTP uses `db::proxy::route_http`, so that a proxy of the system cannot take the request before it reaches the tunnel.

Compatible engines share an implementation. MariaDB is the MySQL struct with other values and overrides only what differs.

### DatabaseDriver

`DatabaseDriver` in `src/db/mod.rs` stays as it is, including separate editor and object-browser sessions. Two rules apply:

- An engine that learns its real dialect while connecting reports it from `sql_dialect()`. ODBC does this today. Features must use the connected dialect (`Active::dialect()` in `ui`), not the configured kind.
- `postgres_pool()`, `mongo_database()` and `redis()` serve features that exist for one engine only. Do not add another such accessor for a feature that could be expressed through `Engine` or `Dialect`.

## Where matching on `DatabaseKind` is allowed

| Location | Reason |
| --- | --- |
| `src/engine/` | The registry, and the engines themselves |
| `src/ui/style.rs` | Icon and color are presentation |
| `src/config/ncx.rs` | Maps another product's type codes |
| `src/studio/debugger/`, `src/studio/mongo/`, `src/studio/redis/` and their `src/ui/studio/` counterparts | Features of a single engine |
| `src/config/connection.rs`, `src/ui.rs`, `src/db/demo.rs` | A file path and the demo are SQLite. A new connection form starts with PostgreSQL |
| `src/db/sql_splitter/sqlserver.rs`, `src/db/sql_tools/mod.rs` | The grammar of T-SQL batches, chosen by `ScriptStyle::Batches`, and the PL/pgSQL colors of the debugger |
| Tests | Fixtures |

The matches in the registry, `style.rs` and `ncx.rs` are exhaustive, so the compiler reports a missing engine. Everywhere else, ask the engine. `test_should_name_single_engines_only_in_listed_places` in `src/engine/tests.rs` fails when another file names one.

## Compatibility constraints

- **`DatabaseKind` stays a closed enum, and existing variant names never change.** They are stored in the connection file, the encrypted sync bundle and scheduled jobs.
- **Do not change what `ConnectionConfig` serializes for an existing connection.** `src/studio/jobs/mod.rs` fingerprints the serialized config, so a new always-written field, or a default port that used to be absent, detaches saved jobs from their connection.
- **Stored field names stay, even when they are too narrow.** A second file-based engine stores its path in `sqlite_path`.
- **A new variant is not readable by older builds.** `load_connections_from` parses the whole file at once, so one unknown kind makes an older build reject every connection. Say so in the commit message that adds an engine, which feeds the changelog.

## Adding an engine

| Class | Example | Work |
| --- | --- | --- |
| Works through an existing kind | Valkey as `Redis`, TiDB as `Mysql` | Test it, document it, and add no variant |
| Same protocol, different behavior | MariaDB next to MySQL | Another value of the family's struct, with overrides for the differences |
| New SQL database | ClickHouse | A directory with `info`, `rules`, `connect` and `data`. Then one optional contract at a time |
| No SQL | Redis | `info`, `connect` and `commands`. `rules` is `UNKNOWN`, and the SQL contracts stay absent |

An engine is usable after the required methods. Leave the others out until they have a test against a real server: the matching page is hidden, or the action returns an error.

Add a contract method together with its first caller. If shared code needs an answer that no contract gives, add the method and answer it for every engine in the same change.

## Decisions

| Decision | Alternative | Why |
| --- | --- | --- |
| Closed enum plus a trait per engine | String driver ids and a runtime registry | All engines are compiled in, so exhaustiveness checks are worth more than openness, and stored data keeps its format |
| Required methods for lexing, guards and literals | Defaults for everything | A silent wrong default is the failure seen today |
| Dialect is code with some data tables | Fully declarative dialects | Type validation, SQLite rebuilds and procedural blocks are algorithms |
| Keep the `DatabaseDriver` trait | Split it into capability traits first | The cost of adding an engine is in the dialect and feature matches, not in the driver |
| No variant for a server that already works through an existing kind | One variant per product | Every variant has a permanent cost in stored data and tests |
