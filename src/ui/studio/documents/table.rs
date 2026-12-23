//! A page of documents shares columns by exact key. Pin the identity column
//! while browsing sparse fields so an edit always has row context.
use super::*;
use crate::{
    i18n::{tf, tr},
    studio::mongo::{FieldPath, Node},
};

const MAX_COLUMNS: usize = 1024;

#[derive(Default, Debug)]
pub(super) struct Columns {
    names: Vec<String>,
    cropped: bool,
}

impl Columns {
    pub(super) fn from_batch(batch: &Batch) -> Self {
        let mut columns = Self::default();
        let mut seen = BTreeSet::new();
        for doc in &batch.docs {
            for key in doc.keys().filter(|k| *k != "_id") {
                if key.len() > 512 {
                    columns.cropped = true;
                } else if seen.insert(key) {
                    if seen.len() > MAX_COLUMNS {
                        columns.cropped = true;
                        return columns;
                    }
                    columns.names.push(key.clone());
                }
            }
        }
        columns
    }

    fn visible(&self, query: &str) -> Vec<&str> {
        let query = query.trim().to_lowercase();
        self.names
            .iter()
            .filter(|k| query.is_empty() || k.to_lowercase().contains(&query))
            .map(String::as_str)
            .collect()
    }
}

fn summarize(item: Option<&Bson>) -> (String, String, Rgba) {
    let Some(v) = item else {
        return (tr("缺失").into(), tr("未设置").into(), muted());
    };
    let label = match v {
        Bson::String(text) if text.is_empty() => "\"\"".to_string(),
        Bson::Null => "null".to_string(),
        _ => docs::short(v, 72),
    };
    let color = match v {
        Bson::Null => muted(),
        Bson::Boolean(_) | Bson::Array(_) | Bson::Document(_) => accent(),
        _ => ink(),
    };
    (label, docs::type_label(v), color)
}

impl Studio {
    pub(super) fn tree_row(&self, node: Node, cx: &Context<Self>) -> Stateful<Div> {
        let path = node.path;
        let copy = path.clone();
        let selector = node.selector;
        let collapsed = self.documents.folded.contains(&path);
        let container = node.container;
        let current = self.documents.selected;
        let mut label = row()
            .w(relative(0.34))
            .min_w_0()
            .gap_1()
            .pl(rems(node.depth.min(7) as f32 * 0.8));
        if container {
            label = label.child(
                icon_btn(
                    SharedString::from(format!("doc-fold-{path}")),
                    if collapsed {
                        I::ChevronRight
                    } else {
                        I::ChevronDown
                    },
                    if collapsed {
                        tr("展开字段")
                    } else {
                        tr("折叠字段")
                    },
                )
                .size_5()
                .toggled(!collapsed)
                .on_click(cx.listener(move |s, _, _, cx| {
                    let fold = &mut s.documents.folded;
                    if !fold.remove(&path) {
                        fold.insert(path.clone());
                    }
                    cx.notify();
                })),
            );
        } else {
            label = label.child(div().w_5().flex_shrink_0());
        }
        let id = format!("doc-tree-{copy}");
        let name = if node.name.is_empty() {
            "\"\"".into()
        } else {
            node.name
        };
        table_row()
            .id(SharedString::from(id.clone()))
            .h_8()
            .gap_1()
            .px_2()
            .hover(|r| r.bg(hover()))
            .child(label.child(cell(0., name).font_medium()))
            .child(
                div()
                    .w(rems(5.))
                    .truncate()
                    .text_color(muted())
                    .text_xs()
                    .child(node.kind),
            )
            .child(cell(0., node.value).text_color(if container { muted() } else { ink() }))
            .child(
                icon_btn(
                    SharedString::from(format!("{id}-edit")),
                    I::Pencil,
                    tr("编辑字段…"),
                )
                .disabled(selector.protected() || self.document_locked())
                .on_click(cx.listener(move |s, _, w, cx| s.edit_field(current, &selector, w, cx))),
            )
            .child(
                icon_btn(
                    SharedString::from(format!("{id}-copy")),
                    I::Copy,
                    tr("复制字段路径"),
                )
                .on_click(
                    cx.listener(move |_, _, _, cx| cx.write_to_clipboard(copy.clone().into())),
                ),
            )
    }

    fn doc_value(&self, doc: &Document, index: usize, key: &str, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let path = FieldPath::root(key);
        let number = d.offset + index + 1;
        let (label, kind, color) = summarize(doc.get(key));
        let hint = format!("{} · {kind} · {label}", path.label());
        let locked = self.document_locked() || path.protected();
        let cell = Button::new(SharedString::from(format!(
            "doc-cell-{number}-{}",
            path.label()
        )))
        .ghost()
        .small()
        .w_full()
        .h_full()
        .px_2()
        .rounded_none()
        .tooltip(hint.clone())
        .accessibility_label(tf!("文档 {number} · {hint}", "Document {number} · {hint}"))
        .disabled(self.busy.is_some())
        .child(
            div()
                .w_full()
                .truncate()
                .text_color(color)
                .text_sm()
                .child(label),
        )
        .on_click(cx.listener(move |s, _, w, cx| {
            if locked {
                s.documents.select(index);
                cx.notify();
            } else {
                s.edit_field(index, &path, w, cx);
            }
        }));
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .border_l_1()
            .border_color(hairline())
            .child(cell)
    }

    fn document_row(&self, index: usize, doc: &Document, keys: &[&str], cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let number = d.offset + index + 1;
        let current = index == d.selected;
        table_row()
            .h_8()
            .px_0()
            .gap_0()
            .when(current, |r| r.bg(selected()))
            .when(!current, |r| r.hover(|r| r.bg(hover())))
            .child(
                Button::new(("doc-row", number))
                    .small()
                    .ghost()
                    .w_12()
                    .h_full()
                    .selected(current)
                    .toggled(current)
                    .tooltip(tr("在树形视图中打开"))
                    .accessibility_label(tf!(
                        "在树形视图中打开文档 {number}",
                        "Open document {number} in tree view"
                    ))
                    .text_color(if current { accent() } else { muted() })
                    .disabled(self.busy.is_some())
                    .label(number.to_string())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.documents.select(index);
                        s.documents.mode = Mode::Tree;
                        cx.notify();
                    })),
            )
            .children(keys.iter().map(|key| self.doc_value(doc, index, key, cx)))
    }

    fn column_bar(
        &self,
        start: usize,
        end: usize,
        total: usize,
        count: usize,
        cx: &Context<Self>,
    ) -> Div {
        let d = &self.documents;
        let detail = if d.columns.cropped {
            tr("部分列已省略，请切到 JSON")
        } else if self.document_locked() {
            tr("点击行号查看文档")
        } else {
            tr("点击单元格编辑，行号展开文档")
        };
        let range = if total == 0 {
            tr("无匹配列").to_owned()
        } else {
            tf!(
                "{}–{end} / {total} 列",
                "{}–{end} / {total} columns",
                start + 1
            )
        };
        row()
            .h_10()
            .gap_2()
            .px_2()
            .flex_shrink_0()
            .border_t_1()
            .border_color(line())
            .child(field(&d.column_filter, tr("筛选列名"), 136.))
            .child(caption(detail).min_w_0().truncate().flex_1())
            .child(
                icon_btn("doc-cols-prev", I::ChevronLeft, tr("上一组列"))
                    .disabled(start == 0)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.documents.first_column = start.saturating_sub(count);
                        cx.notify();
                    })),
            )
            .child(caption(range))
            .child(
                icon_btn("doc-cols-next", I::ChevronRight, tr("下一组列"))
                    .disabled(end >= total)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.documents.first_column = end;
                        cx.notify();
                    })),
            )
    }

    pub(super) fn document_table(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.documents;
        let Some(batch) = d.batch.as_ref().filter(|b| !b.docs.is_empty()) else {
            return column().flex_1().child(self.doc_pager(cx)).child(blank(
                I::Braces,
                tr("没有文档"),
                tr("请检查筛选条件，或新增文档。"),
            ));
        };
        let count = if compact { 4 } else { 6 };
        let names = d.columns.visible(&value(&d.column_filter, cx));
        let start = if d.first_column >= names.len() {
            0
        } else {
            d.first_column / count * count
        };
        let mut keys = vec!["_id"];
        keys.extend(names.iter().skip(start).take(count).copied());
        let header = table_header()
            .px_0()
            .gap_0()
            .h_8()
            .child(div().w_12().text_center().child("#"))
            .children(keys.iter().map(|k| {
                let name = if k.is_empty() { "\"\"" } else { *k };
                cell(0., name.to_owned())
                    .px_2()
                    .border_l_1()
                    .border_color(line())
                    .font_semibold()
            }));
        let rows = column().children(
            batch
                .docs
                .iter()
                .enumerate()
                .map(|(i, doc)| self.document_row(i, doc, &keys, cx)),
        );
        column()
            .flex_1()
            .min_h_0()
            .child(self.doc_actions(cx))
            .child(header)
            .child(scroll_body(rows))
            .child(self.column_bar(
                start,
                (start + count).min(names.len()),
                names.len(),
                count,
                cx,
            ))
    }
}

#[cfg(test)]
mod tests {
    use mongodb::bson::{Bson, doc};

    use super::{Batch, Columns, MAX_COLUMNS, summarize};

    #[test]
    fn test_should_keep_sparse_columns_in_first_seen_order_and_show_missing_values() {
        let columns = Columns::from_batch(&Batch {
            docs: vec![
                doc! {"_id":1, "price": 123, "region":"west"},
                doc! {"_id":2, "tag":null, "price":456, "region.id":""},
            ],
            more: false,
        });
        assert_eq!(columns.visible(""), ["price", "region", "tag", "region.id"]);
        assert_eq!(columns.visible("REG"), ["region", "region.id"]);
        assert!(!columns.cropped);
        assert_eq!(summarize(None).0, "缺失");
        assert_eq!(summarize(Some(&Bson::Null)).0, "null");
        assert_eq!(summarize(Some(&Bson::String(String::new()))).0, "\"\"");
        let large = (0..=MAX_COLUMNS)
            .map(|i| (i.to_string(), Bson::Int32(1)))
            .collect();
        let capped = Columns::from_batch(&Batch {
            docs: vec![large],
            more: true,
        });
        assert!(capped.cropped);
        assert_eq!(capped.names.len(), MAX_COLUMNS);
    }
}
