//! Cross-filter a page before aggregation, counting each source row only once.
//! Each control's counts respect the other controls, even when its own selection
//! has no matches. Only the selected values are saved alongside the dashboard.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::filter::{Binding, column};
use crate::{
    db::value::DbValue,
    i18n::{list_separator, tf, tr},
    studio::{Sample, check_cancel},
};

pub(crate) const MAX_SLICERS: usize = 6;
pub(crate) const MAX_CHOICES: usize = 128;
pub(crate) const MAX_SELECTED: usize = 64;

/// None is a SQL NULL. Empty strings and display labels remain ordinary values.
pub(crate) type Choice = Option<String>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Slicer {
    pub(crate) field: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) selected: BTreeSet<Choice>,
    #[serde(skip)]
    pub(crate) choices: Option<BTreeMap<Choice, usize>>,
    #[serde(skip)]
    pub(crate) truncated: bool,
}

pub(crate) fn label(value: &Choice) -> String {
    match value.as_deref() {
        None => tr("（NULL）").to_owned(),
        Some("") => tr("（空文本）").to_owned(),
        Some(v)
            if v.trim() != v || matches!(v, "（NULL）" | "（空文本）") || v.starts_with('"') =>
        {
            format!("{v:?}")
        }
        Some(v) => v.to_owned(),
    }
}

fn validate_value(text: &str) -> Result<()> {
    ensure!(
        text.len() <= 1024 && !text.chars().any(char::is_control),
        tr("切片值不能包含控制字符或超过 1024 字节")
    );
    Ok(())
}

fn value(cell: &DbValue) -> Result<Choice> {
    Ok(match cell {
        DbValue::Null => None,
        DbValue::Bytes(_) => bail!(tr("切片器不支持二进制字段")),
        DbValue::Text(text) | DbValue::DateTime(text) | DbValue::Json(text) => {
            validate_value(text)?;
            Some(text.clone())
        }
        _ => Some(cell.display()),
    })
}

impl Slicer {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            (1..=512).contains(&self.field.len()) && !self.field.chars().any(char::is_control),
            tr("请选择有效的切片字段")
        );
        ensure!(
            self.selected.len() <= MAX_SELECTED,
            tf!(
                "每个切片器最多选 {MAX_SELECTED} 项",
                "At most {MAX_SELECTED} items per slicer"
            )
        );
        for text in self.selected.iter().flatten() {
            validate_value(text)?;
        }
        Ok(())
    }

    pub(super) fn summary(&self) -> Option<String> {
        if self.selected.is_empty() {
            return None;
        }
        let list = self
            .selected
            .iter()
            .map(label)
            .collect::<Vec<_>>()
            .join(list_separator());
        Some(tf!("{} 属于 {list}", "{} is one of {list}", self.field))
    }

    pub(super) fn reset(&mut self) {
        self.choices = Some(self.selected.iter().cloned().map(|v| (v, 0)).collect());
        self.truncated = false;
    }

    fn count(&mut self, key: Choice, matches: bool) -> Result<()> {
        let counts = self.choices.as_mut().context(tr("尚未加载切片选项"))?;
        if counts.len() >= MAX_CHOICES && !counts.contains_key(&key) {
            self.truncated = true;
        } else {
            let count = counts.entry(key).or_default();
            if matches {
                *count = count.saturating_add(1);
            }
        }
        Ok(())
    }
}

/// Build a mask for all graph limits on the same table. With one rejected
/// selection, only that control can gain a count. With two, none can.
pub(super) fn evaluate(
    slicers: &mut [Slicer],
    bindings: &[Binding],
    fields: &[String],
    sample: &Sample,
    cancel: &CancellationToken,
) -> Result<Option<Vec<bool>>> {
    let mut linked = Vec::new();
    for slicer in slicers {
        if let Some(col) = column(fields, &slicer.field)? {
            linked.push((col, slicer));
        }
    }
    let active = !bindings.is_empty() || linked.iter().any(|(_, s)| !s.selected.is_empty());
    if !active && linked.is_empty() {
        return Ok(None);
    }
    let mut mask = active.then(|| Vec::with_capacity(sample.len));
    let mut values = Vec::with_capacity(linked.len());
    'rows: for (i, row) in sample.rows().iter().enumerate() {
        if i.is_multiple_of(256) {
            check_cancel(cancel)?;
        }
        for binding in bindings {
            if !binding.matches(row)? {
                if let Some(mask) = &mut mask {
                    mask.push(false);
                }
                continue 'rows;
            }
        }
        let mut failed = None;
        let mut several = false;
        for (col, slicer) in &linked {
            let cell = row.get(*col).context(tr("样本缺少切片字段"))?;
            let key = value(cell)
                .with_context(|| tf!("无法对 {} 切片", "Cannot slice {}", slicer.field))?;
            if !slicer.selected.is_empty() && !slicer.selected.contains(&key) {
                several |= failed.replace(*col).is_some();
            }
            values.push(key);
        }
        if let Some(mask) = &mut mask {
            mask.push(failed.is_none());
        }
        for ((col, slicer), key) in linked.iter_mut().zip(values.drain(..)) {
            slicer.count(key, !several && failed.is_none_or(|ix| ix == *col))?;
        }
    }
    Ok(mask)
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;

    #[test]
    fn test_should_keep_null_and_escaped_values_distinct_and_bound_counts() -> Result<()> {
        let mut control = Slicer {
            field: "name".into(),
            ..Default::default()
        };
        let labels = [
            None,
            Some(""),
            Some("（NULL）"),
            Some("（空文本）"),
            Some(" "),
            Some("a,b"),
            Some("\"a\""),
        ]
        .map(|s| label(&s.map(str::to_owned)));
        assert_eq!(labels.iter().collect::<BTreeSet<_>>().len(), labels.len());
        control.selected.insert(None);
        control.reset();
        for i in 0..MAX_CHOICES {
            control.count(Some(i.to_string()), true)?;
        }
        control.count(None, true)?;
        assert!(control.truncated);
        assert_eq!(
            control.choices.as_ref().map(BTreeMap::len),
            Some(MAX_CHOICES)
        );
        assert_eq!(
            control.choices.as_ref().and_then(|c| c.get(&None)),
            Some(&1)
        );
        let json = serde_json::to_string(&control)?;
        assert_eq!(json, r#"{"field":"name","selected":[null]}"#);
        assert!(serde_json::from_str::<Slicer>(&json)?.choices.is_none());
        assert!(value(&DbValue::Text("x".repeat(1025))).is_err());
        assert!(value(&DbValue::Text("a\nb".into())).is_err());
        control
            .selected
            .extend((0..MAX_SELECTED).map(|i| Some(i.to_string())));
        assert!(control.validate().is_err());
        Ok(())
    }
}
