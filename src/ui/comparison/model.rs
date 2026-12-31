//! Row identity is a tuple of typed, borrowed cells. Joining display strings
//! would conflate NULL, "NULL", numeric text, binary data and separators.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    hash::{Hash, Hasher},
};

use anyhow::{Result, bail, ensure};

use crate::{
    db::{QueryResultSet, value::DbValue},
    i18n::tf,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Added,
    Deleted,
    Modified,
    Same,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Pair {
    pub before: Option<usize>,
    pub after: Option<usize>,
    pub change: Change,
}

#[derive(Debug)]
pub(super) struct Field {
    pub name: String,
    pub before: Option<usize>,
    pub after: Option<usize>,
}

#[derive(Debug)]
pub(in crate::ui) struct Data {
    pub before: QueryResultSet,
    pub after: QueryResultSet,
    pub(super) fields: Vec<Field>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Totals {
    pub added: usize,
    pub deleted: usize,
    pub modified: usize,
}

#[derive(Debug, Default)]
pub(super) struct Report {
    pub pairs: Vec<Pair>,
    pub changed: Vec<usize>,
    pub totals: Totals,
}

impl Report {
    fn push(&mut self, pair: Pair) {
        match pair.change {
            Change::Added => self.totals.added += 1,
            Change::Deleted => self.totals.deleted += 1,
            Change::Modified => self.totals.modified += 1,
            Change::Same => {}
        }
        if pair.change != Change::Same {
            self.changed.push(self.pairs.len());
        }
        self.pairs.push(pair);
    }
}

fn columns(set: &QueryResultSet) -> Result<BTreeMap<&str, usize>> {
    let mut columns = BTreeMap::new();
    for (i, c) in set.columns.iter().enumerate() {
        ensure!(
            !c.name.trim().is_empty() && columns.insert(c.name.as_str(), i).is_none(),
            tf!(
                "存在空列名或重复列名，请用 AS 指定不同的列名。",
                "Give unnamed or duplicate columns distinct aliases with AS."
            )
        );
    }
    Ok(columns)
}

#[derive(Debug)]
struct Key<'a> {
    row: &'a [DbValue],
    positions: &'a [usize],
}

impl<'a> Key<'a> {
    fn values(&self) -> impl Iterator<Item = &DbValue> {
        self.positions.iter().filter_map(|i| self.row.get(*i))
    }

    fn read(row: &'a [DbValue], positions: &'a [usize], width: usize) -> Result<Self> {
        ensure!(
            row.len() == width,
            tf!(
                "结果行与列数不一致。",
                "A row does not match the column count."
            )
        );
        let key = Self { row, positions };
        for value in key.values() {
            if matches!(value, DbValue::Null) {
                bail!(tf!(
                    "对齐列中有 NULL，请选择其他列。",
                    "Key contains NULL. Choose other columns."
                ));
            }
            if matches!(value, DbValue::Float(x) if !x.is_finite()) {
                bail!(tf!(
                    "对齐列中有非有限数值，请选择其他列。",
                    "Key contains a non-finite number. Choose other columns."
                ));
            }
        }
        Ok(key)
    }
}

impl PartialEq for Key<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.values().eq(other.values())
    }
}

// Key::read rejects NaN, so comparison is reflexive.
impl Eq for Key<'_> {}

impl Hash for Key<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for value in self.values() {
            std::mem::discriminant(value).hash(state);
            match value {
                DbValue::Null => {}
                DbValue::Bool(x) => x.hash(state),
                DbValue::Int(x) => x.hash(state),
                DbValue::Float(x) => if *x == 0.0 { 0u64 } else { x.to_bits() }.hash(state),
                DbValue::Text(x) | DbValue::Json(x) | DbValue::DateTime(x) => x.hash(state),
                DbValue::Bytes(x) => x.hash(state),
            }
        }
    }
}

impl Data {
    pub fn new(before: QueryResultSet, after: QueryResultSet) -> Result<Self> {
        let left = columns(&before)?;
        let right = columns(&after)?;
        let fields = before
            .columns
            .iter()
            .map(|c| &c.name)
            .chain(
                after
                    .columns
                    .iter()
                    .map(|c| &c.name)
                    .filter(|n| !left.contains_key(n.as_str())),
            )
            .map(|name| Field {
                name: name.clone(),
                before: left.get(name.as_str()).copied(),
                after: right.get(name.as_str()).copied(),
            })
            .collect::<Vec<_>>();
        ensure!(
            fields.iter().any(Field::common),
            tf!(
                "没有同名列可用于对齐。",
                "The results have no shared columns for alignment."
            )
        );
        Ok(Self {
            before,
            after,
            fields,
        })
    }

    pub(super) fn cells(&self, pair: Pair, field: &Field) -> (Option<&DbValue>, Option<&DbValue>) {
        let left = pair
            .before
            .and_then(|i| self.before.rows.get(i))
            .and_then(|row| field.before.and_then(|i| row.get(i)));
        let right = pair
            .after
            .and_then(|i| self.after.rows.get(i))
            .and_then(|row| field.after.and_then(|i| row.get(i)));
        (left, right)
    }

    pub(super) fn compare(&self, keys: &BTreeSet<String>) -> Result<Report> {
        let (before, after): (Vec<_>, Vec<_>) = self
            .fields
            .iter()
            .filter(|f| keys.contains(&f.name))
            .filter_map(|f| f.before.zip(f.after))
            .unzip();
        ensure!(
            !before.is_empty() && before.len() == keys.len(),
            tf!(
                "选择一个或多个同名列来唯一标识每行。",
                "Choose shared columns that uniquely identify each row."
            )
        );
        let mut index = HashMap::with_capacity(self.before.rows.len());
        for (i, row) in self.before.rows.iter().enumerate() {
            let key = Key::read(row, &before, self.before.columns.len())?;
            ensure!(
                index.insert(key, i).is_none(),
                tf!(
                    "固定结果的对齐值重复，请组合更多列。",
                    "Duplicate key in the pinned result. Add more columns."
                )
            );
        }
        let mut report = Report::default();
        let mut seen = HashSet::with_capacity(self.after.rows.len());
        let mut found = vec![false; self.before.rows.len()];
        for (i, row) in self.after.rows.iter().enumerate() {
            let key = Key::read(row, &after, self.after.columns.len())?;
            let existing = index.get(&key).copied();
            ensure!(
                seen.insert(key),
                tf!(
                    "当前结果的对齐值重复，请组合更多列。",
                    "Duplicate key in the current result. Add more columns."
                )
            );
            let mut pair = Pair {
                before: existing,
                after: Some(i),
                change: Change::Added,
            };
            if let Some(visited) = existing.and_then(|i| found.get_mut(i)) {
                *visited = true;
                pair.change = if self.fields.iter().any(|field| {
                    let (left, right) = self.cells(pair, field);
                    left != right
                }) {
                    Change::Modified
                } else {
                    Change::Same
                };
            }
            report.push(pair);
        }
        for (i, visited) in found.into_iter().enumerate() {
            if !visited {
                report.push(Pair {
                    before: Some(i),
                    after: None,
                    change: Change::Deleted,
                });
            }
        }
        Ok(report)
    }
}

impl Field {
    pub fn common(&self) -> bool {
        self.before.is_some() && self.after.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        Column,
        value::DbValue::{Bytes, Float, Int, Null, Text},
    };

    fn set(names: &[&str], rows: Vec<Vec<DbValue>>) -> QueryResultSet {
        QueryResultSet {
            columns: names.iter().map(|s| Column { name: (*s).into() }).collect(),
            rows: rows.into(),
            affected_rows: 0,
        }
    }

    #[test]
    fn test_should_align_reordered_columns_and_rows_by_composite_key() {
        let before = set(
            &["a", "b", "x"],
            vec![
                vec![Int(1), Text("北京".into()), Null],
                vec![Int(1), Text("深圳".into()), Int(12)],
                vec![Int(2), Text("香港".into()), Int(13)],
            ],
        );
        let after = set(
            &["x", "b", "a"],
            vec![
                vec![Int(30), Text("深圳".into()), Int(1)],
                vec![Null, Text("北京".into()), Int(1)],
                vec![Int(13), Text("武汉".into()), Int(2)],
            ],
        );
        let data = Data::new(before, after).unwrap();
        assert!(data.compare(&BTreeSet::from(["a".into()])).is_err());
        let report = data
            .compare(&BTreeSet::from(["a".into(), "b".into()]))
            .unwrap();
        assert_eq!(
            report.totals,
            Totals {
                added: 1,
                modified: 1,
                deleted: 1
            }
        );
        assert_eq!(report.changed, [0, 2, 3]);
        assert_eq!(report.pairs[0].before, Some(1));
        assert_eq!(report.pairs[1].change, Change::Same);
        assert_eq!(report.pairs[3].before, Some(2));
        assert_eq!(
            data.cells(report.pairs[0], &data.fields[2]),
            (Some(&Int(12)), Some(&Int(30)))
        );
    }

    #[test]
    fn test_should_distinguish_types_and_missing_columns_and_reject_invalid_keys() {
        let keys = BTreeSet::from(["id".into()]);
        let input =
            |values: Vec<DbValue>| set(&["id"], values.into_iter().map(|v| vec![v]).collect());
        let same = input(vec![
            Int(1),
            Text("1".into()),
            Text("NULL".into()),
            Bytes(vec![1]),
            Float(-0.),
        ]);
        let after = input(vec![
            Int(1),
            Text("1".into()),
            Text("NULL".into()),
            Bytes(vec![1]),
            Float(0.),
        ]);
        let report = Data::new(same.clone(), after)
            .unwrap()
            .compare(&keys)
            .unwrap();
        assert!(report.changed.is_empty());
        for invalid in [
            vec![Null],
            vec![Int(1), Int(1)],
            vec![Float(f64::NAN)],
            vec![Float(f64::INFINITY)],
        ] {
            assert!(
                Data::new(same.clone(), input(invalid))
                    .unwrap()
                    .compare(&keys)
                    .is_err()
            );
        }
        let after = set(&["id", "extra"], vec![vec![Int(1), Null]]);
        let data = Data::new(same.clone(), after).unwrap();
        assert_eq!(data.compare(&keys).unwrap().totals.modified, 1);
        assert!(data.compare(&BTreeSet::new()).is_err());
        assert!(data.compare(&BTreeSet::from(["extra".into()])).is_err());
        assert!(Data::new(same.clone(), set(&["id", "id"], vec![])).is_err());
        assert!(Data::new(same.clone(), set(&["other"], vec![])).is_err());
        assert_eq!(
            Data::new(input(vec![]), same)
                .unwrap()
                .compare(&keys)
                .unwrap()
                .totals
                .added,
            5
        );
    }
}
