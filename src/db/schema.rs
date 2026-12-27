use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableColumn {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default_value: Option<String>,
    pub primary_key: bool,
    #[serde(default)]
    pub extra: String,
    #[serde(default)]
    pub comment: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSchema {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub index_type: String,
    /// Only a live catalog can attest that this is a plain ascending index
    /// without expressions, partial predicates, included fields or prefixes.
    #[serde(skip)]
    pub simple: bool,
    /// Whether a live catalog says that the index leaves out rows that do not match a condition.
    #[serde(skip)]
    pub partial: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeySchema {
    pub name: String,
    pub column: String,
    pub referenced_table: String,
    #[serde(default)]
    pub referenced_schema: Option<String>,
    pub referenced_column: String,
    pub on_update: String,
    pub on_delete: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<TableColumn>,
    #[serde(default)]
    pub indexes: Vec<IndexSchema>,
    #[serde(default)]
    pub foreign_keys: Vec<ForeignKeySchema>,
    pub ddl: String,
}
