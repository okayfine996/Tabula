use anyhow::{Result, ensure};

use super::*;
use crate::{
    db::{quote_identifier, schema::ForeignKeySchema},
    i18n::{tf, tr},
    studio::{builder::Comparison, short_value},
};

pub(super) struct Lookup {
    col: usize,
    fk: ForeignKeySchema,
    needle: Entity<InputState>,
    values: Vec<(DbValue, String)>,
}

async fn options(
    mut db: Source,
    fk: &ForeignKeySchema,
    needle: &str,
) -> Result<Vec<(DbValue, String)>> {
    if let Some(ns) = fk.referenced_schema.as_ref().filter(|s| !s.is_empty())
        && db.kind.rules().text.qualified
    {
        db.namespace = ns.to_owned()
    }
    let schema = db.schema(&fk.referenced_table).await?;
    let key = if fk.referenced_column.is_empty() {
        let pk = schema
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .collect::<Vec<_>>();
        ensure!(pk.len() == 1, tr("无法推断被引用的单列主键"));
        &pk[0].name
    } else {
        &fk.referenced_column
    };
    ensure!(
        schema.columns.iter().any(|c| c.name == *key),
        tr("被引用的字段不存在")
    );
    let column = quote_identifier(&db.kind, key);
    let mut columns = vec![column.clone()];
    if let Some(name) = [
        "name",
        "title",
        "label",
        "display_name",
        "code",
        tr("名称"),
        tr("标题"),
    ]
    .into_iter()
    .find_map(|name| {
        schema
            .columns
            .iter()
            .find(|c| c.name != *key && c.name.eq_ignore_ascii_case(name))
    }) {
        columns.push(quote_identifier(&db.kind, &name.name));
    }
    let mut source = db.object(&schema.name);
    if !needle.is_empty() {
        let ty = db.kind.rules().text.cast_text;
        let filter = Comparison::Contains.sql(&db.kind, needle, false)?;
        let filters = columns
            .iter()
            .map(|col| format!("CAST({col} AS {ty}) {filter}"))
            .collect::<Vec<_>>();
        source.push_str(&format!(" WHERE {}", filters.join(" OR ")));
    }
    source.push_str(&format!(" ORDER BY {column}"));
    let results = db
        .rows(&db.limited(&columns.join(", "), &source, 100))
        .await?;
    Ok(results
        .rows
        .iter()
        .filter_map(|r| {
            Some((
                r.first()?.clone(),
                r.get(1).map(short_value).unwrap_or_default(),
            ))
        })
        .collect())
}

impl Records {
    pub(super) fn open_lookup(&mut self, col: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(fk) = self.page.fk(col).cloned() else {
            return;
        };
        let needle = input(tr("按键值或名称搜索"), w, cx);
        w.focus(needle.read(cx).presentation().focus_handle(), cx);
        cx.subscribe(&needle, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                s.load_lookup(cx)
            }
        })
        .detach();
        self.lookup = Some(Lookup {
            col,
            fk,
            needle,
            values: vec![],
        });
        self.load_lookup(cx)
    }
    fn load_lookup(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (Some(view), Some(db)) = (&self.lookup, self.source.clone()) else {
            return;
        };
        let id = view.needle.entity_id();
        let text = view.needle.read(cx).value().to_string();
        let fk = view.fk.clone();
        let runtime = self.runtime.clone();
        self.busy = true;
        self.error = None;
        self.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { options(db, &fk, &text).await })
                .await
                .and_then(|r| r);
            let _ = this.update(cx, |s, cx| {
                if let Some(view) = s.lookup.as_mut().filter(|v| v.needle.entity_id() == id) {
                    s.busy = false;
                    match result {
                        Ok(rows) => view.values = rows,
                        Err(e) => {
                            view.values.clear();
                            s.error = Some(format!("{e:#}"));
                        }
                    }
                    cx.notify()
                }
            });
        })
        .detach();
    }
    pub(super) fn lookup_body(&self, cx: &Context<Self>) -> Div {
        let Some(view) = &self.lookup else {
            return div();
        };
        let mut options = column();
        if !self.busy {
            for (i, (key, label)) in view.values.iter().enumerate() {
                let col = view.col;
                let value = grid_edit_text(key);
                options = options.child(
                    chip(("fk-value", i))
                        .h(px(37.))
                        .w_full()
                        .child(div().w(px(180.)).truncate().child(short_value(key)))
                        .child(note(label.clone()).flex_1().truncate())
                        .child(glyph(I::ArrowRight, 14.))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if let Some(field) = s.fields.get(&col) {
                                field.update(cx, |input, cx| input.set_value(value.clone(), w, cx));
                                if value == s.page.text(s.row, col) {
                                    s.changes.remove(&(s.row, col));
                                } else {
                                    s.changes.insert((s.row, col), value.clone());
                                }
                            }
                            s.find.hits = None;
                            s.lookup = None;
                            s.col = col;
                            s.error = None;
                            cx.notify();
                        })),
                );
            }
        }
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                bar()
                    .child(
                        tool("fk-back", I::ArrowLeft, tr("返回")).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.lookup = None;
                                s.busy = false;
                                s.error = None;
                                cx.notify()
                            },
                        )),
                    )
                    .child(div().font_medium().child(format!(
                        "{} → {}.{}",
                        view.fk.column, view.fk.referenced_table, view.fk.referenced_column
                    ))),
            )
            .child(
                bar()
                    .h(px(57.))
                    .child(
                        div().flex_1().child(
                            Input::new(&view.needle)
                                .disabled(self.busy)
                                .aria_label(tr("筛选外键值")),
                        ),
                    )
                    .child(
                        action_btn("fk-search", I::Search, tr("搜索"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|s, _, _, cx| s.load_lookup(cx))),
                    ),
            )
            .child(bar().h(px(33.)).bg(panel()).child(note(if self.busy {
                tr("加载中…").into()
            } else {
                tf!(
                    "{} 个候选值 · 最多显示 100 条",
                    "{} candidates · at most 100 shown",
                    view.values.len()
                )
            })))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(options.p_2().size_full().overflow_y_scrollbar()),
            )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn find_customer_options_by_label_or_id() -> Result<()> {
        let db = Source {
            kind: DatabaseKind::Sqlite,
            driver: Arc::new(crate::db::demo::open().await?),
            namespace: "main".into(),
        };
        let fk = db
            .schema("orders")
            .await?
            .foreign_keys
            .into_iter()
            .find(|fk| fk.column == "customer_id")
            .unwrap();
        let all = options(db.clone(), &fk, "").await?;
        assert!(!all[0].1.is_empty());
        let name = &all[0].1;
        let chosen = options(db.clone(), &fk, name).await?;
        assert_eq!(chosen[0], all[0]);
        assert!(options(db, &fk, "%_").await?.is_empty());
        Ok(())
    }
}
