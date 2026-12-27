use std::{collections::BTreeSet, fs::File, io::Read as _, mem::discriminant, path::Path};

use regex::Regex;

use super::*;
use crate::db::{PageQueryRequest, ddl::TableOptions, sql_splitter as splitter, string_literal};

#[test]
fn test_should_register_every_engine_once_with_distinct_schemes() {
    let mut names = BTreeSet::new();
    let mut schemes = BTreeSet::new();
    for kind in &ALL {
        let info = kind.info();
        assert!(names.insert(info.name), "{} is listed twice", info.name);
        for scheme in info.schemes {
            assert!(schemes.insert(scheme.name), "{} is ambiguous", scheme.name);
            assert_eq!(
                DatabaseKind::from_scheme(scheme.name).map(|(found, _)| found),
                Some(kind.clone())
            );
        }
        assert_eq!(info.port.is_some(), info.is_networked(), "{}", info.name);
    }
    assert!(DatabaseKind::from_scheme("http").is_none());
}

/// The splitter and the writer of literals have to agree, or a value could end its own string.
#[test]
fn test_should_keep_awkward_values_inside_their_statement_on_every_engine() -> Result<()> {
    for kind in ALL.iter().filter(|kind| kind.is_sql()) {
        let some = Some(kind);
        for value in [
            "'", "\\", "\\'", "''", "\\\\'", "end\\", "\"", "`", "]", "--", "/*", ";", "$$", "$t$",
            "q'[", "\n", "😀",
        ] {
            let name = kind.rules().quote(&format!("a{value}b").replace('\n', " "));
            let select = format!("SELECT {}, {name}", string_literal(kind, value));
            let script = format!("{select}; DELETE FROM t");
            let parts = splitter::split_sql_with_kind(&script, some);
            assert_eq!(parts, [select.as_str(), "DELETE FROM t"], "{kind:?}");
            assert!(!splitter::is_write_statement_with_kind(&select, some));
            assert!(splitter::is_write_statement_with_kind(&parts[1], some));
            assert!(splitter::is_unsafe_statement_with_kind(&parts[1], some));
        }
    }
    Ok(())
}

/// The designer shows these options, so what is entered must not get lost.
#[test]
fn test_should_write_exactly_the_table_options_an_engine_offers() {
    let every = [
        TableOption::Comment,
        TableOption::Engine(""),
        TableOption::Charset(""),
        TableOption::Collation(""),
    ];
    for kind in &ALL {
        let Some(design) = kind.engine().design() else {
            continue;
        };
        let rules = design.rules();
        for (offered, new) in [
            (rules.new_table_options, true),
            (rules.table_options, false),
        ] {
            for option in every {
                let mut options = TableOptions::default();
                let field = match option {
                    TableOption::Comment => &mut options.comment,
                    TableOption::Engine(_) => &mut options.engine,
                    TableOption::Charset(_) => &mut options.charset,
                    TableOption::Collation(_) => &mut options.collation,
                };
                *field = Some("marker".into());
                let clause = if new {
                    design.table_clause(&options)
                } else {
                    design.change_options("t", &options).unwrap_or_default()
                };
                let comment = options
                    .comment
                    .and_then(|text| design.comment("t", "t", None, Stored::No, &text))
                    .unwrap_or_default();
                let same = |other: &TableOption| discriminant(other) == discriminant(&option);
                assert_eq!(
                    format!("{clause}{comment}").contains("marker"),
                    offered.iter().any(same),
                    "{kind:?} {option:?}, new table: {new}"
                );
            }
        }
    }
}

/// An engine without SQL refuses everything that writes SQL, and tells reads from writes itself.
#[test]
fn test_should_refuse_sql_features_on_engines_without_sql() -> Result<()> {
    for kind in &ALL {
        let engine = kind.engine();
        assert_eq!(engine.commands().is_none(), kind.is_sql(), "{kind:?}");
        assert_eq!(kind.is_sql(), engine.data().is_some(), "{kind:?}");
        if !kind.is_sql() {
            assert!(kind.data().is_err() && kind.design().is_err(), "{kind:?}");
            assert!(engine.accounts().is_none(), "{kind:?}");
            let commands = engine.commands().context("commands")?;
            let browse = commands.parse(&commands.browse(&PageQueryRequest {
                table: "items".into(),
                schema: None,
                limit: 10,
                offset: 0,
                order_by: Vec::new(),
                where_clause: None,
            }))?;
            assert!(browse.iter().all(|statement| !statement.writes));
        }
    }
    Ok(())
}

/// Files outside `src/engine/` that may name one engine. Everything else asks the engine.
const NAMED: &[(&str, &str)] = &[
    ("config/ncx.rs", "maps the type codes of another product"),
    ("ui/style.rs", "icons and colors"),
    ("config/connection.rs", "a file path is a SQLite address"),
    ("ui.rs", "the engine that a new connection form starts with"),
    ("studio/debugger/", "debuggers of single engines"),
    ("ui/studio/debugger/", "debuggers of single engines"),
    ("ui/studio/object/mod.rs", "opens those debuggers"),
    ("studio/mongo/", "documents of MongoDB"),
    ("ui/studio/mongo/", "documents of MongoDB"),
    ("studio/redis/", "keys of Redis"),
    ("ui/studio/redis/", "keys of Redis"),
    ("db/demo.rs", "the demo is a SQLite database"),
    (
        "db/sql_splitter/sqlserver.rs",
        "the grammar of T-SQL batches",
    ),
    ("db/sql_tools/mod.rs", "colors of PL/pgSQL in the debugger"),
];

#[expect(
    clippy::disallowed_types,
    reason = "the test reads its own sources synchronously"
)]
fn engine_names(root: &Path, folder: &Path, found: &mut Vec<String>) -> Result<()> {
    let name = Regex::new(
        r"\b(?:DatabaseKind|Db|Kind)::(?:Sqlite|Postgres|Mysql|MariaDb|Clickhouse|Redis|SqlServer|Oracle|Snowflake|MongoDb|Odbc)\b",
    )?;
    let tests = Regex::new(r"\n#\[cfg\(test\)\]\n")?;
    for entry in folder.read_dir()? {
        let path = entry?.path();
        if path.is_dir() {
            engine_names(root, &path, found)?;
            continue;
        }
        let file = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        let is_test = file.ends_with("tests.rs") || file == "studio/checks.rs";
        if !file.ends_with(".rs") || is_test || file.starts_with("engine/") {
            continue;
        }
        let mut text = String::new();
        File::open(&path)?.read_to_string(&mut text)?;
        let code = tests.split(&text).next().unwrap_or(&text);
        if name.is_match(code) {
            found.push(file);
        }
    }
    Ok(())
}

#[test]
fn test_should_name_single_engines_only_in_listed_places() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    engine_names(&root, &root, &mut found)?;
    let unlisted = found
        .iter()
        .filter(|file| !NAMED.iter().any(|(place, _)| file.starts_with(place)))
        .collect::<Vec<_>>();
    assert!(
        unlisted.is_empty(),
        "{unlisted:?} select behavior by engine. Add a method to the engine instead, as \
         specs/database-engine-design.md describes."
    );
    Ok(())
}

#[test]
fn test_should_filter_rows_in_the_language_of_the_engine() {
    for kind in ALL {
        let expected = match kind.info().name {
            "MongoDB" => Some("JSON"),
            "Redis" => None,
            _ => Some("WHERE"),
        };
        assert_eq!(kind.row_filter(), expected, "{}", kind.info().name);
    }
}
