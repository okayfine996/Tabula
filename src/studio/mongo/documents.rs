use super::*;

pub const PAGE: usize = 25;
pub struct Batch {
    pub docs: Vec<Document>,
    pub more: bool,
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
        parse_document(filter).context("请输入 JSON 筛选条件")?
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
    let id = old.get("_id").context("文档缺少 _id")?;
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
            Self::Insert => "插入文档",
            Self::Replace => "替换文档",
            Self::Delete => "删除文档",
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
        collection(name)?;
        let mut document = if action == Write::Delete {
            doc! {}
        } else {
            parse_document(text).context("扩展 JSON 文档无效")?
        };
        if action != Write::Insert {
            let old = original.context("请选择文档")?;
            let id = old.get("_id").context("文档没有 _id")?;
            if action == Write::Replace {
                if let Some(new) = document.get("_id") {
                    ensure!(new == id, "不允许修改 _id，可复制为新文档")
                } else {
                    document.insert("_id", id.clone());
                }
                ensure!(
                    bson::to_vec(old)? != bson::to_vec(&document)?,
                    "文档没有变化"
                );
            }
        }
        ensure!(
            bson::to_vec(&document)?.len() <= 16 * 1024 * 1024,
            "单个文档超过 16 MiB"
        );
        Ok(Self {
            name: name.into(),
            action,
            document,
            original: original.cloned(),
        })
    }
    pub async fn apply(&self, db: &Source, readonly: bool) -> Result<String> {
        ensure!(!readonly, "当前连接为只读");
        let coll = database(db)?.collection::<Document>(&self.name);
        match self.action {
            Write::Insert => {
                let result = coll.insert_one(self.document.clone()).await?;
                Ok(format!("已插入 · {}", short(&result.inserted_id, 80)))
            }
            action => {
                let filter = guard(self.original.as_ref().context("缺少原始版本")?)?;
                let collation = mongodb::options::Collation::builder()
                    .locale("simple".to_owned())
                    .build();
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
                    "原文档已被修改或删除，本次操作未生效。请重新加载后核对。"
                );
                Ok(format!("已{}", self.action.label()))
            }
        }
    }
}
fn type_label(v: &Bson) -> String {
    if v.as_document().is_some() {
        "Object".into()
    } else {
        format!("{:?}", v.element_type())
    }
}
pub fn short(value: &Bson, cap: usize) -> String {
    let s = match value {
        Bson::Array(a) => format!("[{}]", a.len()),
        Bson::Document(d) => format!("{{{} 个字段}}", d.len()),
        Bson::String(text) => text
            .chars()
            .take(cap + 1)
            .collect::<String>()
            .replace(['\r', '\n', '\t'], " "),
        Bson::Binary(b) => format!("{} 字节", b.bytes.len()),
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
            "样本包含超过 10,000 个不同路径，请缩小范围"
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
    ensure!((1..=5000).contains(&limit), "最多分析 5,000 个文档");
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

#[derive(Debug)]
pub struct Node {
    pub name: String,
    pub path: String,
    pub depth: usize,
    pub kind: String,
    pub value: String,
    pub container: bool,
}
pub fn tree(doc: &Document, closed: &BTreeSet<String>) -> Vec<Node> {
    fn walk(
        name: String,
        path: String,
        v: &Bson,
        depth: usize,
        out: &mut Vec<Node>,
        closed: &BTreeSet<String>,
    ) {
        out.push(Node {
            name,
            path: path.clone(),
            depth,
            kind: type_label(v),
            value: short(v, 240),
            container: matches!(v, Bson::Array(_) | Bson::Document(_)),
        });
        if depth >= 32 || closed.contains(&path) {
            return;
        }
        match v {
            Bson::Array(arr) => {
                for (i, v) in arr.iter().enumerate() {
                    if out.len() >= 1000 {
                        return;
                    }
                    walk(
                        format!("[{i}]"),
                        format!("{path}.{i}"),
                        v,
                        depth + 1,
                        out,
                        closed,
                    )
                }
            }
            Bson::Document(d) => {
                for (k, v) in d {
                    if out.len() >= 1000 {
                        return;
                    }
                    walk(k.clone(), format!("{path}.{k}"), v, depth + 1, out, closed)
                }
            }
            _ => (),
        }
    }
    let mut out = vec![];
    for (name, v) in doc {
        if out.len() >= 1000 {
            break;
        }
        walk(name.clone(), name.clone(), v, 0, &mut out, closed)
    }
    out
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
    let keys = parse_document(key)?;
    ensure!(
        !keys.is_empty() && keys.len() <= 32,
        "请填写 1 至 32 个索引列"
    );
    ensure!(
        !label.trim().is_empty() && !label.contains('\0') && label != "_id_",
        "请输入索引名"
    );
    let mut spec = doc! {"key":&keys,"name":label};
    if unique {
        spec.insert("unique", true);
    }
    if sparse {
        spec.insert("sparse", true);
    }
    if !ttl.trim().is_empty() {
        ensure!(keys.len() == 1, "TTL 索引只支持一个字段");
        let seconds = ttl.trim().parse::<i32>().context("过期秒数应为非负整数")?;
        ensure!(seconds >= 0, "过期秒数应为非负整数");
        spec.insert("expireAfterSeconds", seconds);
    }
    editor_json(&doc! {"createIndexes":name,"indexes":[spec]})
}
