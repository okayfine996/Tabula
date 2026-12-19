//! Named value parameters. Reuse the SQL splitter so comment, identifier,
//! escape and dollar-quote handling stay in sync with the editor.
use std::ops::Range;

use anyhow::{Result, ensure};

use crate::{
    config::connection::DatabaseKind,
    db::{sql_splitter::named_parameters, value::DbValue},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    Text,
    Number,
    True,
    False,
    Null,
}

impl ValueType {
    pub const ALL: [Self; 5] = [
        Self::Text,
        Self::Number,
        Self::True,
        Self::False,
        Self::Null,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "文本",
            Self::Number => "数字",
            Self::True => "真",
            Self::False => "假",
            Self::Null => "NULL",
        }
    }
    pub fn editable(self) -> bool {
        matches!(self, Self::Text | Self::Number)
    }

    fn literal(self, kind: &DatabaseKind, raw: &str) -> Result<String> {
        Ok(match self {
            Self::Text => {
                ensure!(!raw.contains('\0'), "文本不能包含零字节");
                super::text_literal(kind, raw)
            }
            Self::Number => {
                let raw = raw.trim();
                ensure!(
                    raw.parse::<f64>().is_ok_and(f64::is_finite),
                    "请输入有效数字"
                );
                raw.to_owned()
            }
            Self::True | Self::False => {
                crate::import::sql_literal(&DbValue::Bool(self == Self::True), kind)
            }
            Self::Null => "NULL".into(),
        })
    }
}

pub struct Template {
    pub names: Vec<String>,
    sql: String,
    ranges: Vec<(Range<usize>, usize)>,
}
impl Template {
    pub fn parse(sql: &str, kind: &DatabaseKind) -> Option<Self> {
        if !super::relational(kind) {
            return None;
        }
        let locations = named_parameters(sql, kind);
        if locations.is_empty() {
            return None;
        }
        let mut names = Vec::new();
        let mut indexes = std::collections::HashMap::new();
        let mut ranges = Vec::with_capacity(locations.len());
        for range in locations {
            let name = &sql[range.start + 1..range.end];
            let index = *indexes.entry(name).or_insert_with(|| {
                let i = names.len();
                names.push(name.to_owned());
                i
            });
            ranges.push((range, index));
        }
        Some(Self {
            names,
            sql: sql.into(),
            ranges,
        })
    }
    pub fn render(&self, kind: &DatabaseKind, values: &[(ValueType, String)]) -> Result<String> {
        ensure!(values.len() == self.names.len(), "请填写全部参数");
        let literals = values
            .iter()
            .zip(&self.names)
            .map(|((ty, raw), name)| {
                ty.literal(kind, raw)
                    .map_err(|e| anyhow::anyhow!(":{name} · {e}"))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut text = String::with_capacity(self.sql.len());
        let mut pos = 0;
        for (range, index) in &self.ranges {
            let literal = &literals[*index];
            ensure!(
                text.len().saturating_add(literal.len()) <= 16 * 1024 * 1024,
                "展开后的语句超过 16 MiB"
            );
            text.push_str(&self.sql[pos..range.start]);
            // Never join a sign to an operator, e.g. 2-:delta with -3.
            if text.ends_with(['-', '+', '/', '*']) {
                text.push(' ');
            }
            text.push_str(literal);
            pos = range.end;
        }
        text.push_str(&self.sql[pos..]);
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::sql_splitter::{format_sql_with_options, split_sql_with_kind};
    #[test]
    fn protected_sql_and_named_values_are_distinct() {
        let pg = DatabaseKind::Postgres;
        let sql = r#"SELECT :数量::INT, ':no', "a:no", E'abc\':no', $$:skip$$, $f$:ignored$f$, :数量, ARRAY[:array_id], $1, $2; -- :comment
        SELECT :q /* :x /* :y */ :z */"#;
        let t = Template::parse(sql, &pg).unwrap();
        assert_eq!(t.names, ["数量", "array_id", "q"]);
        assert_eq!(split_sql_with_kind(sql, Some(&pg)).len(), 2);
        let formatted = format_sql_with_options(
            "select :foo::int where x=:上限 and k=:foo",
            Some(&pg),
            false,
            2,
        );
        assert_eq!(
            Template::parse(&formatted, &pg).unwrap().names,
            ["foo", "上限"]
        );
        assert!(formatted.contains(":foo::"));
        for kind in [
            DatabaseKind::Postgres,
            DatabaseKind::Sqlite,
            DatabaseKind::Mysql,
            DatabaseKind::SqlServer,
        ] {
            assert!(Template::parse("SELECT 'a'':skip', 2 /* :skip */ -- :skip", &kind).is_none());
        }
        assert!(
            Template::parse(
                "SELECT [user:name], [a]]:x] FROM [t]",
                &DatabaseKind::SqlServer
            )
            .is_none()
        );
    }
    #[tokio::test]
    async fn parameters_preserve_data_and_do_not_introduce_statements() -> Result<()> {
        let db = crate::studio::demo().await?;
        let t = Template::parse("SELECT :x,2-:num,:x,:nil,:bool", &db.kind).unwrap();
        let sample = "'; DROP TABLE orders; --";
        let mut values = vec![
            (ValueType::Text, sample.into()),
            (ValueType::Number, "-3".into()),
            (ValueType::Null, String::new()),
            (ValueType::True, String::new()),
        ];
        let sql = t.render(&db.kind, &values)?;
        assert_eq!(split_sql_with_kind(&sql, Some(&db.kind)).len(), 1);
        let rows = db.rows(&sql).await?;
        assert_eq!(
            rows.rows[0],
            vec![
                DbValue::Text(sample.into()),
                DbValue::Int(5),
                DbValue::Text(sample.into()),
                DbValue::Null,
                DbValue::Int(1)
            ]
        );
        values[1].1 = "3;--".into();
        assert!(t.render(&db.kind, &values).is_err());
        Ok(())
    }
}
