//! The text of an error, as the interface shows it.
use std::error::Error;

use mongodb::error::{Error as MongoError, ErrorKind};
use rusqlite::{Error as SqliteError, ffi::SQLITE_ERROR};
use sqlx::{mysql::MySqlDatabaseError, postgres::PgDatabaseError};

use crate::i18n::tf;

/// Added by `sqlx` in front of every message of the server.
const DATABASE_PREFIX: &str = "error returned from database: ";

/// Joins the error and its causes with `": "`.
///
/// Many error types print their source as part of their own message. The alternate format of
/// [`anyhow::Error`] then shows the same text twice, so a cause that the text already ends with is
/// left out.
pub fn error_text(error: &anyhow::Error) -> String {
    let mut text = String::new();
    for cause in error.chain() {
        let refusal = server_refusal(cause);
        // The next cause is the same message again, with the code of the error.
        let is_last = refusal.is_some();
        let cause = refusal.unwrap_or_else(|| cause_text(cause));
        if !cause.is_empty() && !text.ends_with(&cause) {
            if !text.is_empty() {
                text.push_str(": ");
            }
            text.push_str(&cause);
        }
        if is_last {
            break;
        }
    }
    text
}

/// What one error says itself, without its causes.
pub fn cause_text(cause: &(dyn Error + 'static)) -> String {
    server_refusal(cause).unwrap_or_else(|| {
        let text = cause
            .downcast_ref::<MongoError>()
            .map_or_else(|| cause.to_string(), mongo_text);
        text.strip_prefix(DATABASE_PREFIX)
            .map(str::to_owned)
            .unwrap_or(text)
    })
}

/// The whole message of a database whose causes add nothing to it.
fn server_refusal(cause: &(dyn Error + 'static)) -> Option<String> {
    if let Some(refused) = mysql_error(cause) {
        return Some(format!("{} ({})", refused.message(), refused.number()));
    }
    cause
        .downcast_ref()
        .and_then(sqlite_refusal)
        .map(str::to_owned)
}

/// The message about a statement that SQLite cannot run. The text of the error can repeat the
/// statement, and its cause only adds the code that all of these errors share.
fn sqlite_refusal(error: &SqliteError) -> Option<&str> {
    match error {
        SqliteError::SqlInputError { msg, .. } => Some(msg),
        SqliteError::SqliteFailure(code, Some(msg)) if code.extended_code == SQLITE_ERROR => {
            Some(msg)
        }
        _ => None,
    }
}

fn mysql_error<'a>(cause: &'a (dyn Error + 'static)) -> Option<&'a MySqlDatabaseError> {
    cause
        .downcast_ref::<sqlx::Error>()?
        .as_database_error()?
        .try_downcast_ref()
}

/// [`error_text`] with what PostgreSQL adds to it, each on a line of its own.
pub fn error_report(error: &anyhow::Error) -> String {
    let text = error_text(error);
    let database = error.chain().find_map(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()?
            .as_database_error()?
            .try_downcast_ref::<PgDatabaseError>()
    });
    let Some(database) = database else {
        return text;
    };
    let detail = database
        .detail()
        .map(|detail| tf!("\n详情：{detail}", "\nDetail: {detail}"));
    let hint = database
        .hint()
        .map(|hint| tf!("\n提示：{hint}", "\nHint: {hint}"));
    [Some(text), detail, hint].into_iter().flatten().collect()
}

/// What a MongoDB error says. Its own text goes on with the raw bytes of the server's reply.
fn mongo_text(error: &MongoError) -> String {
    match &*error.kind {
        ErrorKind::Command(refused) if !refused.code_name.is_empty() => {
            format!("{} ({})", refused.message, refused.code_name)
        }
        kind => kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        fmt::{self, Display, Formatter},
        io,
    };

    use anyhow::Context as _;
    use rusqlite::Connection;

    use super::{ErrorKind, MongoError, error_text};

    #[derive(Debug)]
    struct Database(io::Error);

    impl Display for Database {
        fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
            write!(f, "error returned from database: {}", self.0)
        }
    }

    impl Error for Database {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn test_should_show_a_repeated_cause_once() {
        let error = anyhow::Error::from(Database(io::Error::other("duplicate key")));
        assert_eq!(error_text(&error), "duplicate key");
        let error = Err::<(), _>(error).context("statement 2").unwrap_err();
        assert_eq!(error_text(&error), "statement 2: duplicate key");
    }

    #[test]
    fn test_should_not_repeat_the_statement_that_sqlite_refused() {
        let database = Connection::open_in_memory().unwrap();
        let refused = database.prepare("SELECT 1\nFROM missing").unwrap_err();
        assert_eq!(
            error_text(&anyhow::Error::from(refused)),
            "no such table: missing"
        );
        let refused = database.prepare("SELECT 1\nFROM (").unwrap_err();
        assert_eq!(
            error_text(&anyhow::Error::from(refused)),
            "incomplete input"
        );
        database.execute_batch("CREATE TABLE known(id)").unwrap();
        let refused = database.prepare("CREATE TABLE\nknown(id)").unwrap_err();
        assert_eq!(
            error_text(&anyhow::Error::from(refused)),
            "table known already exists"
        );
    }

    #[test]
    fn test_should_leave_out_the_raw_reply_of_mongodb() {
        let refused = serde_json::from_str(
            r#"{"code":166,"codeName":"CommandNotSupportedOnView","errmsg":"shop.big is a view"}"#,
        )
        .unwrap();
        let error = MongoError::from(ErrorKind::Command(refused));
        assert_eq!(
            error_text(&anyhow::Error::from(error)),
            "shop.big is a view (CommandNotSupportedOnView)"
        );
    }

    #[test]
    fn test_should_keep_causes_that_add_information() {
        let error = anyhow::anyhow!("timed out").context("connect");
        assert_eq!(error_text(&error), "connect: timed out");
    }
}
