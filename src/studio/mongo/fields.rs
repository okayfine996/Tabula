//! Field selection uses exact BSON keys and typed array indices. Display paths
//! are never parsed back into MongoDB dot notation.
use std::sync::Arc;

use anyhow::bail;

use super::{documents::type_label, *};
use crate::i18n::tr;

const MAX_PATH: usize = 2048;
const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 1000;
const MAX_EDIT: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Key(Arc<str>),
    Index(usize),
}

impl Segment {
    fn label(&self) -> String {
        match self {
            Self::Key(k) => k.to_string(),
            Self::Index(i) => format!("[{i}]"),
        }
    }

    fn append(&self, label: &mut String) {
        if let Self::Key(k) = self
            && (k.chars().all(|c| c.is_ascii_digit())
                || k.chars()
                    .any(|c| !(c.is_alphanumeric() || c == '_' || c == '-')))
        {
            label.push('[');
            label.push_str(&Value::String(k.to_string()).to_string());
            label.push(']');
            return;
        }
        if !label.is_empty() {
            label.push('.');
        }
        match self {
            Self::Key(k) => label.push_str(k),
            Self::Index(i) => label.push_str(&i.to_string()),
        }
    }

    fn child<'a>(&self, parent: &'a Bson) -> Option<&'a Bson> {
        match self {
            Self::Key(k) => parent.as_document()?.get(k.as_ref()),
            Self::Index(i) => parent.as_array()?.get(*i),
        }
    }

    fn child_mut<'a>(&self, parent: &'a mut Bson) -> Option<&'a mut Bson> {
        match self {
            Self::Key(k) => parent.as_document_mut()?.get_mut(k.as_ref()),
            Self::Index(i) => parent.as_array_mut()?.get_mut(*i),
        }
    }

    fn update(&self, parent: &mut Bson, change: FieldChange<'_>) -> Result<()> {
        match (parent, self, change) {
            (Bson::Document(d), Self::Key(k), FieldChange::Set(text)) => {
                d.insert(k.to_string(), parse_field(text)?);
            }
            (Bson::Document(d), Self::Key(k), FieldChange::Remove) => {
                d.remove(k.as_ref()).context(tr("字段已不存在"))?;
            }
            (Bson::Array(a), Self::Index(i), operation) => {
                ensure!(*i < a.len(), tr("数组元素已不存在"));
                match operation {
                    FieldChange::Set(text) => {
                        *a.get_mut(*i).context(tr("数组下标无效"))? = parse_field(text)?;
                    }
                    FieldChange::Remove => {
                        a.remove(*i);
                    }
                }
            }
            _ => bail!(tr("字段类型或路径已经变化，请重新选择")),
        }
        Ok(())
    }
}

fn parse_field(text: &str) -> Result<Bson> {
    ensure!(
        text.len() <= MAX_EDIT,
        tr("字段内容超过 1 MiB，请使用完整文档编辑器")
    );
    parse_value(text).context(tr("请填写扩展 JSON 值，字符串需要双引号"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldPath(Vec<Segment>);

#[derive(Clone, Copy)]
pub enum FieldChange<'a> {
    Set(&'a str),
    Remove,
}

impl FieldPath {
    pub fn root(key: &str) -> Self {
        Self(vec![Segment::Key(key.into())])
    }

    pub fn protected(&self) -> bool {
        matches!(self.0.first(), Some(Segment::Key(k)) if k.as_ref()=="_id")
    }

    pub fn label(&self) -> String {
        let mut text = String::new();
        for segment in &self.0 {
            segment.append(&mut text);
        }
        text
    }

    pub fn get<'a>(&self, doc: &'a Document) -> Option<&'a Bson> {
        let (Segment::Key(first), rest) = self.0.split_first()? else {
            return None;
        };
        rest.iter()
            .try_fold(doc.get(first.as_ref())?, |v, part| part.child(v))
    }

    pub fn editor(&self, doc: &Document) -> Result<Option<String>> {
        let Some(value) = self.get(doc) else {
            return Ok(None);
        };
        let text = value_json(value.clone())?;
        ensure!(
            text.len() <= MAX_EDIT,
            tr("字段内容超过 1 MiB，请使用完整文档编辑器")
        );
        Ok(Some(text))
    }

    pub fn prepare(&self, name: &str, doc: &Document, change: FieldChange<'_>) -> Result<Mutation> {
        ensure!(!self.protected(), tr("不允许修改或删除 _id"));
        ensure!(
            self.label().len() <= MAX_PATH && self.0.len() <= MAX_DEPTH + 1,
            tr("字段路径过长")
        );
        let mut root = Bson::Document(doc.clone());
        let (last, ancestors) = self.0.split_last().context(tr("请选择一个字段"))?;
        let parent = ancestors
            .iter()
            .try_fold(&mut root, |v, part| part.child_mut(v))
            .context(tr("字段路径已失效"))?;
        last.update(parent, change)?;
        let Bson::Document(result) = root else {
            bail!(tr("文档格式无效"))
        };
        Mutation::from_bson(name, Write::Replace, Some(doc), result)
    }
}

#[derive(Debug)]
pub struct Node {
    pub name: String,
    pub path: String,
    pub selector: FieldPath,
    pub depth: usize,
    pub kind: String,
    pub value: String,
    pub container: bool,
}

struct Walker<'a> {
    closed: &'a BTreeSet<String>,
    path: FieldPath,
    output: Vec<Node>,
    cropped: bool,
}

impl Walker<'_> {
    fn visit(&mut self, part: Segment, value: &Bson) {
        let depth = self.path.0.len();
        let container = matches!(value, Bson::Document(_) | Bson::Array(_));
        if depth > MAX_DEPTH || self.output.len() >= MAX_NODES {
            self.cropped = true;
            return;
        }
        let name = part.label();
        self.path.0.push(part);
        let path = self.path.label();
        if path.len() > MAX_PATH {
            self.path.0.pop();
            self.cropped = true;
            return;
        }
        let show = container && !self.closed.contains(&path);
        self.output.push(Node {
            name,
            path,
            selector: self.path.clone(),
            depth,
            kind: type_label(value),
            value: short(value, 240),
            container,
        });
        if show {
            match value {
                Bson::Array(a) => {
                    self.walk(a.iter().enumerate().map(|(i, v)| (Segment::Index(i), v)))
                }
                Bson::Document(d) => self.document(d),
                _ => (),
            }
        }
        self.path.0.pop();
    }

    fn walk<'b>(&mut self, items: impl Iterator<Item = (Segment, &'b Bson)>) {
        for (part, v) in items {
            if self.output.len() >= MAX_NODES {
                self.cropped = true;
                return;
            }
            self.visit(part, v);
        }
    }

    fn document(&mut self, doc: &Document) {
        self.walk(
            doc.iter()
                .map(|(k, v)| (Segment::Key(k.as_str().into()), v)),
        );
    }
}

pub struct Tree {
    pub rows: Vec<Node>,
    pub cropped: bool,
}

pub fn tree(doc: &Document, closed: &BTreeSet<String>) -> Tree {
    let mut walker = Walker {
        closed,
        path: FieldPath(vec![]),
        output: vec![],
        cropped: false,
    };
    walker.document(doc);
    Tree {
        rows: walker.output,
        cropped: walker.cropped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_address_literal_nested_and_numeric_keys_without_coercing_other_values()
    -> Result<()> {
        let doc = doc! {
            "_id":{"value":1}, "a.b":null, "a":{"b":false, "0":"key"},
            "array":[{"_id":1}, 2_i64], "other":bson::DateTime::from_millis(1730123456789),
            "":true, "$value":"abc"
        };
        let t = tree(&doc, &BTreeSet::new());
        let path = |key: &str| {
            t.rows
                .iter()
                .find(|n| n.path == key)
                .map(|n| &n.selector)
                .context("no node")
        };
        let literal = path(r#"["a.b"]"#)?;
        assert_eq!(literal.get(&doc), Some(&Bson::Null));
        assert_eq!(
            path(r#"a["0"]"#)?.get(&doc),
            Some(&Bson::String("key".to_owned()))
        );
        assert_eq!(path(r#"[""]"#)?.get(&doc), Some(&Bson::Boolean(true)));
        assert_eq!(path(r#"["$value"]"#)?.get(&doc), doc.get("$value"));
        let updated =
            path("a.b")?.prepare("docs", &doc, FieldChange::Set(r#"{"$numberLong":"42"}"#))?;
        let mut expected = doc.clone();
        expected.get_document_mut("a")?.insert("b", 42_i64);
        assert_eq!(bson::to_vec(&updated.document)?, bson::to_vec(&expected)?);
        assert!(
            path("_id.value")?
                .prepare("docs", &doc, FieldChange::Remove)
                .is_err()
        );
        let removed = path("array.0")?.prepare("docs", &doc, FieldChange::Remove)?;
        assert_eq!(removed.document.get_array("array")?, &vec![Bson::Int64(2)]);
        assert_eq!(path("array.0._id")?.get(&doc), Some(&Bson::Int32(1)));
        assert!(
            literal
                .prepare("docs", &doc, FieldChange::Set("null"))
                .is_err()
        );
        assert!(
            literal
                .prepare("docs", &doc, FieldChange::Set("oops"))
                .is_err()
        );
        assert!(
            literal
                .prepare("docs", &doc, FieldChange::Set(&" ".repeat(MAX_EDIT + 1)))
                .is_err()
        );
        let missing = FieldPath::root("new");
        assert_eq!(missing.editor(&doc)?, None);
        assert!(missing.prepare("docs", &doc, FieldChange::Remove).is_err());
        let inserted = missing.prepare("docs", &doc, FieldChange::Set("null"))?;
        assert_eq!(missing.editor(&inserted.document)?.as_deref(), Some("null"));
        assert!(tree(&doc! {"values":vec![0; MAX_NODES]}, &BTreeSet::new()).cropped);
        Ok(())
    }
}
