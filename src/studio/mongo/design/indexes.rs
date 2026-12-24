//! Typed updates to a selected index. Never accept a wildcard target.
use super::*;
use crate::i18n::{tf, tr};

const TTL_WARNING: &str = "TTL 会在数据库后台自动删除过期文档。缩短时间可能立即使已有文档到期。";

#[derive(Debug, Clone)]
pub(crate) struct Index {
    pub name: String,
    pub spec: Document,
}

impl TryFrom<Document> for Index {
    type Error = anyhow::Error;
    fn try_from(spec: Document) -> Result<Self> {
        let name = spec.get_str("name").context(tr("缺少索引名称"))?.to_owned();
        spec.get_document("key").context(tr("缺少索引键"))?;
        Ok(Self { name, spec })
    }
}

impl Index {
    pub fn protected(&self) -> bool {
        matches!(self.name.as_str(), "_id_" | "*" | "")
            || self
                .spec
                .get_document("key")
                .is_ok_and(|keys| keys.len() == 1 && keys.contains_key("_id"))
    }
    pub fn hidden(&self) -> bool {
        self.spec.get_bool("hidden").unwrap_or_default()
    }
    pub fn ttl_capable(&self) -> bool {
        !self.protected() && self.spec.get_document("key").is_ok_and(can_expire)
    }
    pub fn summary(&self) -> String {
        let mut labels = vec![];
        for (prop, label) in [
            ("unique", tr("唯一")),
            ("sparse", tr("稀疏")),
            ("hidden", tr("隐藏")),
        ] {
            if self.spec.get_bool(prop).unwrap_or_default() {
                labels.push(label)
            }
        }
        if self.spec.contains_key("partialFilterExpression") {
            labels.push(tr("部分"))
        }
        if self.spec.contains_key("expireAfterSeconds") {
            labels.push("TTL")
        }
        if self.name == "_id_" {
            labels.push(tr("主键"))
        }
        if labels.is_empty() {
            labels.push(tr("普通"))
        }
        labels.join(" · ")
    }
}

fn can_expire(key: &Document) -> bool {
    key.len() == 1
        && !key.contains_key("_id")
        && key
            .values()
            .next()
            .is_some_and(|v| matches!(v, Bson::Int32(-1 | 1) | Bson::Int64(-1 | 1)))
}

#[derive(Debug)]
pub(crate) struct IndexDraft<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub unique: bool,
    pub sparse: bool,
    pub ttl: &'a str,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum IndexAction<'a> {
    Visibility,
    Expiration(&'a str),
    Drop,
}

impl Catalog {
    pub fn create_index(&self, draft: IndexDraft<'_>, advanced: &str) -> Result<Change> {
        ensure!(!self.view, tr("不能为视图创建索引"));
        ensure!(
            !self.indexes.iter().any(|i| i.name == draft.label),
            tr("已存在同名索引")
        );
        let mut command = parse_document(&index_command(
            &self.name,
            draft.key,
            draft.label,
            draft.unique,
            draft.sparse,
            draft.ttl,
        )?)?;
        let spec = command
            .get_array_mut("indexes")?
            .first_mut()
            .and_then(Bson::as_document_mut)
            .context(tr("索引格式无效"))?;
        let keys = spec.get_document("key")?;
        let ttl = spec.contains_key("expireAfterSeconds");
        ensure!(
            !ttl || can_expire(keys),
            tr("TTL 需要单个升序或降序字段，不能使用 _id")
        );
        if !advanced.trim().is_empty() {
            let opts = parse_object(advanced)?;
            for (key, value) in opts {
                match key.as_str() {
                    "partialFilterExpression" => {
                        ensure!(!draft.sparse, tr("部分索引不能同时指定稀疏"));
                        ensure!(
                            value.as_document().is_some(),
                            tr("部分索引筛选条件需要对象")
                        );
                    }
                    "hidden" => ensure!(value.as_bool().is_some(), tr("hidden 需要布尔值")),
                    "weights" | "collation" | "wildcardProjection" => {
                        ensure!(
                            value.as_document().is_some(),
                            tf!("{key} 需要对象", "{key} needs an object")
                        )
                    }
                    "default_language" | "language_override" => {
                        ensure!(
                            value.as_str().is_some(),
                            tf!("{key} 需要字符串", "{key} needs a string")
                        )
                    }
                    _ => bail!(tf!(
                        "不支持的高级索引选项 {key}",
                        "Unsupported advanced index option {key}"
                    )),
                }
                spec.insert(key, value);
            }
        }
        self.change(
            tr("新建索引"),
            command,
            Effect::Index,
            ttl.then(|| tr(TTL_WARNING)),
        )
    }

    pub fn alter_index(&self, name: &str, action: IndexAction<'_>) -> Result<Change> {
        ensure!(!self.view, tr("视图没有独立索引"));
        let index = self
            .indexes
            .iter()
            .find(|i| i.name == name)
            .context(tr("请选择一个索引"))?;
        ensure!(!index.protected(), tr("不能修改或移除此索引"));
        match action {
            IndexAction::Visibility => {
                let title = if index.hidden() {
                    tr("显示索引")
                } else {
                    tr("隐藏索引")
                };
                self.change(
                    title,
                    doc! {"collMod":&self.name,"index":{"name":name,"hidden":!index.hidden()}},
                    Effect::Index,
                    None,
                )
            }
            IndexAction::Expiration(text) => {
                ensure!(index.ttl_capable(), tr("仅单字段升降序索引支持 TTL"));
                let seconds = ttl_seconds(text)?;
                self.change(
                    tr("修改 TTL"),
                    doc! {"collMod":&self.name,"index":{"name":name,"expireAfterSeconds":seconds}},
                    Effect::Index,
                    Some(tr(TTL_WARNING)),
                )
            }
            IndexAction::Drop => self.change(
                tr("删除索引"),
                doc! {"dropIndexes":&self.name,"index":name},
                Effect::Index,
                Some(tr("删除后查询性能或唯一性约束可能变化，此操作无法撤销。")),
            ),
        }
    }
}
