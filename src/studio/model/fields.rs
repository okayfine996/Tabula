//! One change applied to the fields that match a filter, across several entities.
use super::*;
use crate::i18n::tr;

const MAX_PATTERN: usize = 256;

/// Which fields a bulk change applies to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldFilter {
    /// Entity names. Empty means every entity.
    pub entities: Vec<String>,
    /// A field name, where `*` stands for any text. Empty means every field.
    pub name: String,
    /// A data type, compared without case or spaces. Empty means every type.
    pub data_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldChange {
    /// Adds a field to each entity that has no field of that name.
    Add(TableColumn),
    Type(String),
    Nullable(bool),
    /// `None` removes the default.
    Default(Option<String>),
    Comment(Option<String>),
    /// Replaces text inside the field name.
    Rename {
        find: String,
        replace: String,
    },
    Remove,
}

/// Matches `text` against `pattern`, where `*` stands for any text. Case is ignored.
fn like(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let mut parts = parts.collect::<Vec<_>>();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(at) = rest.find(part) else {
            return false;
        };
        rest = rest.get(at + part.len()..).unwrap_or_default();
    }
    rest.ends_with(last)
}

fn plain(data_type: &str) -> String {
    data_type
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

impl FieldFilter {
    fn entity(&self, entity: &Entity) -> bool {
        self.entities.is_empty() || self.entities.contains(&entity.table.name)
    }

    fn field(&self, column: &TableColumn) -> bool {
        (self.name.is_empty() || like(&self.name, &column.name))
            && (self.data_type.is_empty() || plain(&self.data_type) == plain(&column.data_type))
    }
}

impl Document {
    /// The matching fields as (entity, field) positions, in document order.
    pub fn matching_fields(&self, filter: &FieldFilter) -> Vec<(usize, usize)> {
        self.entities
            .iter()
            .enumerate()
            .filter(|(_, entity)| filter.entity(entity))
            .flat_map(|(index, entity)| {
                entity
                    .table
                    .columns
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| filter.field(column))
                    .map(move |(column, _)| (index, column))
            })
            .collect()
    }

    /// Applies `change` and returns the number of fields that changed. A failure changes nothing.
    ///
    /// # Errors
    /// Returns an error when a value is invalid, or when a field would clash with another one.
    pub fn change_fields(&mut self, filter: &FieldFilter, change: &FieldChange) -> Result<usize> {
        ensure!(
            filter.name.len() <= MAX_PATTERN && filter.data_type.len() <= MAX_PATTERN,
            tr("筛选条件过长")
        );
        let mut next = self.clone();
        let mut changed = 0;
        if let FieldChange::Add(column) = change {
            for index in 0..next.entities.len() {
                let Some(entity) = next.entities.get(index) else {
                    continue;
                };
                let exists = entity
                    .table
                    .columns
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case(&column.name));
                if filter.entity(entity) && !exists {
                    next.field(index, None, column.clone())?;
                    changed += 1;
                }
            }
        } else {
            // From the last field to the first, so that removing one does not move the others.
            for (index, position) in self.matching_fields(filter).into_iter().rev() {
                let Some(entity) = next.entities.get(index) else {
                    continue;
                };
                let Some(old) = entity.table.columns.get(position).cloned() else {
                    continue;
                };
                let table = entity.table.name.clone();
                if *change == FieldChange::Remove {
                    next.remove_field(index, position)?;
                    changed += 1;
                    continue;
                }
                let mut column = old.clone();
                match change {
                    FieldChange::Type(value) => column.data_type.clone_from(value),
                    FieldChange::Nullable(value) => column.nullable = *value && !old.primary_key,
                    FieldChange::Default(value) => column.default_value.clone_from(value),
                    FieldChange::Comment(value) => column.comment.clone_from(value),
                    FieldChange::Rename { find, replace } => {
                        ensure!(!find.is_empty(), tr("请填写要替换的文字"));
                        column.name = old.name.replace(find.as_str(), replace);
                    }
                    FieldChange::Add(_) | FieldChange::Remove => {}
                }
                if column != old {
                    next.field(index, Some(position), column)
                        .with_context(|| format!("{table}.{}", old.name))?;
                    changed += 1;
                }
            }
        }
        next.validate()?;
        *self = next;
        Ok(changed)
    }
}
