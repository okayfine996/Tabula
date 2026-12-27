//! What a statement that writes would change, as far as its text tells.
//!
//! Nothing here decides whether a statement runs. That is up to the user, who sees the statement
//! and these facts. What the text does not tell stays unknown and counts as dangerous.
use std::ops::ControlFlow;

use anyhow::{Context, Result, ensure};
use sqlparser::ast::{
    BinaryOperator, Delete, Expr, FromTable, Insert, ObjectName, SetExpr, Statement, TableFactor,
    TableObject, TableWithJoins, Update, visit_expressions,
};

use crate::{
    config::connection::DatabaseKind,
    db::{
        reading::read_statement,
        sql_splitter::{is_unsafe_statement_with_kind, split_sql_with_kind, words_with_kind},
        sql_tools::parse::parse,
    },
    i18n::tr,
};

/// How deep parentheses can be nested.
const DEPTH: usize = 32;

/// First words of statements that never run: they change accounts, the session or the server, run
/// other text as SQL, or reach files.
const REFUSED: &[&str] = &[
    "ABORT",
    "ATTACH",
    "BACKUP",
    "BEGIN",
    "BINLOG",
    "CHANGE",
    "CHECKPOINT",
    "CLONE",
    "CLOSE",
    "COMMIT",
    "COPY",
    "DEALLOCATE",
    "DECLARE",
    "DELIMITER",
    "DENY",
    "DETACH",
    "DISCARD",
    "DO",
    "END",
    "EXECUTE",
    "EXPLAIN",
    "FETCH",
    "FLUSH",
    "GRANT",
    "HANDLER",
    "IMPORT",
    "INSTALL",
    "KILL",
    "LISTEN",
    "LOAD",
    "LOCK",
    "MOVE",
    "NOTIFY",
    "PRAGMA",
    "PREPARE",
    "PURGE",
    "REASSIGN",
    "RELEASE",
    "RESET",
    "RESTART",
    "RESTORE",
    "REVOKE",
    "ROLLBACK",
    "SAVEPOINT",
    "SECURITY",
    "SET",
    "SHUTDOWN",
    "START",
    "STOP",
    "UNINSTALL",
    "UNLISTEN",
    "UNLOCK",
    "USE",
    "XA",
];

/// Objects that belong to accounts, privileges or the server.
const REFUSED_OBJECTS: &[&str] = &[
    "DATABASE LINK",
    "DEFAULT",
    "EXTENSION",
    "FOREIGN DATA",
    "GROUP",
    "INSTANCE",
    "LANGUAGE",
    "LOGFILE",
    "LOGIN",
    "OWNED",
    "POLICY",
    "PROCEDURAL",
    "PUBLICATION",
    "RESOURCE",
    "ROLE",
    "SERVER",
    "SUBSCRIPTION",
    "SYSTEM",
    "TABLESPACE",
    "TRUSTED",
    "USER",
];

/// Parts of `ALTER` that change who may do what.
const REFUSED_PARTS: &[&[&str]] = &[&["OWNER", "TO"], &["ROW", "LEVEL", "SECURITY"]];

/// Statements that change rows, also where the parser does not understand them.
const DATA: &[&str] = &["DELETE", "INSERT", "MERGE", "REPLACE", "UPDATE", "WITH"];

/// Words between the verb and the kind of an object.
const MODIFIERS: &[&str] = &["OR", "REPLACE", "IF", "NOT", "EXISTS"];

/// How many rows a statement should change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Expected {
    Rows(u64),
    /// This query counts them.
    Count(String),
    Unknown,
}

/// One statement that writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub sql: String,
    /// It changes rows and not the structure, so the number of rows means something.
    pub data: bool,
    /// It changes the structure. A statement can be neither, such as one that empties a table.
    pub structure: bool,
    pub expected: Expected,
    /// Shows the rows that it changes.
    pub rows: Option<String>,
    /// Shows afterwards what has become of it.
    pub check: Option<String>,
    /// The user has to type the name of the object, because the damage can be large.
    pub risky: bool,
    /// The objects it changes, as the user reads them.
    pub objects: Vec<Object>,
    /// It can run in a transaction, if its tables can.
    pub transaction: bool,
}

/// The parts of a name, without quotes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Object(pub Vec<String>);

impl Object {
    pub fn name(&self) -> String {
        self.0.join(".")
    }
}

impl From<&ObjectName> for Object {
    fn from(name: &ObjectName) -> Self {
        let parts = name.0.iter().map(|part| match part.as_ident() {
            Some(ident) => ident.value.clone(),
            None => part.to_string(),
        });
        Self(parts.collect())
    }
}

impl Change {
    /// Reads the one statement in `sql`.
    ///
    /// # Errors
    /// Returns an error if there is not exactly one statement, if it only reads, or if it is one
    /// that the agent never runs.
    pub fn read(kind: &DatabaseKind, sql: &str) -> Result<Self> {
        let engine = kind.engine();
        let rules = engine.writes().context(tr("尚未验证这种数据库的写入"))?;
        let mut statements = split_sql_with_kind(sql, Some(kind));
        ensure!(statements.len() == 1, tr("一次只能运行一条语句"));
        let sql = statements.remove(0);
        let words = words_with_kind(&sql, kind);
        let first = words.first().map(String::as_str).unwrap_or_default();
        ensure!(!first.is_empty(), tr("一次只能运行一条语句"));
        ensure!(
            read_statement(kind, &sql).is_err(),
            tr("这条语句只读取数据，请使用 run_query")
        );
        let guard = &engine.rules().guard;
        ensure!(
            !is_refused(&words)
                // MySQL and MariaDB run these comments, which nobody expects to be read.
                && !["/*!", "/*M!"].iter().any(|comment| sql.contains(comment))
                && !sql.contains(turns_text)
                && !words
                    .iter()
                    .any(|word| guard.anywhere.contains(&word.as_str())),
            tr(
                "Agent 不能运行这类语句：账号、权限、服务器或会话设置、事务控制、文件读写，\
                 以及把文本当作 SQL 执行的语句"
            )
        );
        let mut change = match parse(&sql, engine.parser(), DEPTH).as_deref() {
            Ok([statement]) => described(statement),
            _ => Known::default(),
        };
        if engine.rules().lexical.backslash_strings && sql.contains('\\') {
            // The parser does not write such strings back as they were, so a query with the
            // condition could show other rows.
            if matches!(change.expected, Expected::Count(_)) {
                change.expected = Expected::Unknown;
            }
            (change.rows, change.check) = (None, None);
        }
        if guard.ddl_commits && !change.data {
            change.transaction = false;
        }
        Ok(Self {
            data: change.data || DATA.contains(&first),
            structure: matches!(first, "ALTER" | "CREATE" | "DROP" | "RENAME"),
            expected: change.expected,
            risky: change.risky || is_unsafe_statement_with_kind(&sql, Some(kind)),
            transaction: change.transaction && !rules.runs_alone(&words),
            rows: change.rows,
            check: change.check,
            objects: change.objects,
            sql,
        })
    }

    /// What the user has to type before a risky statement runs. `database` stands in for an
    /// object that the text does not tell.
    pub fn name_to_type(&self, database: &str) -> Option<String> {
        self.risky.then(|| {
            let names = self.objects.iter().map(Object::name).collect::<Vec<_>>();
            if names.is_empty() {
                database.to_owned()
            } else {
                names.join(", ")
            }
        })
    }
}

/// Characters that show a text in another order than it has. The user has to see what runs.
pub(super) fn turns_text(c: char) -> bool {
    matches!(
        c,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

fn is_refused(words: &[String]) -> bool {
    let Some((first, rest)) = words.split_first() else {
        return true;
    };
    if REFUSED.contains(&first.as_str())
        || words
            .iter()
            .any(|word| matches!(word.as_str(), "OUTFILE" | "DUMPFILE"))
        || first == "VACUUM" && rest.iter().any(|word| word == "INTO")
    {
        return true;
    }
    if !matches!(first.as_str(), "CREATE" | "ALTER" | "DROP" | "RENAME") {
        return false;
    }
    let mut object = rest
        .iter()
        .map(String::as_str)
        .skip_while(|word| MODIFIERS.contains(word));
    let (kind, next) = (
        object.next().unwrap_or_default(),
        object.next().unwrap_or_default(),
    );
    REFUSED_OBJECTS.iter().any(|refused| {
        refused
            .split_once(' ')
            .map_or(*refused == kind, |(a, b)| a == kind && b == next)
    }) || kind == "SCHEMA" && rest.iter().any(|word| word == "GRANT")
        || first == "ALTER"
            && (kind == "DATABASE"
                || REFUSED_PARTS.iter().any(|part| {
                    rest.windows(part.len())
                        .any(|found| found.iter().zip(*part).all(|(a, b)| a == b))
                }))
}

/// What the parsed statement tells. The default is a statement that nobody understands.
struct Known {
    data: bool,
    expected: Expected,
    rows: Option<String>,
    check: Option<String>,
    risky: bool,
    objects: Vec<Object>,
    transaction: bool,
}

impl Default for Known {
    fn default() -> Self {
        Self {
            data: false,
            expected: Expected::Unknown,
            rows: None,
            check: None,
            risky: true,
            objects: Vec::new(),
            transaction: true,
        }
    }
}

impl Known {
    /// A change of the structure. `table` still has columns afterwards.
    fn structure(objects: Vec<Object>, table: Option<&ObjectName>) -> Self {
        Self {
            risky: false,
            objects,
            check: table.map(|table| format!("SELECT * FROM {table} WHERE 1 = 0")),
            ..Self::default()
        }
    }
}

fn described(statement: &Statement) -> Known {
    match statement {
        Statement::Update(update) => updated(update),
        Statement::Delete(delete) => deleted(delete),
        Statement::Insert(insert) => inserted(insert),
        Statement::Truncate(truncate) => Known {
            objects: truncate
                .table_names
                .iter()
                .map(|table| Object::from(&table.name))
                .collect(),
            check: truncate
                .table_names
                .first()
                .map(|table| format!("SELECT COUNT(*) FROM {}", table.name)),
            ..Known::default()
        },
        Statement::Drop { names, .. } => Known {
            objects: names.iter().map(Object::from).collect(),
            ..Known::default()
        },
        Statement::AlterTable(alter) => {
            Known::structure(vec![Object::from(&alter.name)], Some(&alter.name))
        }
        Statement::CreateTable(table) => {
            Known::structure(vec![Object::from(&table.name)], Some(&table.name))
        }
        Statement::CreateView(view) => {
            Known::structure(vec![Object::from(&view.name)], Some(&view.name))
        }
        Statement::CreateIndex(index) => {
            Known::structure(vec![Object::from(&index.table_name)], None)
        }
        _ => Known::default(),
    }
}

/// The table of a statement about one plain table.
fn single(table: &TableWithJoins) -> Option<&ObjectName> {
    match &table.relation {
        TableFactor::Table {
            name, args: None, ..
        } if table.joins.is_empty() => Some(name),
        _ => None,
    }
}

/// All tables of a statement about several ones.
fn tables<'a>(tables: impl IntoIterator<Item = &'a TableWithJoins>) -> Vec<Object> {
    let factors = tables.into_iter().flat_map(|table| {
        std::iter::once(&table.relation).chain(table.joins.iter().map(|join| &join.relation))
    });
    factors
        .filter_map(|factor| match factor {
            TableFactor::Table { name, .. } => Some(Object::from(name)),
            _ => None,
        })
        .collect()
}

/// A change of the rows of `table` for which `condition` holds.
fn of_rows(table: &TableWithJoins, condition: Option<&Expr>) -> Known {
    let of = condition.map_or_else(
        || format!("FROM {table}"),
        |condition| format!("FROM {table} WHERE {condition}"),
    );
    let rows = format!("SELECT * {of}");
    Known {
        data: true,
        expected: Expected::Count(format!("SELECT COUNT(*) {of}")),
        check: Some(rows.clone()),
        rows: Some(rows),
        risky: !condition.is_some_and(narrows),
        objects: tables([table]),
        ..Known::default()
    }
}

fn updated(update: &Update) -> Known {
    let is_simple = single(&update.table).is_some()
        && update.from.is_none()
        && update.limit.is_none()
        && update.order_by.is_empty()
        && update.or.is_none();
    if is_simple {
        return of_rows(&update.table, update.selection.as_ref());
    }
    Known {
        data: true,
        risky: !update.selection.as_ref().is_some_and(narrows),
        objects: tables([&update.table]),
        ..Known::default()
    }
}

fn deleted(delete: &Delete) -> Known {
    let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
    if let [table] = from.as_slice()
        && single(table).is_some()
        && delete.tables.is_empty()
        && delete.using.is_none()
        && delete.limit.is_none()
        && delete.order_by.is_empty()
    {
        return of_rows(table, delete.selection.as_ref());
    }
    Known {
        data: true,
        risky: !delete.selection.as_ref().is_some_and(narrows),
        objects: tables(from),
        ..Known::default()
    }
}

fn inserted(insert: &Insert) -> Known {
    let TableObject::TableName(table) = &insert.table else {
        return Known::default();
    };
    // These skip, change or replace rows, and count them in their own way.
    let is_plain =
        insert.on.is_none() && !insert.ignore && !insert.replace_into && insert.or.is_none();
    let expected = match insert.source.as_deref() {
        _ if !is_plain => Expected::Unknown,
        None => Expected::Rows(1),
        Some(query) => match query.body.as_ref() {
            SetExpr::Values(values) => {
                u64::try_from(values.rows.len()).map_or(Expected::Unknown, Expected::Rows)
            }
            SetExpr::Select(_) => {
                Expected::Count(format!("SELECT COUNT(*) FROM ({query}) AS new_rows"))
            }
            _ => Expected::Unknown,
        },
    };
    Known {
        data: true,
        expected,
        check: Some(format!("SELECT COUNT(*) FROM {table}")),
        risky: false,
        objects: vec![Object::from(table)],
        ..Known::default()
    }
}

/// Whether a condition can leave rows out. `1 = 1` and `id = id` cannot.
fn narrows(condition: &Expr) -> bool {
    match condition {
        Expr::Nested(inner) => narrows(inner),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or,
            right,
        } => narrows(left) && narrows(right),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => narrows(left) || narrows(right),
        Expr::BinaryOp { left, right, .. } if left == right => false,
        condition => visit_expressions(condition, |part| match part {
            Expr::Identifier(_) | Expr::CompoundIdentifier(_) => ControlFlow::Break(()),
            _ => ControlFlow::Continue(()),
        })
        .is_break(),
    }
}

#[cfg(test)]
mod tests {
    use DatabaseKind::{Clickhouse, MariaDb, Mysql, Postgres, Sqlite};

    use super::*;

    const ENGINES: [DatabaseKind; 4] = [Postgres, Mysql, MariaDb, Sqlite];

    fn read(kind: &DatabaseKind, sql: &str) -> Change {
        Change::read(kind, sql).unwrap_or_else(|error| panic!("{kind:?}: {sql}: {error:#}"))
    }

    #[test]
    fn test_should_never_run_accounts_settings_or_hidden_statements() {
        for kind in ENGINES {
            for sql in [
                "",
                "-- nothing",
                "SELECT * FROM t",
                "DELETE FROM t WHERE id = 1; DELETE FROM t WHERE id = 2",
                "GRANT ALL ON t TO x",
                " /* fine */ revoke all on t from x",
                "CREATE USER x",
                "CREATE OR REPLACE ROLE x",
                "DROP USER IF EXISTS x",
                "ALTER ROLE x SUPERUSER",
                "ALTER DATABASE d SET log_statement = 'none'",
                "ALTER SYSTEM SET x = 1",
                "ALTER DEFAULT PRIVILEGES GRANT ALL ON TABLES TO x",
                "ALTER TABLE t OWNER TO x",
                "ALTER TABLE t DISABLE ROW LEVEL SECURITY",
                "CREATE POLICY p ON t USING (true)",
                "CREATE EXTENSION dblink",
                "SET GLOBAL x = 1",
                "COMMIT",
                "DO $$ BEGIN DROP TABLE t; END $$",
                "EXECUTE p",
                "COPY t FROM PROGRAM 'sh'",
                "LOAD DATA INFILE 'x' INTO TABLE t",
                "ATTACH 'x' AS y",
                "PRAGMA writable_schema = on",
                "VACUUM INTO 'x'",
                "FLUSH PRIVILEGES",
                "EXPLAIN ANALYZE DELETE FROM t",
                "SELECT 1 INTO OUTFILE '/tmp/x'",
            ] {
                assert!(Change::read(&kind, sql).is_err(), "{kind:?}: {sql}");
            }
        }
        let hidden = "DELETE FROM t WHERE id = 1 /*!50000 OR 1 = 1 */";
        assert!(Change::read(&Mysql, hidden).is_err());
        assert!(Change::read(&Clickhouse, "DELETE FROM t WHERE id = 1").is_err());
    }

    #[test]
    fn test_should_say_which_rows_change() {
        for kind in ENGINES {
            let change = read(
                &kind,
                "update orders set a = 1 where customer_id in (2, 3);",
            );
            let of = "FROM orders WHERE customer_id IN (2, 3)";
            assert_eq!(
                change.expected,
                Expected::Count(format!("SELECT COUNT(*) {of}"))
            );
            assert_eq!(
                change.rows.as_deref(),
                Some(format!("SELECT * {of}").as_str())
            );
            assert!(change.data && !change.risky && change.transaction);
            let rows = read(&kind, "INSERT INTO t (a) VALUES (1), (2)");
            assert_eq!(rows.expected, Expected::Rows(2));
            let copied = read(&kind, "INSERT INTO t SELECT a FROM s WHERE a > 1").expected;
            assert!(matches!(copied, Expected::Count(sql) if sql.contains("FROM s WHERE a > 1")));
        }
        for (kind, sql) in [
            (Postgres, "INSERT INTO t VALUES (1) ON CONFLICT DO NOTHING"),
            (Sqlite, "INSERT OR REPLACE INTO t VALUES (1)"),
            (Mysql, "INSERT IGNORE INTO t VALUES (1)"),
            (Mysql, "REPLACE INTO t VALUES (1)"),
            (Mysql, "DELETE FROM t WHERE a = 1 LIMIT 5"),
            (Postgres, "UPDATE t SET a = s.a FROM s WHERE s.id = t.id"),
            (Postgres, "DELETE FROM t USING s WHERE s.id = t.id"),
            (
                Mysql,
                "UPDATE t JOIN s ON s.id = t.id SET t.a = 1 WHERE s.a = 2",
            ),
        ] {
            let change = read(&kind, sql);
            assert_eq!(change.expected, Expected::Unknown, "{sql}");
            assert!(change.data, "{sql}");
        }
    }

    #[test]
    fn test_should_ask_for_the_name_before_large_damage() {
        for kind in ENGINES {
            for (sql, name) in [
                ("DROP TABLE orders", "orders"),
                ("DROP TABLE a, b", "a, b"),
                ("DELETE FROM orders", "orders"),
                ("UPDATE orders SET a = 1", "orders"),
                ("UPDATE orders SET a = 1 WHERE 1 = 1", "orders"),
                ("DELETE FROM orders WHERE id = id", "orders"),
                ("DELETE FROM orders WHERE id = 1 OR (2 > 1)", "orders"),
                ("ALTER TABLE orders DROP COLUMN a", "orders"),
                ("UNKNOWN COMMAND orders", "shop"),
                ("CALL cleanup()", "shop"),
            ] {
                let typed = read(&kind, sql).name_to_type("shop");
                assert_eq!(typed.as_deref(), Some(name), "{kind:?}: {sql}");
            }
            for sql in [
                "UPDATE orders SET a = 1 WHERE id = 1",
                "DELETE FROM orders WHERE id = 1 AND 1 = 1",
                "INSERT INTO orders VALUES (1)",
                "CREATE INDEX i ON orders (a)",
                "ALTER TABLE orders ADD COLUMN a INT",
            ] {
                assert_eq!(
                    read(&kind, sql).name_to_type("shop"),
                    None,
                    "{kind:?}: {sql}"
                );
            }
        }
        let truncate = read(&Postgres, "TRUNCATE archive.\"Old Orders\"");
        let name = truncate.name_to_type("shop");
        assert_eq!(name.as_deref(), Some("archive.Old Orders"));
        // A write inside of a query is not understood, so it is dangerous.
        let hidden = "WITH gone AS (DELETE FROM t RETURNING *) SELECT * FROM gone";
        assert!(read(&Postgres, hidden).risky);
    }

    #[test]
    fn test_should_know_what_cannot_be_rolled_back() {
        for (kind, sql, transaction) in [
            (Postgres, "CREATE INDEX i ON t (a)", true),
            (Postgres, "CREATE INDEX CONCURRENTLY i ON t (a)", false),
            (Postgres, "DROP TABLE t", true),
            (Postgres, "VACUUM t", false),
            (Postgres, "DROP DATABASE d", false),
            (Sqlite, "CREATE INDEX i ON t (a)", true),
            (Sqlite, "VACUUM", false),
            (Mysql, "CREATE INDEX i ON t (a)", false),
            (Mysql, "TRUNCATE TABLE t", false),
            (Mysql, "CALL p()", false),
            (Mysql, "DELETE FROM t WHERE a = 1", true),
        ] {
            assert_eq!(read(&kind, sql).transaction, transaction, "{kind:?}: {sql}");
        }
    }

    /// Such a statement still asks about its rows, because nobody has counted them.
    #[test]
    fn test_should_know_a_change_of_rows_without_understanding_it() {
        let merge = "MERGE INTO t USING s ON t.id = s.id WHEN MATCHED THEN DELETE";
        let change = read(&Postgres, merge);
        assert!(change.data && !change.structure && change.expected == Expected::Unknown);
        let index = read(&Postgres, "CREATE INDEX i ON t (a)");
        assert!(index.structure && !index.data);
        let empty = read(&Postgres, "TRUNCATE t");
        assert!(!empty.structure && !empty.data && empty.risky);
    }

    /// The count and the rows are for the same condition, or they are not shown.
    #[test]
    fn test_should_not_show_other_rows_for_escaped_text() {
        for kind in [Mysql, MariaDb] {
            for sql in [
                r"DELETE FROM t WHERE a = 'x\\'",
                r"DELETE FROM t WHERE a = 'it\'s' OR b = 1",
                r"DELETE FROM t WHERE a = '\n'",
            ] {
                let change = read(&kind, sql);
                assert_eq!(change.expected, Expected::Unknown, "{sql}");
                assert!(change.rows.is_none() && change.check.is_none(), "{sql}");
            }
        }
        let change = read(&Postgres, r"DELETE FROM t WHERE a ~ '\d'");
        assert!(change.rows.is_some_and(|rows| rows.contains(r"'\d'")));
    }

    #[test]
    fn test_should_notice_a_write_inside_of_an_insert() {
        for sql in [
            "INSERT INTO log WITH gone AS (DELETE FROM big RETURNING *) SELECT * FROM gone",
            "INSERT INTO log SELECT * FROM (WITH d AS (UPDATE big SET a = 1 RETURNING *) SELECT * \
             FROM d) AS x",
        ] {
            let change = read(&Postgres, sql);
            assert!(change.risky && change.data, "{sql}");
        }
        assert!(!read(&Postgres, "INSERT INTO log SELECT * FROM big").risky);
    }

    #[test]
    fn test_should_not_overlook_refused_words() {
        for (kind, sql) in [
            (Mysql, r"INSERT INTO t SELECT '\'' INTO OUTFILE '/tmp/x'"),
            (
                Postgres,
                r"UPDATE t SET a = E'\'', b = pg_terminate_backend(1) WHERE c = 'x'",
            ),
            (
                Postgres,
                "CREATE SCHEMA s CREATE TABLE t (a int) GRANT SELECT ON t TO PUBLIC",
            ),
            (Postgres, "DROP OWNED BY x"),
            (Postgres, "CREATE TRUSTED LANGUAGE plperl"),
            (Postgres, "DELETE FROM t WHERE a = '\u{202e}x'"),
        ] {
            assert!(Change::read(&kind, sql).is_err(), "{kind:?}: {sql}");
        }
    }
}
