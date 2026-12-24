use super::*;
use crate::i18n::{tf, tr};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Book {
    pub queries: Vec<Query>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Query {
    pub name: String,
    pub collection: String,
    pub aggregate: bool,
    pub any: bool,
    pub criteria: Vec<Criterion>,
    pub filter: String,
    pub fields: String,
    pub sort: String,
    pub skip: u64,
    pub limit: u32,
    pub stages: Vec<Stage>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Criterion {
    pub path: String,
    pub op: String,
    pub value: String,
    pub text: bool,
}
pub const OPERATORS: [(&str, &str); 13] = [
    ("$eq", "等于"),
    ("$ne", "不等于"),
    ("$gt", "大于"),
    ("$gte", "大于等于"),
    ("$lt", "小于"),
    ("$lte", "小于等于"),
    ("$in", "属于"),
    ("$nin", "不属于"),
    ("$regex", "正则匹配"),
    ("$exists", "字段存在"),
    ("$type", "类型"),
    ("$size", "数组长度"),
    ("$all", "包含全部"),
];
pub const STAGES: [(&str, &str, &str); 20] = [
    ("$match", "筛选", "{}"),
    ("$group", "分组", r#"{"_id": null, "count": {"$sum": 1}}"#),
    ("$sort", "排序", r#"{"_id": 1}"#),
    ("$project", "选择字段", r#"{"_id": 1}"#),
    ("$limit", "限制", "20"),
    ("$skip", "跳过", "10"),
    ("$count", "计数", r#""count""#),
    ("$unwind", "展开数组", r#""$items""#),
    (
        "$set",
        "计算字段",
        r#"{"total": {"$multiply":["$price","$quantity"]}}"#,
    ),
    ("$unset", "排除字段", r#""_id""#),
    (
        "$lookup",
        "关联集合",
        r#"{"from":"customers","localField":"customer_id","foreignField":"_id","as":"customer"}"#,
    ),
    ("$sortByCount", "分组计数", r#""$status""#),
    ("$sample", "随机抽样", r#"{"size":10}"#),
    ("$replaceRoot", "替换根节点", r#"{"newRoot":"$item"}"#),
    (
        "$facet",
        "分面统计",
        r#"{"total":[{"$count":"count"}],"first":[{"$limit":10}]}"#,
    ),
    (
        "$bucket",
        "分桶",
        r#"{"groupBy":"$amount","boundaries":[0,100,500],"default":"other"}"#,
    ),
    (
        "$bucketAuto",
        "自动分桶",
        r#"{"groupBy":"$amount","buckets":5}"#,
    ),
    ("$unionWith", "合并集合", r#""archive""#),
    ("$addFields", "添加字段", r#"{"createdAt":"$$NOW"}"#),
    (
        "$setWindowFields",
        "窗口计算",
        r#"{"sortBy":{"_id":1},"output":{"rank":{"$rank":{}}}}"#,
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stage {
    pub op: String,
    pub expression: String,
    pub enabled: bool,
}

impl Criterion {
    pub fn bson(&self) -> Result<Document> {
        let path = self.path.trim();
        ensure!(
            OPERATORS.iter().any(|(k, _)| *k == self.op),
            tr("不支持该运算符")
        );
        ensure!(
            !path.is_empty()
                && path
                    .split('.')
                    .all(|s| !s.is_empty() && !s.starts_with('$') && !s.contains('\0')),
            tr("请输入字段路径，例如 customer.name")
        );
        let value = if self.text {
            Bson::String(self.value.clone())
        } else {
            parse_value(&self.value).context(tr("值应为 JSON，例如 42、true 或 [1, 2]"))?
        };
        match self.op.as_str() {
            "$all" | "$in" | "$nin" => {
                ensure!(value.as_array().is_some(), tr("该条件需要 JSON 数组"))
            }
            "$exists" => ensure!(value.as_bool().is_some(), tr("请输入 true 或 false")),
            "$size" => ensure!(
                value.as_i32().is_some_and(|n| n >= 0),
                tr("数组长度应为非负整数")
            ),
            "$regex" => ensure!(value.as_str().is_some(), tr("正则需要字符串")),
            _ => {}
        }
        let op = &self.op;
        Ok(doc! {path:{op:value}})
    }
}

impl Stage {
    pub fn bson(&self) -> Result<Document> {
        ensure!(
            STAGES.iter().any(|(key, _, _)| *key == self.op),
            tf!(
                "不支持的聚合阶段 · {}",
                "Unsupported pipeline stage · {}",
                self.op
            )
        );
        let value = parse_value(&self.expression).with_context(|| {
            tf!(
                "{} 需要有效的 JSON 参数",
                "{} needs valid JSON parameters",
                self.op
            )
        })?;
        let key = &self.op;
        match key.as_str() {
            "$limit" | "$skip" => {
                let n = value
                    .as_i64()
                    .or_else(|| value.as_i32().map(i64::from))
                    .context(tr("请输入整数"))?;
                ensure!(
                    n >= if key == "$limit" { 1 } else { 0 },
                    tr("请输入有效的记录数")
                )
            }
            "$unwind" | "$unionWith" => ensure!(
                value.as_str().is_some() || value.as_document().is_some(),
                tr("请输入路径或对象")
            ),
            "$count" => ensure!(
                value
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && !s.contains('.') && !s.starts_with('$')),
                tr("请输入计数字段名的 JSON 字符串")
            ),
            "$sortByCount" | "$unset" => (),
            _ => ensure!(
                value.as_document().is_some(),
                tf!("{key} 需要 JSON 对象", "{key} needs a JSON object")
            ),
        };
        Ok(doc! {key:value})
    }
}

impl Query {
    pub fn new(collection: String) -> Self {
        Self {
            name: String::new(),
            collection,
            aggregate: false,
            any: false,
            criteria: vec![],
            filter: String::new(),
            fields: String::new(),
            sort: String::new(),
            skip: 0,
            limit: 100,
            stages: vec![],
        }
    }
    pub fn predicate(&self) -> Result<Document> {
        let mut terms = self
            .criteria
            .iter()
            .map(Criterion::bson)
            .collect::<Result<Vec<_>>>()?;
        if !self.filter.trim().is_empty() {
            let f = parse_document(&self.filter).context(tr("筛选表达式需要 JSON 对象"))?;
            if !f.is_empty() {
                terms.push(f)
            }
        }
        Ok(match terms.len() {
            0 => doc! {},
            1 => terms.remove(0),
            _ => {
                let combinator = if self.any { "$or" } else { "$and" };
                doc! {combinator:terms}
            }
        })
    }
    pub fn command(&self) -> Result<Document> {
        collection(&self.collection)?;
        ensure!(
            self.stages.len() < 1000 && self.criteria.len() <= 256,
            tr("请减少阶段或条件数量")
        );
        ensure!(
            (1..=10000).contains(&self.limit),
            tr("记录数范围为 1 至 10,000")
        );
        let mut command = if self.aggregate {
            let mut pipeline = self.enabled_pipeline()?;
            check_pipeline(&pipeline)?;
            pipeline.push(doc! {"$limit":self.limit as i32});
            doc! {"aggregate":&self.collection,"pipeline":pipeline,"cursor":{}}
        } else {
            let mut query = doc! {"find":&self.collection,"filter":self.predicate()?};
            for (key, expr) in [("projection", &self.fields), ("sort", &self.sort)] {
                if !expr.trim().is_empty() {
                    let spec = parse_document(expr).with_context(|| {
                        tf!("{key} 需要 JSON 对象", "{key} needs a JSON object")
                    })?;
                    if !spec.is_empty() {
                        query.insert(key, spec);
                    }
                }
            }
            if self.skip > 0 {
                query.insert(
                    "skip",
                    i64::try_from(self.skip).context(tr("跳过行数过大"))?,
                );
            }
            query.insert("limit", self.limit as i32);
            query
        };
        ensure!(!is_write_command(&command), tr("生成器仅执行只读操作"));
        command.insert("maxTimeMS", 30_000);
        Ok(command)
    }
    pub fn json(&self) -> Result<String> {
        editor_json(&self.command()?)
    }
    /// Preserve the semantics of the find when moving to a pipeline. The
    /// final view limit is added by command() and remains editable.
    pub fn to_stages(&self) -> Result<Vec<Stage>> {
        let mut find = self.clone();
        find.aggregate = false;
        let cmd = find.command()?;
        let mut stages = vec![];
        for (key, op) in [
            ("filter", "$match"),
            ("sort", "$sort"),
            ("skip", "$skip"),
            ("projection", "$project"),
        ] {
            if let Some(v) = cmd.get(key) {
                let expression = match v {
                    Bson::Document(d) => editor_json(d)?,
                    _ => serde_json::to_string(&v.clone().into_canonical_extjson())?,
                };
                stages.push(Stage {
                    op: op.to_owned(),
                    expression,
                    enabled: true,
                })
            }
        }
        Ok(stages)
    }
}
