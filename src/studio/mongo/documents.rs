use super::*;
use crate::i18n::{tf, tr};

pub const PAGE: usize = 25;
pub struct Batch {
    pub docs: Vec<Document>,
    pub more: bool,
}

/// Start a read query at the active collection without treating its name as code.
pub fn shell_query(name: &str, filter: &str) -> Result<String> {
    collection(name)?;
    let quoted = serde_json::to_string(name)?;
    let filter = if filter.trim().is_empty() {
        "{}".to_owned()
    } else {
        editor_json(&parse_document(filter).context(tr("请输入 JSON 筛选条件"))?)?
    };
    Ok(format!(
        "db.getCollection({quoted}).find({filter})\n  .sort({{ _id: 1 }})\n  .limit(50);"
    ))
}

pub async fn browse(
    db: &Source,
    name: &str,
    filter: &str,
    offset: usize,
    cancel: &CancellationToken,
) -> Result<Batch> {
    collection(name)?;
    let filter = if filter.trim().is_empty() {
        doc! {}
    } else {
        parse_document(filter).context(tr("请输入 JSON 筛选条件"))?
    };
    let mut cursor = database(db)?
        .collection::<Document>(name)
        .find(filter)
        .sort(doc! {"_id":1})
        .skip(offset as u64)
        .limit(PAGE as i64 + 1)
        .max_time(std::time::Duration::from_secs(30))
        .await?;
    let mut docs = vec![];
    let mut bytes = 0;
    while let Some(d) = cursor.try_next().await? {
        check_cancel(cancel)?;
        bytes += bson::to_vec(&d)?.len();
        if docs.len() == PAGE || bytes > 24 * 1024 * 1024 {
            return Ok(Batch { docs, more: true });
        }
        docs.push(d);
    }
    Ok(Batch { docs, more: false })
}

/// The filter also compares the complete original document. Comparing just
/// the id or original scalar fields would silently lose concurrent additions.
fn guard(old: &Document) -> Result<Document> {
    let id = old.get("_id").context(tr("文档缺少 _id"))?;
    Ok(doc! {"_id":{"$eq":id},"$expr":{"$eq":["$$ROOT",{"$literal":old}]}})
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    Insert,
    Replace,
    Delete,
}
impl Write {
    pub fn label(self) -> &'static str {
        match self {
            Self::Insert => tr("插入文档"),
            Self::Replace => tr("替换文档"),
            Self::Delete => tr("删除文档"),
        }
    }
}
#[derive(Clone, Debug)]
pub struct Mutation {
    pub name: String,
    pub action: Write,
    pub document: Document,
    pub original: Option<Document>,
}

impl Mutation {
    pub fn new(name: &str, action: Write, original: Option<&Document>, text: &str) -> Result<Self> {
        let document = if action == Write::Delete {
            doc! {}
        } else {
            parse_document(text).context(tr("扩展 JSON 文档无效"))?
        };
        Self::from_bson(name, action, original, document)
    }

    pub(super) fn from_bson(
        name: &str,
        action: Write,
        original: Option<&Document>,
        mut document: Document,
    ) -> Result<Self> {
        collection(name)?;
        if action != Write::Insert {
            let old = original.context(tr("请选择文档"))?;
            let id = old.get("_id").context(tr("文档没有 _id"))?;
            if action == Write::Replace {
                if let Some(new) = document.get("_id") {
                    ensure!(
                        bson::to_vec(&doc! {"_id":new})? == bson::to_vec(&doc! {"_id":id})?,
                        tr("不允许修改 _id，可复制为新文档")
                    )
                } else {
                    document.insert("_id", id.clone());
                }
                ensure!(
                    bson::to_vec(old)? != bson::to_vec(&document)?,
                    tr("文档没有变化")
                );
            }
        }
        ensure!(
            bson::to_vec(&document)?.len() <= 16 * 1024 * 1024,
            tr("单个文档超过 16 MiB")
        );
        Ok(Self {
            name: name.into(),
            action,
            document,
            original: original.cloned(),
        })
    }
    pub async fn apply(&self, db: &Source, readonly: bool) -> Result<String> {
        ensure!(!readonly, tr("当前连接为只读"));
        let coll = database(db)?.collection::<Document>(&self.name);
        match self.action {
            Write::Insert => {
                let result = coll.insert_one(self.document.clone()).await?;
                Ok(tf!(
                    "已插入 · {}",
                    "Inserted · {}",
                    short(&result.inserted_id, 80)
                ))
            }
            action => {
                let original = self.original.as_ref().context(tr("缺少原始版本"))?;
                let filter = guard(original)?;
                let collation = mongodb::options::Collation::builder()
                    .locale("simple".to_owned())
                    .build();
                // MongoDB compares numeric BSON subtypes by value. Reject
                // already-committed changes of type or precision as well as
                // guarding the actual write against concurrent modifications.
                let current = coll
                    .find_one(filter.clone())
                    .collation(collation.clone())
                    .await?
                    .context(tr(
                        "原文档已被修改或删除，本次操作未生效。请重新加载后核对。"
                    ))?;
                ensure!(
                    bson::to_vec(original)? == bson::to_vec(&current)?,
                    tr("原文档的 BSON 类型或值已变化，请重新加载后核对。")
                );
                let success = if action == Write::Replace {
                    coll.replace_one(filter, self.document.clone())
                        .collation(collation)
                        .await?
                        .matched_count
                } else {
                    coll.delete_one(filter)
                        .collation(collation)
                        .await?
                        .deleted_count
                };
                ensure!(
                    success == 1,
                    tr("原文档已被修改或删除，本次操作未生效。请重新加载后核对。")
                );
                Ok(tf!("已{}", "Done: {}", self.action.label()))
            }
        }
    }
}
pub fn type_label(v: &Bson) -> String {
    if v.as_document().is_some() {
        "Object".into()
    } else {
        format!("{:?}", v.element_type())
    }
}
pub fn short(value: &Bson, cap: usize) -> String {
    let s = match value {
        Bson::Array(a) => format!("[{}]", a.len()),
        Bson::Document(d) => tf!("{{{} 个字段}}", "{{{} fields}}", d.len()),
        Bson::String(text) => text
            .chars()
            .take(cap + 1)
            .collect::<String>()
            .replace(['\r', '\n', '\t'], " "),
        Bson::Binary(b) => tf!("{} 字节", "{} bytes", b.bytes.len()),
        Bson::ObjectId(id) => id.to_hex(),
        _ => value.to_string(),
    };
    if s.chars().count() > cap {
        format!("{}…", s.chars().take(cap).collect::<String>())
    } else {
        s
    }
}

#[derive(Debug, Default)]
pub struct Field {
    pub present: usize,
    pub nulls: usize,
    pub counts: BTreeMap<String, usize>,
    pub example: String,
}
#[derive(Debug, Default)]
pub struct Profile {
    pub sample: usize,
    pub fields: BTreeMap<String, Field>,
    pub cropped: bool,
}
impl Profile {
    pub fn add(&mut self, doc: &Document) -> Result<()> {
        let mut seen = BTreeSet::new();
        let mut null_seen = BTreeSet::new();
        let mut budget = 40_000;
        self.sample += 1;
        for (key, value) in doc {
            self.walk(key, value, 0, &mut seen, &mut null_seen, &mut budget);
            if budget == 0 {
                break;
            }
        }
        ensure!(
            self.fields.len() <= 10_000,
            tr("样本包含超过 10,000 个不同路径，请缩小范围")
        );
        Ok(())
    }
    fn walk(
        &mut self,
        path: &str,
        value: &Bson,
        depth: usize,
        seen: &mut BTreeSet<String>,
        nulls: &mut BTreeSet<String>,
        budget: &mut usize,
    ) {
        if depth > 30 || *budget == 0 || path.len() > 2048 || self.fields.len() > 10_000 {
            self.cropped = true;
            return;
        }
        *budget -= 1;
        let record = self.fields.entry(path.into()).or_default();
        if seen.insert(path.to_owned()) {
            record.present += 1;
        }
        if matches!(value, Bson::Null) && nulls.insert(path.to_owned()) {
            record.nulls += 1;
        }
        *record.counts.entry(type_label(value)).or_default() += 1;
        if record.example.is_empty() && !matches!(value, Bson::Null) {
            record.example = short(value, 100)
        }
        match value {
            Bson::Array(array) => {
                for v in array {
                    self.walk(&format!("{path}[]"), v, depth + 1, seen, nulls, budget);
                    if *budget == 0 {
                        self.cropped = true;
                        break;
                    }
                }
            }
            Bson::Document(d) => {
                for (k, v) in d {
                    self.walk(&format!("{path}.{k}"), v, depth + 1, seen, nulls, budget);
                    if *budget == 0 {
                        self.cropped = true;
                        break;
                    }
                }
            }
            _ => (),
        }
    }
}

pub async fn analyze(
    db: &Source,
    name: &str,
    filter: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Profile> {
    collection(name)?;
    ensure!((1..=5000).contains(&limit), tr("最多分析 5,000 个文档"));
    let predicate = if filter.trim().is_empty() {
        doc! {}
    } else {
        parse_document(filter)?
    };
    let mut cursor = database(db)?
        .collection::<Document>(name)
        .find(predicate)
        .limit(limit as i64)
        .max_time(std::time::Duration::from_secs(45))
        .await?;
    let mut profile = Profile::default();
    while let Some(d) = cursor.try_next().await? {
        check_cancel(cancel)?;
        profile.add(&d)?;
    }
    Ok(profile)
}

pub(super) fn ttl_seconds(text: &str) -> Result<i32> {
    let seconds = text
        .trim()
        .parse::<i32>()
        .context(tr("过期秒数应为 0 至 2147483647 的整数"))?;
    ensure!(seconds >= 0, tr("过期秒数应为非负整数"));
    Ok(seconds)
}

pub fn index_command(
    name: &str,
    key: &str,
    label: &str,
    unique: bool,
    sparse: bool,
    ttl: &str,
) -> Result<String> {
    collection(name)?;
    ensure!(key.len() <= 64 * 1024, tr("索引键超过 64 KiB"));
    let keys = parse_document(key)?;
    ensure!(
        !keys.is_empty() && keys.len() <= 32,
        tr("请填写 1 至 32 个索引列")
    );
    ensure!(
        !label.trim().is_empty()
            && label.len() <= 255
            && label.chars().all(|c| !c.is_control())
            && !matches!(label, "_id_" | "*"),
        tr("请输入索引名")
    );
    let mut spec = doc! {"key":&keys,"name":label};
    if unique {
        spec.insert("unique", true);
    }
    if sparse {
        spec.insert("sparse", true);
    }
    if !ttl.trim().is_empty() {
        ensure!(keys.len() == 1, tr("TTL 索引只支持一个字段"));
        let seconds = ttl_seconds(ttl)?;
        spec.insert("expireAfterSeconds", seconds);
    }
    editor_json(&doc! {"createIndexes":name,"indexes":[spec]})
}
