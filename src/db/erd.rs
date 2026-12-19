use std::collections::BTreeSet;

use super::schema::TableSchema;

#[derive(Debug, Clone)]
pub struct ErDiagram {
    pub tables: Vec<TableSchema>,
    pub relationships: Vec<ErRelationship>,
}

#[derive(Debug, Clone)]
pub struct ErRelationship {
    pub from_table: String,
    pub from_column: String,
    pub to_table: String,
    pub to_column: String,
}

pub fn from_table_schemas(mut tables: Vec<TableSchema>, namespace: &str) -> ErDiagram {
    tables.sort_by(|left, right| left.name.cmp(&right.name));
    let names = tables
        .iter()
        .map(|table| table.name.as_str())
        .collect::<BTreeSet<_>>();
    let mut relationships = tables
        .iter()
        .flat_map(|table| {
            table.foreign_keys.iter().filter_map(|foreign_key| {
                let same_namespace = foreign_key
                    .referenced_schema
                    .as_deref()
                    .is_none_or(|referenced| referenced == namespace);
                (same_namespace && names.contains(foreign_key.referenced_table.as_str())).then(
                    || ErRelationship {
                        from_table: table.name.clone(),
                        from_column: foreign_key.column.clone(),
                        to_table: foreign_key.referenced_table.clone(),
                        to_column: foreign_key.referenced_column.clone(),
                    },
                )
            })
        })
        .collect::<Vec<_>>();
    relationships.sort_by(|left, right| {
        (
            &left.from_table,
            &left.from_column,
            &left.to_table,
            &left.to_column,
        )
            .cmp(&(
                &right.from_table,
                &right.from_column,
                &right.to_table,
                &right.to_column,
            ))
    });
    ErDiagram {
        tables,
        relationships,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema::{ForeignKeySchema, TableColumn};

    fn table(name: &str, foreign_keys: Vec<ForeignKeySchema>) -> TableSchema {
        TableSchema {
            name: name.into(),
            columns: vec![TableColumn {
                name: "id".into(),
                data_type: "INTEGER".into(),
                nullable: false,
                default_value: None,
                primary_key: true,
                extra: String::new(),
                comment: None,
            }],
            indexes: Vec::new(),
            foreign_keys,
            ddl: String::new(),
        }
    }

    fn foreign_key(referenced_schema: Option<&str>) -> ForeignKeySchema {
        ForeignKeySchema {
            name: "orders_user_fk".into(),
            column: "user_id".into(),
            referenced_table: "users".into(),
            referenced_schema: referenced_schema.map(str::to_owned),
            referenced_column: "id".into(),
            on_update: "NO ACTION".into(),
            on_delete: "NO ACTION".into(),
        }
    }

    #[test]
    fn sorts_tables_and_keeps_same_namespace_foreign_keys() {
        let diagram = from_table_schemas(
            vec![
                table("orders", vec![foreign_key(Some("public"))]),
                table("users", Vec::new()),
            ],
            "public",
        );
        assert_eq!(diagram.tables[0].name, "orders");
        assert_eq!(diagram.tables[1].name, "users");
        assert_eq!(diagram.relationships.len(), 1);
        assert_eq!(diagram.relationships[0].to_table, "users");
    }

    #[test]
    fn does_not_misroute_external_foreign_key_to_same_named_local_table() {
        let diagram = from_table_schemas(
            vec![
                table("orders", vec![foreign_key(Some("auth"))]),
                table("users", Vec::new()),
            ],
            "public",
        );
        assert!(diagram.relationships.is_empty());
    }
}
