use std::time::Duration;

use anyhow::{Result, ensure};

use super::*;
use crate::{
    db::{quote_identifier, schema::ForeignKeySchema},
    i18n::{tf, tr},
    studio::{builder::Comparison, short_value},
};

/// The most values the picker offers at once.
const MAX_OPTIONS: usize = 100;
/// How long typing has to rest before the database is asked.
const TYPING_PAUSE: Duration = Duration::from_millis(200);

pub(super) struct Lookup {
    col: usize,
    fk: ForeignKeySchema,
    needle: Entity<InputState>,
    values: Vec<(DbValue, String)>,
    /// The search under way. A new one takes its place.
    loading: Option<Task<()>>,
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
        .rows(&db.limited(&columns.join(", "), &source, MAX_OPTIONS))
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
        cx.subscribe(&needle, |s, _, e: &InputEvent, cx| match e {
            InputEvent::PressEnter { .. } => s.load_lookup(Duration::ZERO, cx),
            InputEvent::Change => s.load_lookup(TYPING_PAUSE, cx),
            _ => {}
        })
        .detach();
        self.lookup = Some(Lookup {
            col,
            fk,
            needle,
            values: vec![],
            loading: None,
        });
        self.load_lookup(Duration::ZERO, cx)
    }
    /// Asks for the values that match what is typed, once it has rested for a while. The values on
    /// screen stay until then.
    fn load_lookup(&mut self, pause: Duration, cx: &mut Context<Self>) {
        let (Some(view), Some(db)) = (&mut self.lookup, self.source.clone()) else {
            return;
        };
        let text = view.needle.read(cx).value().to_string();
        let fk = view.fk.clone();
        let runtime = self.runtime.clone();
        self.error = None;
        self.status = None;
        view.loading = Some(cx.spawn(async move |this, cx| {
            if !pause.is_zero() {
                cx.background_executor().timer(pause).await;
            }
            let result = runtime
                .run(async move { options(db, &fk, &text).await })
                .await
                .and_then(|r| r);
            let _ = this.update(cx, |s, cx| {
                let Some(view) = &mut s.lookup else {
                    return;
                };
                view.loading = None;
                match result {
                    Ok(rows) => view.values = rows,
                    Err(e) => {
                        view.values.clear();
                        s.error = Some(error_text(&e));
                    }
                }
                cx.notify()
            });
        }));
        cx.notify();
    }
    /// Puts the chosen value in the field and goes back to it.
    fn choose_reference(
        &mut self,
        col: usize,
        value: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(field) = self.fields.get(&col) {
            field.update(cx, |input, cx| input.set_value(value.clone(), w, cx));
            w.focus(field.read(cx).presentation().focus_handle(), cx);
            if value == self.page.text(self.row, col) {
                self.changes.remove(&(self.row, col));
            } else {
                self.changes.insert((self.row, col), value);
            }
        }
        self.find.hits = None;
        self.lookup = None;
        self.col = col;
        self.error = None;
        cx.notify();
    }
    pub(super) fn lookup_body(&self, cx: &Context<Self>) -> Div {
        let Some(view) = &self.lookup else {
            return div();
        };
        let col = view.col;
        let current = self
            .changes
            .get(&(self.row, col))
            .cloned()
            .unwrap_or_else(|| self.page.text(self.row, col));
        let mut options = column();
        for (i, (key, label)) in view.values.iter().enumerate() {
            let value = grid_edit_text(key);
            let chosen = value == current;
            options = options.child(
                choice_chip(("fk-value", i), chosen)
                    .h(px(37.))
                    .w_full()
                    .child(
                        div()
                            .w(px(180.))
                            .flex_shrink_0()
                            .truncate()
                            .child(short_value(key)),
                    )
                    .child(div().flex_1().truncate().child(label.clone()))
                    .when(chosen, |r| r.child(glyph(I::Check, 14.)))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.choose_reference(col, value.clone(), w, cx)
                    })),
            );
        }
        let count = view.values.len();
        let summary = if view.loading.is_some() {
            tr("加载中…").to_owned()
        } else if count == 0 {
            tr("没有匹配的记录").to_owned()
        } else if count >= MAX_OPTIONS {
            tf!(
                "仅显示前 {count} 个候选值，可输入内容缩小范围",
                "Only the first {count} candidates are shown. Type to narrow them down"
            )
        } else {
            tf!("{count} 个候选值", "Candidates: {count}")
        };
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                bar()
                    .child(
                        tool("fk-back", I::ArrowLeft, tr("返回")).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.lookup = None;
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
                bar().h(px(57.)).child(
                    div()
                        .flex_1()
                        .child(Input::new(&view.needle).aria_label(tr("筛选外键值"))),
                ),
            )
            .child(bar().h(px(33.)).bg(panel()).child(note(summary)))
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
