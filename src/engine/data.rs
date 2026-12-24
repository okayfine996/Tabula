//! How rows are written to an engine, and which types its columns have.
use anyhow::Result;

use crate::db::{
    schema::{TableColumn, TableSchema},
    value::DbValue,
};

#[derive(Debug)]
pub struct DataRules {
    pub types: ColumnTypes,
    pub reads: ReadRules,
    /// Follows the column list of a table that Tabula creates for data. It starts with a space.
    pub table_suffix: &'static str,
    /// Column names that differ only in case are different columns.
    pub case_sensitive_names: bool,
    pub conflicts: Conflicts,
    pub identity: IdentityInsert,
    /// `VALUES` can list several rows.
    pub multiple_rows: bool,
    /// Tables can be read in key order and written in batches.
    pub streams: bool,
    /// Not-a-number and infinity are stored, and compared as text.
    pub stores_non_finite: bool,
    /// Text can contain a zero byte.
    pub text_holds_nul: bool,
    /// Lists the triggers of the database. A dump creates them after the rows.
    pub triggers: Option<&'static str>,
}

/// The types of columns that Tabula creates.
#[derive(Debug)]
pub struct ColumnTypes {
    /// For a column without any value to learn from.
    pub unknown: &'static str,
    pub text: &'static str,
    /// Text in a primary key.
    pub key_text: &'static str,
    /// Text with a length, up to this many characters. `{}` stands for the length.
    pub sized_text: Option<(&'static str, u16)>,
    pub integer: &'static str,
    /// The widest integer type of another engine.
    pub any_integer: &'static str,
    /// An exact number without a known size.
    pub number: Option<&'static str>,
    /// An exact number with these digits in total and behind the point.
    pub exact: fn(usize, usize) -> Option<String>,
    pub double: &'static str,
    /// A column that a file fills with `true` and `false`.
    pub flag: &'static str,
    pub boolean: &'static str,
    pub binary: &'static str,
    pub json: &'static str,
    pub datetime: &'static str,
    pub zoned_datetime: Option<&'static str>,
}

/// How a declared type limits its values. Type names are in lower case. A name that contains a
/// parenthesis or a space is compared with the start of the declaration.
#[derive(Debug)]
pub struct ReadRules {
    pub booleans: &'static [&'static str],
    pub binaries: &'static [&'static str],
    pub json: &'static [&'static str],
    /// Exact numbers.
    pub decimals: &'static [&'static str],
    /// Integers with their size in bits.
    pub integers: &'static [(&'static str, u32)],
    /// Integers that are never negative.
    pub unsigned: &'static [&'static str],
    /// `UNSIGNED` and `ZEROFILL` follow a type.
    pub unsigned_modifier: bool,
    /// Exact numbers are stored as floating point, which keeps 15 digits.
    pub inexact_decimals: bool,
    /// `DATE` has a time of day.
    pub date_has_time: bool,
    /// `TIMESTAMP` is a point in time.
    pub timestamp_is_zoned: bool,
    /// Times without seconds.
    pub whole_minutes: &'static [&'static str],
    /// A declared type limits the values of a column.
    pub enforces_types: bool,
    /// The digits after the second for a type without a precision. `None` means any number.
    pub fraction_digits: fn(&str) -> Option<usize>,
    /// Types that the server fills with a new value at every change.
    pub row_versions: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflicts {
    /// Words in place of `INSERT`.
    Verbs {
        ignore: &'static str,
        replace: &'static str,
    },
    /// `ON CONFLICT`
    Clause,
    /// [`TableData::merge`]
    Merge,
    Unsupported,
}

/// What it takes to insert a value into an identity column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityInsert {
    Accepted,
    /// This clause comes before `VALUES` if the column is `GENERATED ALWAYS`.
    Clause(&'static str),
    /// The session has to allow it for the table.
    Session,
    /// The column has to change for the time.
    ChangesColumn,
}

/// The parts of a statement that inserts one row unless its key exists.
#[derive(Debug)]
pub struct Merge<'a> {
    pub target: &'a str,
    /// Quoted.
    pub columns: &'a [String],
    pub values: &'a [String],
    /// Compares the keys of `target` and `source`.
    pub predicate: &'a str,
    /// `WHEN MATCHED …` with a leading space, or nothing.
    pub matched: &'a str,
}

pub trait TableData: Send + Sync {
    fn rules(&self) -> &'static DataRules;

    /// A value in an expression. It reads the same in every session.
    fn literal(&self, value: &DbValue) -> String;

    /// A value that is written to a column.
    fn stored_literal(&self, value: &DbValue) -> String {
        self.literal(value)
    }

    /// Compares a column with the value that was read from it, exactly. `data_type` is the
    /// declared type, and `value` is not null.
    fn matches(&self, column: &str, data_type: &str, value: &DbValue, literal: &str) -> String {
        let _ = (data_type, value);
        format!("{column} = {literal}")
    }

    /// Whether the server rejects a value for the column, apart from the types and attributes
    /// that every engine shares.
    fn refuses_value(&self, column: &TableColumn) -> bool {
        let _ = column;
        false
    }

    /// Whether the server fills a column that an `INSERT` leaves out, apart from the columns that
    /// [`crate::import::is_generated_column`] finds.
    fn assigns(&self, schema: &TableSchema, column: &TableColumn) -> bool {
        let _ = (schema, column);
        false
    }

    /// How many bytes a binary column holds. `data_type` is in lower case.
    fn max_bytes(&self, data_type: &str) -> Option<usize> {
        let _ = data_type;
        None
    }

    /// Whether a dump leaves the column out.
    fn is_computed(&self, column: &TableColumn) -> bool;

    /// Whether `value` is a date or a time of `data_type` in a form that only this engine has. The
    /// server still checks the range.
    fn reads_date_time(&self, data_type: &str, value: &str) -> bool {
        let _ = (data_type, value);
        false
    }

    /// Inserts a row that has only defaults.
    ///
    /// # Errors
    ///
    /// If the engine cannot do that.
    fn empty_row(&self, target: &str, schema: &TableSchema) -> Result<String> {
        let _ = schema;
        Ok(format!("INSERT INTO {target} DEFAULT VALUES"))
    }

    /// For [`Conflicts::Merge`].
    fn merge(&self, merge: &Merge<'_>) -> Option<String> {
        let _ = merge;
        None
    }

    /// Joins `INSERT` statements for one table, if [`DataRules::multiple_rows`] is not set.
    fn insert_all(&self, rows: &[String]) -> Option<String> {
        let _ = rows;
        None
    }

    /// Completes a statement whose literals need declarations.
    fn declared(&self, statement: String) -> String {
        statement
    }

    /// Undoes [`Self::declared`].
    fn undeclared(&self, statement: String) -> String {
        statement
    }

    /// Ends a statement in a script.
    fn terminated(&self, statement: &str) -> String {
        format!("{statement};\n")
    }

    /// The statements that let the identity columns of a table accept values, or stop that.
    fn identity_statements(&self, table: &str, schema: &TableSchema, accept: bool) -> Vec<String> {
        let _ = (table, schema, accept);
        Vec::new()
    }
}

impl ReadRules {
    /// Whether a declared type, in lower case, is one of `names`.
    pub fn is(data_type: &str, names: &[&str]) -> bool {
        let base = base_type(data_type);
        names.iter().any(|name| {
            if name.contains(['(', ' ']) {
                data_type.starts_with(name)
            } else {
                base == *name
            }
        })
    }

    /// The size of an integer type, and whether it is unsigned.
    pub fn integer(&self, data_type: &str) -> Option<(u32, bool)> {
        let base = base_type(data_type);
        let (_, bits) = self.integers.iter().find(|(name, _)| *name == base)?;
        let unsigned = self.unsigned.contains(&base) || self.has_unsigned(data_type);
        Some((*bits, unsigned))
    }

    pub fn has_unsigned(&self, data_type: &str) -> bool {
        self.unsigned_modifier && (data_type.contains("unsigned") || data_type.contains("zerofill"))
    }
}

/// The first number in the parentheses of a type.
pub fn declared_size(data_type: &str) -> Option<usize> {
    let (_, size) = data_type.split_once('(')?;
    size.split([')', ',']).next()?.trim().parse().ok()
}

pub fn base_type(data_type: &str) -> &str {
    data_type.split(['(', ' ']).next().unwrap_or_default()
}

/// The literals that most engines share. The arguments write a string and binary data.
pub fn literal(
    value: &DbValue,
    boolean: [&str; 2],
    text: impl Fn(&str) -> String,
    binary: impl Fn(&str) -> String,
) -> String {
    match value {
        DbValue::Null => "NULL".into(),
        DbValue::Bool(value) => boolean[usize::from(*value)].into(),
        DbValue::Int(value) => value.to_string(),
        DbValue::Float(value) if value.is_finite() => value.to_string(),
        DbValue::Float(_) => "NULL".into(),
        DbValue::Bytes(bytes) => binary(&crate::db::value::hex_bytes(bytes)),
        DbValue::Text(value) | DbValue::Json(value) | DbValue::DateTime(value) => text(value),
    }
}
