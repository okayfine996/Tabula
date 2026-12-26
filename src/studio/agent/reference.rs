//! What the user points at in a question with `@`.
use super::tools;
use crate::{
    ai::{Part, PartSource},
    i18n::tr,
};

/// The most tables that one question can point at.
pub const MAX_TABLES: usize = 20;
/// The longest SQL that a question can point at, in characters.
pub const MAX_SQL: usize = 16_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reference {
    /// A table or a view, with its schema if that is not the one of the conversation. Its
    /// structure goes with the question.
    Table {
        schema: Option<String>,
        name: String,
    },
    /// A copy of SQL from the time when the user chose it.
    Sql { name: String, text: String },
}

impl Reference {
    pub(super) fn sql(&self) -> Option<Part> {
        let Self::Sql { name, text } = self else {
            return None;
        };
        let text = format!("{name}\n{text}");
        Some(Part::new(PartSource::Sql, text).after(tr("\n\n用户用 @ 引用的 SQL：\n")))
    }
}

/// The tables in groups that one step can read. Each has one schema and names every table once.
pub(super) fn tables(references: &[Reference]) -> Vec<(Option<String>, Vec<String>)> {
    let mut groups = Vec::<(Option<String>, Vec<String>)>::new();
    for reference in references {
        let Reference::Table { schema, name } = reference else {
            continue;
        };
        let mut same = groups.iter().filter(|(group, _)| group == schema);
        if same.any(|(_, names)| names.contains(name)) {
            continue;
        }
        let open = groups
            .iter_mut()
            .find(|(group, names)| group == schema && names.len() < tools::MAX_TABLES);
        match open {
            Some((_, names)) => names.push(name.clone()),
            None => groups.push((schema.clone(), vec![name.clone()])),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::{Reference, tables};

    #[test]
    fn test_should_read_the_tables_of_each_schema_together() {
        let table = |schema: Option<&str>, name: String| Reference::Table {
            schema: schema.map(str::to_owned),
            name,
        };
        let mut all = vec![table(Some("sales"), "t0".into())];
        all.extend((0..11).map(|n| table(None, format!("t{n}"))));
        all.push(table(Some("sales"), "t1".into()));
        all.push(table(None, "t0".into()));
        let sizes = tables(&all);
        let sizes = sizes
            .iter()
            .map(|(schema, names)| (schema.as_deref(), names.len()));
        assert_eq!(
            sizes.collect::<Vec<_>>(),
            [(Some("sales"), 2), (None, 10), (None, 1)]
        );
    }
}
