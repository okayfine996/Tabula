//! Bounded, read-only samples for a pipeline prefix or a view definition.
use std::time::Duration;

use anyhow::bail;
use tokio::time::timeout;

use super::*;
use crate::i18n::tr;

const ROWS: usize = 20;
const SAMPLE_BYTES: usize = 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub struct Sample {
    pub count: usize,
    pub more: bool,
    pub json: String,
}

impl Query {
    /// Only enabled stages up to the selected stage, without the output
    /// cap used for an interactive query. A saved view must not inherit it.
    pub fn stages_through(&self, through: usize) -> Result<Vec<Document>> {
        ensure!(
            self.aggregate && self.stages.get(through).is_some_and(|s| s.enabled),
            tr("请选择已启用的管道阶段")
        );
        ensure!(through < 999, tr("聚合预览最多支持 999 个阶段"));
        self.stages
            .iter()
            .take(through + 1)
            .filter(|s| s.enabled)
            .map(Stage::bson)
            .collect()
    }

    pub fn enabled_pipeline(&self) -> Result<Vec<Document>> {
        let last = self
            .stages
            .iter()
            .rposition(|s| s.enabled)
            .context(tr("先添加或启用一个聚合阶段"))?;
        self.stages_through(last)
    }
}

/// MongoDB forbids output stages anywhere inside a view, including nested
/// lookups and facets. Apply the same rule before any read-only preview.
pub fn check_pipeline(stages: &[Document]) -> Result<()> {
    ensure!(stages.len() < 1000, tr("最多支持 999 个阶段"));
    for stage in stages {
        ensure!(
            stage.len() == 1 && stage.keys().next().is_some_and(|k| k.starts_with('$')),
            tr("聚合阶段必须是仅含一个操作符的对象")
        );
        check_stage(stage, 0)?;
    }
    Ok(())
}

fn check_stage(stage: &Document, depth: usize) -> Result<()> {
    ensure!(depth <= 64, tr("聚合管道嵌套过深"));
    for (operator, expr) in stage {
        ensure!(
            !matches!(operator.as_str(), "$out" | "$merge"),
            tr("预览或视图不允许 $out 和 $merge 写入阶段")
        );
        check_expression(expr, depth + 1)?;
    }
    Ok(())
}

fn check_expression(expr: &Bson, depth: usize) -> Result<()> {
    ensure!(depth <= 64, tr("聚合管道嵌套过深"));
    match expr {
        Bson::Array(items) => {
            for value in items {
                check_expression(value, depth + 1)?;
            }
        }
        Bson::Document(doc) => check_stage(doc, depth)?,
        _ => (),
    }
    Ok(())
}

pub async fn sample_pipeline(
    db: &Source,
    name: &str,
    mut stages: Vec<Document>,
    cancel: &CancellationToken,
) -> Result<Sample> {
    collection(name)?;
    check_pipeline(&stages)?;
    check_cancel(cancel)?;
    stages.push(doc! {"$limit":ROWS as i32 + 1});
    let collection = database(db)?.collection::<Document>(name);
    let run = async {
        let mut cursor = collection
            .aggregate(stages)
            .batch_size(8)
            .max_time(TIMEOUT)
            .await
            .context(tr("无法预览聚合管道"))?;
        let mut size = 0usize;
        let mut result = vec![];
        let mut more = false;
        while let Some(doc) = cursor.try_next().await? {
            check_cancel(cancel)?;
            size = size.saturating_add(bson::to_vec(&doc)?.len());
            if result.len() >= ROWS || size > SAMPLE_BYTES {
                ensure!(
                    !result.is_empty(),
                    tr("首条结果超过 1 MiB，请先用 $project 减少字段")
                );
                more = true;
                break;
            }
            result.push(Bson::Document(doc));
        }
        let count = result.len();
        let json = value_json(Bson::Array(result))?;
        ensure!(
            json.len() <= 4 * SAMPLE_BYTES,
            tr("预览展开后过大，请减少结果字段")
        );
        Ok(Sample { count, more, json })
    };
    tokio::select! {
        () = cancel.cancelled()=> bail!(tr("已取消聚合预览")),
        res = timeout(TIMEOUT,run)=> res.context(tr("聚合预览超过 20 秒，请缩小读取范围"))?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_prohibit_output_stages_including_nested_lookups() {
        assert!(check_pipeline(&[doc! {"$out":"tmp"}]).is_err());
        assert!(check_pipeline(&[doc! {"$lookup":{"pipeline":[{"$merge":"tmp"}]}}]).is_err());
        assert!(check_pipeline(&[doc! {"$match":{},"$limit":1}]).is_err());
        assert!(check_pipeline(&[doc! {"$sort":{"n":1}}]).is_ok());
    }
}
