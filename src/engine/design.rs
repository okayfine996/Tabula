//! How an engine creates and changes tables. The shared designer in `db::ddl` checks a draft and
//! decides the order of the statements, and the engine writes the parts that differ.
use anyhow::Result;

use crate::db::{
    ddl::{ColumnChange, FieldAction, TableDraft, TableOptions},
    schema::{TableColumn, TableSchema},
};

#[derive(Debug)]
pub struct DesignRules {
    /// What the designer can change in a stored column. `Type` includes the nullability, and
    /// `SetDefault` includes removing the default.
    pub changes: &'static [FieldAction],
    /// The clause of a column that numbers its rows, and its place.
    pub identity: Option<Identity>,
    /// The default has to come before `NOT NULL`.
    pub default_first: bool,
    /// The comment is part of the column definition.
    pub inline_comments: bool,
    /// What the designer can set for a new table and for one that exists.
    pub new_table_options: &'static [TableOption],
    pub table_options: &'static [TableOption],
    /// Expressions that are accepted as a default next to the standard ones.
    pub time_defaults: &'static [&'static str],
    pub add_column: &'static str,
    pub drop_foreign_key: &'static str,
    pub drop_check: &'static str,
    pub drop_index: DropIndex,
    /// `CREATE INDEX` names this schema before the index and none before the table.
    pub index_schema: Option<&'static str>,
    /// Whether the designer offers indexes, primary keys, foreign keys and unique columns.
    pub has_keys: bool,
    /// Whether a new column of an existing table can be a key.
    pub adds_keys: bool,
    pub foreign_key_actions: ForeignKeyActions,
    pub foreign_key_rules: ForeignKeyRules,
    /// `ALTER TABLE` changes the type of a column, and adds and drops foreign keys. Without it, a
    /// change copies the table.
    pub alters_columns: bool,
    /// Definitions from the catalog create the same objects in another database.
    pub reuses_ddl: bool,
    /// The index types that a comparison can create again, with the clause for each. An empty
    /// list leaves the engine to the comparison that works for all of them.
    pub index_methods: &'static [(&'static str, &'static str)],
    /// Standard defaults that the engine does not have.
    pub missing_defaults: &'static [&'static str],
    /// The type of a key that a model adds to a table without one.
    pub key_type: &'static str,
    /// The server creates an index for every foreign key and refuses to drop it.
    pub indexes_foreign_keys: bool,
    /// The statement that removes all rows, without the table name.
    pub clear_table: &'static str,
    /// Suggestions for the type of a column, the usual text type first.
    pub text_type: &'static str,
    pub types: &'static [&'static str],
}

/// An option of a table, with the example that the designer shows for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableOption {
    Comment,
    Engine(&'static str),
    Charset(&'static str),
    Collation(&'static str),
}

impl DesignRules {
    /// Whether a comment of a column is written, in its definition or on its own.
    pub fn comments_columns(&self) -> bool {
        self.inline_comments || self.table_options.contains(&TableOption::Comment)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    BeforeConstraints(&'static str),
    AfterConstraints(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropIndex {
    /// An index belongs to its table: `DROP INDEX i ON t`.
    OnTable,
    /// An index has a name of its own.
    ByName,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForeignKeyActions {
    All,
    /// `ON DELETE`, and only when it differs from the default.
    DeleteUnlessDefault,
    None,
}

/// The rules of a foreign key that differ between engines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForeignKeyRules {
    /// `RESTRICT` can be written.
    pub writes_restrict: bool,
    /// `RESTRICT` differs from `NO ACTION`.
    pub restrict_differs: bool,
    pub sets_default: bool,
}

impl ForeignKeyRules {
    pub const STANDARD: Self = Self {
        writes_restrict: true,
        restrict_differs: true,
        sets_default: true,
    };
}

/// Whether a comment is stored already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    Yes,
    No,
    Unknown,
}

/// One column of an existing table that a statement changes.
pub struct ColumnTarget<'a> {
    /// The table as it is written in a statement.
    pub table: &'a str,
    pub schema: &'a TableSchema,
    pub column: &'a TableColumn,
}

/// What a model wants of a column that exists.
pub struct Wanted<'a> {
    pub data_type: &'a str,
    pub nullable: bool,
    pub retype: bool,
    pub renull: bool,
    /// Writes the whole definition, starting with the name. It can add warnings.
    pub definition: &'a mut dyn FnMut() -> String,
}

/// How a column differs from the one it is compared with. The comment and other attributes can
/// differ as well.
#[derive(Clone, Copy, Debug)]
pub struct ColumnDifference {
    pub data_type: bool,
    pub nullable: bool,
    pub default: bool,
}

pub trait TableDesign: Send + Sync {
    fn rules(&self) -> &'static DesignRules;

    /// Writes one change as a complete statement.
    ///
    /// # Errors
    ///
    /// If the engine has no such statement, or if the definition of the column cannot be kept in
    /// full.
    fn change(&self, target: &ColumnTarget<'_>, change: &ColumnChange) -> Result<String>;

    /// Changes type and nullability in one statement, if two would not be the same.
    ///
    /// # Errors
    ///
    /// If the definition of the column cannot be kept in full.
    fn redefine(
        &self,
        _target: &ColumnTarget<'_>,
        _data_type: &str,
        _nullable: bool,
    ) -> Result<Option<String>> {
        Ok(None)
    }

    /// Writes a checked default into a definition.
    fn default_value(&self, value: &str) -> String {
        value.to_owned()
    }

    /// The default of a stored column in the form that [`Self::default_value`] accepts.
    fn plain_default(&self, value: &str) -> String {
        value.to_owned()
    }

    fn drop_column(&self, target: &ColumnTarget<'_>) -> Vec<String>;

    /// What follows the column list of `CREATE TABLE`, with a leading space.
    fn table_clause(&self, _options: &TableOptions) -> String {
        String::new()
    }

    /// What to know before leaving the options of a new table empty.
    fn options_note(&self) -> Option<&'static str> {
        None
    }

    /// Changes the options of a table. A comment that is a statement of its own is not included.
    fn change_options(&self, _table: &str, _options: &TableOptions) -> Option<String> {
        None
    }

    /// Sets the comment of a table or a column with a statement of its own. `table` is written as
    /// in a statement and `listed` as in the catalog.
    fn comment(
        &self,
        _table: &str,
        _listed: &str,
        _column: Option<&str>,
        _stored: Stored,
        _text: &str,
    ) -> Option<String> {
        None
    }

    /// Writes the whole draft for an engine that has to copy the table for some changes.
    fn rebuild(
        &self,
        _draft: &TableDraft,
        _table: &str,
        _schema: &TableSchema,
    ) -> Option<Result<String>> {
        None
    }

    /// Whether [`TableDesign::duplicate`] keeps the primary key, the indexes and the defaults.
    fn copies_keys(&self) -> bool {
        false
    }

    /// Copies a table, with its rows or without.
    fn duplicate(&self, source: &str, target: &str, with_data: bool) -> String {
        let filter = if with_data { "" } else { " WHERE 1 = 0" };
        format!("CREATE TABLE {target} AS SELECT * FROM {source}{filter};")
    }

    /// The clause that numbers the rows of a model column. An empty clause means that the type and
    /// the key are enough, and `None` that the engine cannot do it.
    fn model_identity(&self, _data_type: &str, _primary: bool) -> Option<&'static str> {
        None
    }

    /// The type of a column that is followed by `NOT NULL`, for an engine whose types can say that
    /// they accept NULL.
    fn required_type<'a>(&self, data_type: &'a str) -> &'a str {
        data_type
    }

    /// Makes a column match a model. `None` if only a copy of the table can do that.
    ///
    /// # Errors
    ///
    /// If the definition of the column cannot be kept in full.
    fn conform(&self, target: &ColumnTarget<'_>, wanted: &mut Wanted<'_>)
    -> Result<Option<String>>;

    /// The statements that copy the definition of `source` to the same column of `table`, for an
    /// engine with [`DesignRules::index_methods`].
    fn copy_column(
        &self,
        _table: &str,
        _source: &TableColumn,
        _differs: ColumnDifference,
    ) -> Vec<String> {
        Vec::new()
    }

    /// Rewrites a type the way the catalog reports it. `name`, `size` and `suffix` are the parts of
    /// the declaration in lower case, such as `timestamp`, `3` and `with time zone`.
    fn canonical_type(&self, _name: &mut String, _size: &mut String, _suffix: &str) {}

    /// Whether `declaration` is a complete type that only this engine has. It is copied into a
    /// statement as it is.
    fn is_native_type(&self, _declaration: &str) -> bool {
        false
    }
}
