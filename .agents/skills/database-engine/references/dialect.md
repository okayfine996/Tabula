# Dialect Rules

Read this before changing quoting, literals, paging, statement splitting, or read-only and safe mode.

## The lexer and the literal writer must agree

The splitter decides where a string ends. The literal writer decides how a string is escaped. If one treats a backslash as an escape and the other does not, a cell value can end its own string early and the rest of it runs as SQL.

Change both together, and test them together: write a literal, scan it with the same dialect, and confirm the result is one string token with the original value. Use at least these values:

```text
'        \        \'        ''        \\'        trailing\
"        `        ]         --        /*         ;
$$       $tag$    q'[       newline   NUL        😀
```

Engine facts that have caused mistakes. Confirm them for the version you support:

| Topic | Differences |
| --- | --- |
| Backslash in `'…'` | An escape in MySQL, MariaDB, ClickHouse and Snowflake. In PostgreSQL only inside `E'…'`. MySQL changes with `NO_BACKSLASH_ESCAPES`. ClickHouse also reads escapes inside quoted identifiers |
| `"…"` | An identifier in standard SQL. A string in MySQL unless `ANSI_QUOTES` is set |
| Alternative quoting | PostgreSQL `$tag$`, Snowflake `$$`, Oracle `q'[…]'` |
| Binary literals | PostgreSQL `decode(…, 'hex')`, SQL Server `0x…`, Oracle `HEXTORAW('…')`, MySQL and SQLite `X'…'` |
| Booleans | `1`/`0` in SQL Server and MySQL. Oracle has a SQL boolean only from 23ai |
| Empty string | Oracle stores it as `NULL`, which changes row matching in staged edits |
| Comments | `#` starts one in MySQL and is an operator in PostgreSQL. `/*! … */` executes in MySQL. Not every engine nests block comments |
| Batches | `GO` in SQL Server and `/` in Oracle are client commands, not SQL |

The splitter assumes default server settings. For a new engine, find the settings that change lexing, and either fix them when the session opens or read them.

## Identifiers

- Quote every identifier that comes from a catalog or from the user, and double the closing quote character inside it.
- Pass namespace and object separately. Do not split a name on `.`, because a quoted name may contain one.
- Case folding matters when you compare names: PostgreSQL folds unquoted names to lower case, Oracle and Snowflake to upper case.
- Never add a local `quote` function. Use `SqlRules::quote`, or `db::quote_identifier` when you hold a kind.

## Literals

- Use bound parameters when the driver offers them. Literals are for SQL the user reviews, and for engines without parameters on that path.
- A value that cannot be represented exactly is an error. Do not round, truncate or replace it.
- Keep decimals as text from the driver to the statement. They must not pass through `f64`.

## Paging

Paging without a total order can repeat or skip rows. Use the primary key when there is one, and follow `studio/transfer/stream.rs` for bulk reads. If the engine requires `ORDER BY` for its offset syntax, the dialect supplies it.

## Read-only and safe mode

`is_write_statement_with_kind` blocks writes on read-only connections. `is_unsafe_statement_with_kind` asks for confirmation in safe mode. Both work from keyword lists, so **an unknown command counts as harmless**.

For each engine:

1. List every statement that writes, changes permissions, stops sessions, loads code, or touches files. Include procedure calls, functions with side effects, and statements hidden inside `EXPLAIN ANALYZE` or a CTE.
2. Add a test for each, for both functions.
3. Open a read-only session on the server as well, when the engine has one. The keyword check is the first layer, not the only one.
4. Never remove a shared keyword to make one engine's statement pass.

An engine without SQL provides its own command check, as Redis and MongoDB do through `CommandLanguage`. It allows known reads and treats everything else as a write. A new one must do the same.
