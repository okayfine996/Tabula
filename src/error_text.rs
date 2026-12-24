//! The text of an error, as the interface shows it.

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
        let cause = cause.to_string();
        let cause = cause.strip_prefix(DATABASE_PREFIX).unwrap_or(&cause);
        if cause.is_empty() || text.ends_with(cause) {
            continue;
        }
        if !text.is_empty() {
            text.push_str(": ");
        }
        text.push_str(cause);
    }
    text
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        fmt::{self, Display, Formatter},
        io,
    };

    use anyhow::Context as _;

    use super::error_text;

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
    fn test_should_keep_causes_that_add_information() {
        let error = anyhow::anyhow!("timed out").context("connect");
        assert_eq!(error_text(&error), "connect: timed out");
    }
}
