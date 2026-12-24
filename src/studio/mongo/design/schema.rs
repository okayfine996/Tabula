//! Validation rules and stored views, with read-only samples of the draft.
use super::*;
use crate::i18n::tr;

pub(crate) const LEVELS: [&str; 3] = ["strict", "moderate", "off"];
pub(crate) const ACTIONS: [&str; 3] = ["error", "warn", "errorAndLog"];

fn validator(text: &str) -> Result<Document> {
    let rule = parse_object(text)?;
    if let Some(schema) = rule.get("$jsonSchema") {
        ensure!(
            schema.as_document().is_some(),
            tr("$jsonSchema 的值必须是对象")
        );
    }
    Ok(rule)
}

pub(crate) async fn validation_preview(
    db: &Source,
    name: &str,
    text: &str,
    cancel: &CancellationToken,
) -> Result<Sample> {
    let rule = validator(text)?;
    ensure!(!rule.is_empty(), tr("空校验规则允许所有文档"));
    sample_pipeline(db, name, vec![doc! {"$match":{"$nor":[rule]}}], cancel).await
}

pub(crate) fn view_pipeline(text: &str) -> Result<Vec<Document>> {
    ensure!(text.len() <= MAX_DEFINITION, tr("视图定义超过 2 MiB"));
    let Bson::Array(array) = parse_value(text).context(tr("请输入聚合阶段数组"))? else {
        bail!(tr("请输入 JSON 数组，例如 []"))
    };
    ensure!(array.len() < 1000, tr("最多支持 999 个阶段"));
    let stages = array
        .into_iter()
        .map(|value| match value {
            Bson::Document(stage) => Ok(stage),
            _ => bail!(tr("每个聚合阶段都需要一个对象")),
        })
        .collect::<Result<Vec<_>>>()?;
    check_pipeline(&stages)?;
    Ok(stages)
}

pub(crate) fn pipeline_json(stages: Vec<Document>) -> Result<String> {
    check_pipeline(&stages)?;
    value_json(Bson::Array(
        stages.into_iter().map(Bson::Document).collect(),
    ))
}

impl Catalog {
    pub fn validator(&self, text: &str, level: &str, action: &str) -> Result<Change> {
        ensure!(!self.view, tr("视图不能设置文档校验规则"));
        ensure!(
            LEVELS.contains(&level) && ACTIONS.contains(&action),
            tr("校验级别或处理方式无效")
        );
        let rule = validator(text)?;
        let warning = if rule.is_empty() || level == "off" {
            Some(tr("此更改将移除或停用文档校验。"))
        } else if action == "warn" {
            Some(tr("warn 允许写入不符合规则的文档，并由服务器记录警告。"))
        } else {
            Some(tr("不符合规则的新增或修改可能被拒绝，请先检查现有文档。"))
        };
        self.change(tr("更新校验规则"),doc!{
            "collMod":&self.name, "validator":rule, "validationLevel":level,"validationAction":action
        },Effect::Validator,warning)
    }

    pub fn create_or_edit_view(&self, name: &str, source: &str, pipeline: &str) -> Result<Change> {
        collection(name)?;
        collection(source)?;
        ensure!(
            name.len() <= 255 && name.chars().all(|c| !c.is_control()),
            tr("视图名称无效")
        );
        ensure!(name != source, tr("视图不能引用自身"));
        let stages = view_pipeline(pipeline)?;
        let (title, mut cmd) = if self.view {
            ensure!(self.name == name, tr("不能通过编辑视图修改名称"));
            (tr("修改视图"), doc! {"collMod":name})
        } else {
            ensure!(self.name == source, tr("请先选择来源集合"));
            (tr("创建视图"), doc! {"create":name})
        };
        cmd.insert("viewOn", source);
        cmd.insert("pipeline", stages);
        self.change(title, cmd, Effect::View(name.to_owned()), None)
    }

    pub fn drop_view(&self) -> Result<Change> {
        ensure!(self.view, tr("只能移除已存在的视图"));
        self.change(
            tr("删除视图"),
            doc! {"drop":&self.name},
            Effect::DropView,
            Some(tr("只删除这个视图的定义，引用该视图的查询可能失效。")),
        )
    }
}
