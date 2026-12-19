use gpui_kit::component::highlighter::{GrammarConfig, LanguageRegistry};

use crate::config::connection::DatabaseKind;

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
        for (name, words) in [
            ("sql-mysql", MYSQL_KEYWORDS),
            ("sql-postgres", POSTGRES_KEYWORDS),
            ("sql-sqlite", SQLITE_KEYWORDS),
        ] {
            let mut config = sql.clone();
            config.name = name.into();
            let mut captures = Vec::new();
            let mut identifiers = Vec::new();
            for word in words {
                let node = format!("keyword_{}", word.to_ascii_lowercase());
                let node_id = grammar.id_for_node_kind(&node, true);
                if node_id != 0 && grammar.node_kind_for_id(node_id) == Some(node.as_str()) {
                    captures.push(format!("({node}) @keyword"));
                } else {
                    identifiers.push(*word);
                }
            }
            if !identifiers.is_empty() {
                let alternatives = identifiers.join("|");
                captures.push(format!(
                    "((identifier) @keyword (#match? @keyword \"(?i)^({alternatives})$\"))"
                ));
            }
            config.highlights = format!("{}\n{}", captures.join("\n"), sql.highlights).into();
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
    match kind {
        DatabaseKind::MongoDb => "json",
        DatabaseKind::Mysql => "sql-mysql",
        DatabaseKind::Postgres => "sql-postgres",
        DatabaseKind::Sqlite => "sql-sqlite",
        _ => "sql",
    }
}

const MYSQL_KEYWORDS: &[&str] = &[
    "AUTO_INCREMENT",
    "ENGINE",
    "REPLACE",
    "SHOW",
    "STRAIGHT_JOIN",
    "UNSIGNED",
    "ZEROFILL",
];

const POSTGRES_KEYWORDS: &[&str] = &[
    "ILIKE",
    "JSONB",
    "LATERAL",
    "RETURNING",
    "SERIAL",
    "BIGSERIAL",
    "SIMILAR",
    "TABLESAMPLE",
    "UNNEST",
    "VACUUM",
];

const SQLITE_KEYWORDS: &[&str] = &["CONFLICT", "NOTHING", "WITHOUT"];

#[cfg(test)]
mod tests {
    #[test]
    fn dialect_languages_register_once_and_resolve_to_sql_grammar() {
        super::register_dialect_languages();
        super::register_dialect_languages();

        let registry = gpui_kit::component::highlighter::LanguageRegistry::singleton();
        for language in ["sql-mysql", "sql-postgres", "sql-sqlite"] {
            assert!(registry.language(language).is_some(), "missing {language}");
        }
    }
}
