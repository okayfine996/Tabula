//! Command languages other than SQL, and the check that both kinds share before a script runs.
use anyhow::Result;

use crate::{
    config::connection::DatabaseKind,
    db::{
        PageQueryRequest,
        sql_splitter::{
            is_unsafe_statement_with_kind, is_write_statement_with_kind, split_sql_with_kind, words,
        },
    },
};

/// One command or statement of a script, and what it may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    pub text: String,
    pub writes: bool,
    /// Safe mode asks before it runs.
    pub needs_confirmation: bool,
    /// It can change what the object browser lists.
    pub changes_catalog: bool,
    /// It only reads data of the user, so a scheduled query may run it.
    pub reads_data: bool,
}

/// The commands with which the agent reads from an engine without SQL. The server does not refuse
/// writes there, so everything that is not on a list is refused.
pub trait ReadCommands: Send + Sync {
    /// Returns the one command in the script as the user sees it.
    ///
    /// # Errors
    ///
    /// If it is not on the list, or if it asks for too much.
    fn check(&self, script: &str) -> Result<String>;

    /// Tells a model which commands there are and how to write them.
    fn guide(&self) -> &'static str;
}

/// The commands of an engine without SQL.
pub trait CommandLanguage: Send + Sync {
    fn parse(&self, script: &str) -> Result<Vec<Statement>>;

    fn at_cursor(&self, script: &str, cursor: usize) -> Option<String>;

    /// Formats a script. The message tells the user what changed.
    ///
    /// # Errors
    ///
    /// If the script is invalid, or if the language has no other form.
    fn format(&self, script: &str) -> Result<(String, &'static str)>;

    /// The command that shows one page of a table, or one entry.
    fn browse(&self, request: &PageQueryRequest) -> String;

    /// The command that counts the rows of a table, or `None` if that takes more than one.
    fn count(&self, table: &str, filter: Option<&str>) -> Option<String>;

    /// The language of the filter above the rows of a table, or `None` if the rows can neither be
    /// filtered nor sorted.
    fn row_filter(&self) -> Option<&'static str>;

    /// What the agent may run. `None` keeps it from reading data.
    fn reading(&self) -> Option<&'static dyn ReadCommands> {
        None
    }

    /// Whether the script contains a secret, so that it must not be stored.
    fn has_credentials(&self, _script: &str) -> bool {
        false
    }
}

impl DatabaseKind {
    /// The command language, or `None` for SQL.
    pub fn commands(&self) -> Option<&'static dyn CommandLanguage> {
        self.engine().commands()
    }

    pub fn is_sql(&self) -> bool {
        self.commands().is_none()
    }

    /// The language of the filter above the rows of a table, or `None` if the rows can neither be
    /// filtered nor sorted.
    pub fn row_filter(&self) -> Option<&'static str> {
        self.commands()
            .map_or(Some("WHERE"), CommandLanguage::row_filter)
    }

    /// The statement that shows one page of a table, in the language of the database.
    pub fn page_statement(&self, request: &PageQueryRequest) -> String {
        match self.commands() {
            Some(commands) => commands.browse(request),
            None => self.rules().page(request),
        }
    }

    /// The statement that counts the rows of a table, in the language of the database.
    pub fn count_statement(&self, table: &str, filter: Option<&str>) -> Option<String> {
        match self.commands() {
            Some(commands) => commands.count(table, filter),
            None => Some(self.rules().count(table, filter)),
        }
    }

    /// Splits a script and classifies its parts.
    ///
    /// # Errors
    ///
    /// If the script is not valid in a command language. Invalid SQL is left to the server.
    pub fn parse_script(&self, script: &str) -> Result<Vec<Statement>> {
        if let Some(commands) = self.commands() {
            return commands.parse(script);
        }
        Ok(split_sql_with_kind(script, Some(self))
            .into_iter()
            .map(|text| {
                let writes = is_write_statement_with_kind(&text, Some(self));
                let needs_confirmation = is_unsafe_statement_with_kind(&text, Some(self));
                let changes_catalog = matches!(
                    words(&text).first().map(String::as_str),
                    Some("CREATE" | "ALTER" | "DROP" | "RENAME")
                );
                Statement {
                    writes,
                    needs_confirmation,
                    changes_catalog,
                    reads_data: !writes && !needs_confirmation,
                    text,
                }
            })
            .collect())
    }

    /// Whether the script contains a secret, so that it must not be stored.
    pub fn has_credentials(&self, script: &str) -> bool {
        self.commands()
            .is_some_and(|commands| commands.has_credentials(script))
    }
}
