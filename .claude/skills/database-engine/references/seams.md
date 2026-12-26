# Engine Seams

What a new engine has to answer, in the order of the work. The compiler reports the first table. The rest is hidden or refused until you add it.

## Reported by the compiler

| File | What to add |
| --- | --- |
| `src/config/connection.rs` | The variant of `DatabaseKind`. Its name is stored and never changes |
| `src/engine/mod.rs` | The module, the entry in `ALL` and the arm in `engine()` |
| `src/config/ncx.rs` | The type code of Navicat, or `None` |
| `src/ui/style.rs` | Icon and color |

## Required, and dangerous when wrong

A wrong answer here corrupts data or bypasses a safety check. Confirm each one in the documentation of the vendor and test it against a real server.

| Contract | Question |
| --- | --- |
| `LexicalRules` | Where does a string, a quoted name and a comment end? Does a backslash escape? What separates statements, also inside procedures? |
| `GuardRules` | Which statements write, change permissions, stop sessions or touch files? An unknown keyword counts as harmless |
| `TextRules` | How are names quoted, limited in length and qualified? How is a page of rows requested? |
| `TableData::literal` | How are bytes, booleans, dates and special numbers written? |
| `TableData::matches` | How is a row found by its old values, including NULL and text that a collation treats as equal? |
| `TableData::rules` | Which types does the catalog report for numbers, booleans and binary data? Range checks depend on these lists |
| `CommandLanguage::parse` | For an engine without SQL: allow known reads, and treat everything else as a write |
| `CommandLanguage::reading` | The commands that the agent may run without SQL. List what is safe, limit how much a command can read, and check it again in `read_only_query`. A command that only reads can still write a cache, run a script or block the server |
| `EngineInfo::options` | Which connection options does the driver really apply? The form offers no others |

## Optional

Each contract makes one feature visible. Add it with its live test.

| Contract | Feature |
| --- | --- |
| `TableDesign` | Table designer, structure comparison, models, tables made from a file, transfer targets |
| `Objects` | Object browser and object designer |
| `Explain`, `Monitor`, `Maintenance` | Plans, server monitor, maintenance |
| `Accounts` | Accounts, roles and the privilege matrix |
| `ServerBackup` | Backups on the disk of the server |
| `EditorRules`, `parser`, `console` | Completion, snippets, syntax help |
| `EditorRules::names` | Whether the assistant checks the tables and columns in a reply. Leave it `None` until `live_assistant_compares_names` covers the engine, because a missing hidden column or system table calls a correct name missing |

## Easy to miss

- An option that the driver never reads, such as a timeout, does nothing and reports nothing.
- `sql_dialect()` of the driver differs from the configured kind for ODBC. Features use the connected one.
- An HTTP client uses the proxy of the system by default. Use `db::proxy::route_http`.
- Engines whose types carry their own nullability, such as ClickHouse, need `TableDesign::required_type`.
- Implicit commits have to be tracked by the driver, or the app shows an open transaction that has ended.

## Outside `src`

- `scripts/docker-tests.py` (`IMAGES`, `configuration`, `suite`) and `connect_test` in `src/studio/checks.rs`
- The support tables in `README.md` and `README.zh-CN.md`

## Checking the boundary

`test_should_name_single_engines_only_in_listed_places` fails when a file outside the engine directories names a single engine. Extend its list only for a place that the design document allows.
