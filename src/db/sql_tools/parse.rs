//! The one place that turns SQL into a tree.
//!
//! The parser limits how deep parentheses are nested, but not chains: `a + b + c` adds one level
//! for each operator. Reading or dropping a tree that is too deep exhausts the stack, which ends
//! the app, so such SQL is refused before it is parsed.
use sqlparser::{
    ast::Statement,
    dialect::Dialect,
    keywords::Keyword,
    parser::{Parser, ParserError},
    tokenizer::{Token, TokenWithSpan, Tokenizer},
};

/// The most operators in one chain.
pub const MAX_OPERATORS: usize = 1_000;

/// Parses statements. `depth` limits how deep parentheses are nested.
///
/// # Errors
/// Returns [`ParserError::RecursionLimitExceeded`] if the SQL is nested too deeply, or the error of
/// the parser.
pub fn parse(
    sql: &str,
    dialect: &dyn Dialect,
    depth: usize,
) -> Result<Vec<Statement>, ParserError> {
    let tokens = Tokenizer::new(dialect, sql).tokenize_with_location()?;
    if is_too_deep(&tokens, depth) {
        return Err(ParserError::RecursionLimitExceeded);
    }
    Parser::new(dialect)
        .with_recursion_limit(depth)
        .with_tokens_with_locations(tokens)
        .parse_statements()
}

/// The operators since the last comma, and all set operators, inside of one pair of parentheses.
#[derive(Clone, Copy, Debug, Default)]
struct Level {
    chain: usize,
    sets: usize,
}

fn is_too_deep(tokens: &[TokenWithSpan], depth: usize) -> bool {
    let mut outer = Vec::new();
    // The operators of all outer levels.
    let mut above = 0;
    let mut level = Level::default();
    for item in tokens {
        match &item.token {
            Token::SemiColon => {
                outer.clear();
                above = 0;
                level = Level::default();
            }
            // `a + b, c + d` are two chains, but `select a, b union select c, d` is one.
            Token::Comma => level.chain = 0,
            Token::LParen | Token::LBracket | Token::LBrace => {
                // `a[1][2]` is a chain, too.
                level.chain += usize::from(item.token != Token::LParen);
                above += level.chain + level.sets;
                outer.push(level);
                level = Level::default();
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                level = outer.pop().unwrap_or_default();
                above = above.saturating_sub(level.chain + level.sets);
            }
            Token::Word(word) if word.quote_style.is_none() && is_set_operator(word.keyword) => {
                level.sets += 1;
            }
            token => level.chain += usize::from(links(token)),
        }
        if outer.len() > depth || above + level.chain + level.sets > MAX_OPERATORS {
            return true;
        }
    }
    false
}

fn is_set_operator(keyword: Keyword) -> bool {
    matches!(
        keyword,
        Keyword::UNION | Keyword::EXCEPT | Keyword::MINUS | Keyword::INTERSECT
    )
}

/// Whether the parser can add a level for this token without counting it as nested.
fn links(token: &Token) -> bool {
    match token {
        Token::Word(word) => {
            word.quote_style.is_none()
                && matches!(
                    word.keyword,
                    Keyword::AND
                        | Keyword::OR
                        | Keyword::XOR
                        | Keyword::NOT
                        | Keyword::IS
                        | Keyword::IN
                        | Keyword::LIKE
                        | Keyword::ILIKE
                        | Keyword::SIMILAR
                        | Keyword::REGEXP
                        | Keyword::RLIKE
                        | Keyword::BETWEEN
                        | Keyword::COLLATE
                        | Keyword::AT
                        | Keyword::DIV
                        | Keyword::MOD
                        | Keyword::OPERATOR
                )
        }
        Token::Whitespace(_)
        | Token::Number(..)
        | Token::SingleQuotedString(_)
        | Token::DoubleQuotedString(_)
        | Token::Placeholder(_)
        | Token::Comma
        | Token::Period
        | Token::LParen
        | Token::RParen
        | Token::SemiColon
        | Token::EOF => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use sqlparser::dialect::GenericDialect;

    use super::*;
    use crate::{
        config::connection::DatabaseKind as Db,
        db::sql_tools::{insight, refactor::Query},
        sql_completion::extract_ctes,
        studio::{builder, model::Document},
    };

    /// Runs with the stack of a worker thread. An overflow ends the process.
    fn on_a_small_stack(run: impl FnOnce() + Send + 'static) {
        let thread = thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(run);
        assert!(thread.is_ok_and(|thread| thread.join().is_ok()));
    }

    fn sum(count: usize) -> String {
        format!("a{}", "+a".repeat(count))
    }

    #[test]
    fn test_should_refuse_to_refactor_a_long_chain() {
        on_a_small_stack(|| {
            let sql = format!("select a from t where {}", sum(120_000));
            let error = Query::analyze(sql, &Db::Postgres).err();
            assert!(error.is_some_and(|error| format!("{error:#}").contains("嵌套过深")));
        });
    }

    #[test]
    fn test_should_check_a_long_chain_while_typing() {
        on_a_small_stack(|| {
            let sql = format!("select a from t where {}", sum(30_000));
            assert!(insight::warning(&sql, &Db::Postgres).is_none());
        });
    }

    #[test]
    fn test_should_complete_after_a_long_chain() {
        on_a_small_stack(|| {
            let sql = format!("with q as (select {} as b) select b from q", sum(120_000));
            assert!(extract_ctes(&sql).is_empty());
        });
    }

    #[test]
    fn test_should_refuse_to_build_from_a_long_chain() {
        on_a_small_stack(|| {
            let sql = format!("select a from t where {}", sum(120_000));
            assert!(builder::Query::from_sql(&sql, &Db::Postgres, &[]).is_err());
        });
    }

    #[test]
    fn test_should_skip_a_long_chain_in_a_model() {
        on_a_small_stack(|| {
            let sql = format!(
                "create table s (b int); create table t (a int, check ({} > 0));",
                sum(120_000)
            );
            let model = Document::parse_sql("m".into(), Db::Postgres, &sql);
            assert!(
                model.is_ok_and(|model| (model.entities.len(), model.warnings.len()) == (1, 1))
            );
        });
    }

    #[test]
    fn test_should_parse_long_lists_and_refuse_every_kind_of_chain() {
        on_a_small_stack(|| {
            let read = |sql: &str| parse(sql, &GenericDialect {}, 64).map(|parsed| parsed.len());
            let many = |text: &str| text.repeat(MAX_OPERATORS + 1);
            // A dump has many operators that are not nested.
            let rows = format!("insert into t values {}(-1)", many("(-1, 1 + 2), "));
            assert_eq!(read(&rows), Ok(1));
            assert_eq!(read(&many("select 1 + 1; ")), Ok(MAX_OPERATORS + 1));
            for sql in [
                format!("select a{}", many(" + a")),
                format!("select a{}", many(" and a")),
                format!("select a{}", many("::int")),
                format!("select a{}", many("[1, 2]")),
                format!("select a{}", many(" + f(b, c)")),
                format!("select a{}", many(" + [b, c]")),
                format!("{}select a, b", many("select a, b union ")),
                format!("select {}1{}", many("("), many(")")),
            ] {
                assert_eq!(read(&sql), Err(ParserError::RecursionLimitExceeded));
            }
        });
    }
}
