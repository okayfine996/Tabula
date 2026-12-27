use gpui_kit::component::highlighter::{GrammarConfig, LanguageRegistry};

use crate::{config::connection::DatabaseKind, engine::ALL};

/// The grammar takes every text in double quotes for a string where a value can stand.
const QUOTED_NAMES: &str = "((literal) @field (#match? @field \"^\\\"\"))";

/// The grammar has a rule for numbers, but after the one for every literal, where it has no effect.
const NUMBERS: &str = r#"((literal) @number (#match? @number "^[-+]?([0-9]+[.]?[0-9]*|[.][0-9]+)([eE][-+]?[0-9]+)?$"))"#;

/// Statements and clauses that the grammar does not know, where all of the text is keywords,
/// apart from the name of a constraint.
const UNPARSED: &str = r#"((ERROR) @keyword (#match? @keyword "(?i)^(ROLLBACK\\s*;?|PRAGMA\\s[^;]*;?|COLLATE\\s+\\w+|CONSTRAINT\\s+\\S+\\s+FOREIGN)$"))
(ERROR (keyword_constraint) [(identifier) (literal)] @variable)
((ERROR) @keyword (#match? @keyword "(?i)^BEGIN\\s+\\w+$"))
(keyword_begin) @keyword"#;

/// Groups of keywords that the grammar names for themes with more colors than this one.
const KEYWORD_GROUPS: [&str; 2] = ["@conditional", "@storageclass"];

/// Words that no dialect allows as a plain name. The grammar reads them as names in a statement
/// that it cannot parse.
const RESERVED: &[&str] = &[
    "AND",
    "CASE",
    "CONSTRAINT",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "ELSE",
    "FOREIGN",
    "FROM",
    "GROUP",
    "HAVING",
    "INTO",
    "NOT",
    "OR",
    "ORDER",
    "PRIMARY",
    "REFERENCES",
    "ROLLBACK",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "THEN",
    "WHEN",
    "WHERE",
];

/// Register dialect aliases over the same SQL grammar. The extra captures
/// distinguish dialect-only keywords while retaining GPUI's incremental parser
/// and built-in string, comment, number, function, and identifier highlighting.
pub fn register_dialect_languages() {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        let registry = LanguageRegistry::singleton();
        let Some(sql) = registry.language("sql") else {
            return;
        };
        let Some(grammar) = sql.language.clone() else {
            return;
        };
        let engines = ALL.iter().map(|kind| kind.engine().editor());
        // MySQL and MariaDB share one language. Registering it twice changes nothing.
        for rules in engines.filter(|rules| rules.quoted_names || !rules.highlights.is_empty()) {
            let (name, words) = (rules.language, rules.highlights);
            let mut config = sql.clone();
            config.name = name.into();
            let mut captures = vec![NUMBERS.to_owned()];
            let words = words.iter().chain(RESERVED).copied().collect::<Vec<_>>();
            for word in &words {
                let node = format!("keyword_{}", word.to_ascii_lowercase());
                let node_id = grammar.id_for_node_kind(&node, true);
                if node_id != 0 && grammar.node_kind_for_id(node_id) == Some(node.as_str()) {
                    captures.push(format!("({node}) @keyword"));
                }
            }
            // A word that the grammar knows is still a name to it where it does not expect the
            // word.
            let words = format!("(#match? @keyword \"(?i)^({})$\")", words.join("|"));
            captures.push(format!("((identifier) @keyword {words})"));
            // The rule for the names of columns starts one node earlier, and so must this one.
            captures.push(format!("((field name: (identifier) @keyword) {words})"));
            captures.push(UNPARSED.to_owned());
            if rules.quoted_names {
                captures.push(QUOTED_NAMES.to_owned());
            }
            let mut shared = sql.highlights.to_string();
            for group in KEYWORD_GROUPS {
                shared = shared.replace(group, "@keyword");
            }
            // The first capture of a node decides its color.
            config.highlights = format!("{}\n{shared}", captures.join("\n")).into();
            registry.register(
                name,
                &GrammarConfig::new(
                    config.name,
                    grammar.clone(),
                    config.injection_languages,
                    &config.highlights,
                    &config.injections,
                    &config.locals,
                ),
            );
        }
    });
}

pub fn language_for(kind: &DatabaseKind) -> &'static str {
    kind.engine().editor().language
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::{
        Rope,
        highlighter::{HighlightTheme, SyntaxHighlighter},
    };

    #[test]
    fn test_should_color_names_in_double_quotes_unlike_texts() {
        super::register_dialect_languages();
        let sql = r#"SELECT 1 FROM t WHERE "id" = 'id'"#;
        let theme = HighlightTheme::default_light();
        let same_color = |language: &'static str| {
            let mut highlighter = SyntaxHighlighter::new(language);
            highlighter.update(None, &Rope::from_str(sql), None);
            let styles = highlighter.styles(&(0..sql.len()), theme.as_ref());
            let color = |at: usize| {
                let style = styles.iter().find(|(range, _)| range.contains(&at));
                style.and_then(|(_, style)| style.color)
            };
            let at = |text: &str| sql.find(text).expect("part of the query") + 1;
            assert!(color(at("'id'")).is_some(), "{language}");
            let number = sql.find('1');
            assert_ne!(number.and_then(color), color(at("'id'")), "{language}");
            color(at("\"id\"")) == color(at("'id'"))
        };
        for language in ["sql", "sql-postgres", "sql-sqlite"] {
            assert!(!same_color(language), "{language}");
        }
        assert!(same_color("sql-mysql"));
    }

    #[test]
    fn dialect_languages_register_once_and_resolve_to_sql_grammar() {
        super::register_dialect_languages();
        super::register_dialect_languages();

        let registry = gpui_kit::component::highlighter::LanguageRegistry::singleton();
        for language in ["sql-mysql", "sql-postgres", "sql-sqlite"] {
            assert!(registry.language(language).is_some(), "missing {language}");
        }
    }

    #[test]
    fn test_should_color_common_keywords_alike() {
        super::register_dialect_languages();
        let mut theme = HighlightTheme::default_light().as_ref().clone();
        // The app has a color for these names, and the default theme has none.
        theme.style.syntax.variable = theme.style.syntax.function;
        let keyword = theme.style.syntax.style("keyword").and_then(|s| s.color);
        let color = |sql: &str, word: &str| {
            let mut highlighter = SyntaxHighlighter::new("sql");
            highlighter.update(None, &Rope::from_str(sql), None);
            let at = sql.find(word).expect("part of the query");
            let styles = highlighter.styles(&(0..sql.len()), &theme);
            let style = styles.iter().find(|(range, _)| range.contains(&at));
            style.and_then(|(_, style)| style.color)
        };
        let case = "SELECT CASE WHEN a THEN 1 ELSE 2 END, CURRENT_DATE FROM t;";
        let table = "CREATE TABLE t (a INT, CONSTRAINT \"fk\" FOREIGN KEY (a) REFERENCES u (a));";
        for (sql, words) in [
            (case, &["CASE", "WHEN", "THEN", "ELSE", "CURRENT_DATE"][..]),
            (
                "WITH RECURSIVE x AS (SELECT 1) SELECT * FROM x;",
                &["RECURSIVE"],
            ),
            (table, &["CONSTRAINT", "FOREIGN", "KEY"]),
            ("UPDATE t SET a = 1;", &["SET"]),
            ("ROLLBACK;", &["ROLLBACK"]),
            ("BEGIN;", &["BEGIN"]),
            (
                "CREATE TRIGGER main.\"a\"\nAFTER INSERT ON \"b\"\nFOR EACH ROW\nBEGIN\n    \
                 DELETE FROM c;\nEND;",
                &["TRIGGER", "BEGIN", "END"],
            ),
            (
                "PRAGMA main.quick_check;",
                &["PRAGMA", "main", "quick_check"],
            ),
        ] {
            for word in words {
                assert_eq!(color(sql, word), keyword, "{word}");
            }
        }
        assert_ne!(color(table, "\"fk\""), keyword);
        assert_ne!(color("SELECT settings FROM t;", "settings"), keyword);
    }
}
