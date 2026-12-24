---
name: database-engine
description: How Tabula supports database engines. Use before adding a database (for example TiDB, CockroachDB, DuckDB, DB2), changing how an existing one connects, quotes, pages, imports, explains or is monitored, or editing anything that matches on `DatabaseKind`. Covers the architecture, the order of work, the answers that corrupt data when they are wrong, and the checks required before finishing.
---

# Database Engine

Each database is one engine: connection metadata, a dialect, a driver and optional feature data, kept in one directory. The rest of the app asks the engine instead of matching on `DatabaseKind`.

## Read only what the task needs

| Task | Read |
| --- | --- |
| Any engine work | `specs/database-engine-design.md`: the *Contracts* and *Adding an engine* sections |
| Adding an engine | [references/seams.md](references/seams.md): what an engine has to answer, and what happens when an answer is wrong |
| Quoting, literals, paging, splitting, read-only or safe mode | [references/dialect.md](references/dialect.md) |
| Before finishing | [references/verification.md](references/verification.md) |
| Changing the connection form or any other UI | The `gpui-kit-design-guides` and `gpui-kit` skills as well |

## Rules

1. **Do not add engine behavior through a `DatabaseKind` match outside the allowed locations** listed in the design document. A test in `src/engine/tests.rs` enforces this.
2. **Never use `_ =>` to choose engine behavior.**
3. **Refuse instead of guessing.** If the engine's behavior is unknown or untested, return an error or hide the feature. Do not borrow PostgreSQL or generic SQL behavior because it looks close.
4. **Take engine facts from the vendor's documentation**, for the versions you support. Do not rely on memory for escaping rules, paging syntax, catalog views or cancellation.
5. **Use the connected dialect, not the configured kind**, in features that run against a live connection. ODBC only learns its dialect while connecting.
6. **Keep stored data readable.** Do not rename `DatabaseKind` variants or change what `ConnectionConfig` serializes.
7. **Keep refactoring and new behavior in separate commits.** A refactoring leaves generated SQL unchanged.

## Adding an engine

1. **Classify it.**
   - *Already works*: connect to it with an existing kind and test it. If it behaves correctly, document it and stop. Generic ODBC can also be enough.
   - *Compatible with differences*: reuse the family's driver and dialect, and record only the differences.
   - *New*: it needs its own driver, dialect or command language.
2. **Write down the facts** with a documentation link for each: wire protocol, default port, TLS options, namespaces, identifier quoting and case folding, string and binary literals, boolean literals, paging, transactions, whether DDL is transactional, cancellation, catalog views, explain, and commands that write or administer.
3. **Choose a driver crate** under the project's dependency rules. Prefer pure Rust with `rustls`. A driver that cannot cancel a query or cannot use the shared tunnel address needs a stated plan.
4. **Create `src/engine/<name>/`** with `mod.rs` for the `Engine` implementation and one file per contract. Start from the closest engine, and check every value you keep.
5. **Add the engine**: the enum variant, the registry entry, `info`, `rules`, then `connect`, then `data` or `commands`. List in `EngineInfo` only the connection options the driver applies.
6. **Add optional contracts one at a time**, each with a live test. Leave a feature out until it has one.
7. **Verify** with [references/verification.md](references/verification.md).
8. **Update the documents**: the support tables in `README.md` and `README.zh-CN.md`. `CHANGELOG.md` is generated from commit messages, so say there that older builds cannot read connections of the new kind.

## Changing a contract

1. If shared code needs to know something about an engine, look for a field or a method that already says it.
2. If there is none, add one and answer it for every engine in the same change. Use a default only when the answer refuses, hides, or merely advises.
3. Add it together with its first caller, and do not leave a forwarding function behind.
4. If generated SQL changes, say for which engines, and run their live tests.

## Reporting

State which features the new engine supports, which are hidden and why, what was tested against a real server and what was not. An engine that has never connected to a real server is not finished.
