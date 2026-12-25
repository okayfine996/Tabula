use dbtools::{
    library::{Library, Snapshot},
    mongo::{Book, Criterion, OPERATORS, Query, STAGES, Stage},
};

use super::*;
use crate::i18n::{by_locale, tf, tr};
mod design;
mod find;
pub(in crate::ui::studio) mod gridfs;
mod inspection;
mod pipeline;

pub(super) struct Mongo {
    design: design::Designer,
    library: Option<Snapshot<Book>>,
    q: Query,
    name: Entity<InputState>,
    path: Entity<InputState>,
    arg: Entity<InputState>,
    op: usize,
    text: bool,
    filter: Entity<InputState>,
    fields: Entity<InputState>,
    sort: Entity<InputState>,
    limit: Entity<InputState>,
    skip: Entity<InputState>,
    stage: usize,
    stage_editor: Option<Entity<EditorState>>,
    edited: Option<usize>,
    preview: bool,
    inspection: Option<inspection::Inspection>,
    store: bool,
    removing: Option<String>,
}
pub(super) fn field(state: &Entity<InputState>, label: &'static str, width: f32) -> Div {
    div()
        .when(width > 0., |b| b.w(px(width)).flex_shrink_0())
        .when(width <= 0., |b| b.min_w_0().flex_1())
        .child(text_field(state).aria_label(label))
}
pub(super) fn value(state: &Entity<InputState>, cx: &App) -> String {
    state.read(cx).value().to_string()
}
fn input_json(s: &str) -> String {
    serde_json::from_str::<serde_json::Value>(s)
        .ok()
        .and_then(|v| serde_json::to_string(&v).ok())
        .unwrap_or_else(|| s.into())
}
impl Mongo {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            library: None,
            design: design::Designer::default(),
            q: Query::new(String::new()),
            name: text_input(tr("本地查询名称"), "", w, cx),
            path: text_input(tr("字段路径，如 customer.city"), "", w, cx),
            arg: text_input(tr("比较值"), "", w, cx),
            op: 0,
            text: true,
            filter: text_input(r#"{"amount":{"$gte":100}}"#, "", w, cx),
            fields: text_input(r#"{"_id":0,"amount":1}"#, "", w, cx),
            sort: text_input(r#"{"amount":-1}"#, "", w, cx),
            limit: text_input("1–10000", "100", w, cx),
            skip: text_input("0", "0", w, cx),
            stage: 0,
            stage_editor: None,
            edited: None,
            preview: false,
            inspection: None,
            store: false,
            removing: None,
        }
    }
    fn query(&self, cx: &App) -> anyhow::Result<Query> {
        let mut q = self.q.clone();
        q.name = value(&self.name, cx).trim().to_owned();
        q.filter = value(&self.filter, cx);
        q.fields = value(&self.fields, cx);
        q.sort = value(&self.sort, cx);
        q.limit = value(&self.limit, cx)
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!(tr("返回条数需要正整数")))?;
        if !q.aggregate {
            q.skip = value(&self.skip, cx)
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!(tr("跳过行数需要非负整数")))?;
        }
        Ok(q)
    }
    fn set(&mut self, q: Query, w: &mut Window, cx: &mut Context<Studio>) {
        for (input, text) in [
            (&self.name, q.name.to_owned()),
            (&self.filter, q.filter.clone()),
            (&self.fields, q.fields.clone()),
            (&self.sort, q.sort.clone()),
            (&self.limit, q.limit.to_string()),
            (&self.skip, q.skip.to_string()),
            (&self.path, String::new()),
            (&self.arg, String::new()),
        ] {
            input.update(cx, |i, cx| i.set_value(text, w, cx));
        }
        self.op = 0;
        self.text = true;
        self.q = q;
        self.stage = 0;
        self.edited = None;
        self.stage_editor = None;
        self.preview = false;
        self.inspection = None;
        self.store = false;
        self.removing = None;
    }
}
impl Studio {
    pub(super) fn init_mongo(&mut self, cx: &mut Context<Self>) {
        if self.mongo.q.collection.is_empty() {
            self.mongo.q.collection = self.table.clone();
        }
        if self.mongo.library.is_none() {
            let cfg = self.active.config.clone();
            self.run(
                tr("打开本地查询"),
                move |_| async move { Library::scoped("pipelines.json", &cfg)?.load::<Book>() },
                |s, b, _| s.mongo.library = Some(b),
                cx,
            );
        }
    }
    fn save_pipeline(&mut self, remove: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(mut book) = self.mongo.library.clone() else {
            return;
        };
        let cfg = self.active.config.clone();
        let name = value(&self.mongo.name, cx).trim().to_owned();
        if name.is_empty() {
            self.error = Some(tr("请输入查询名称").into());
            cx.notify();
            return;
        }
        book.data.queries.retain(|q| q.name != name);
        if !remove {
            let q = self.mongo.query(cx).and_then(|q| {
                q.command()?;
                Ok(q)
            });
            match q {
                Err(e) => {
                    self.error = Some(error_text(&e));
                    cx.notify();
                    return;
                }
                Ok(q) => book.data.queries.insert(0, q),
            }
        }
        self.writing = true;
        self.run(
            tr("正在更新本地查询"),
            move |_| async move { Library::scoped("pipelines.json", &cfg)?.save(book) },
            move |s, b, _| {
                s.mongo.library = Some(b);
                s.mongo.store = false;
                s.mongo.removing = None;
                s.message = Some(if remove {
                    tf!("已移除 · {name}", "Removed · {name}")
                } else {
                    tf!("已保存到本机 · {name}", "Saved on this computer · {name}")
                });
            },
            cx,
        )
    }
    fn mongo_bar(&self, compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.mongo;
        let q = &m.q;
        let mut lists = vec![tr("新建查询").to_owned()];
        if let Some(b) = &m.library {
            lists.extend(b.data.queries.iter().map(|q| q.name.clone()))
        }
        // The English labels do not fit a narrow page.
        let tight = self.half_width() || compact && by_locale(false, true);
        let mut bar = wrapping_toolbar()
            .gap_1()
            .child(choice(
                "query-coll",
                if compact { 130. } else { 202. },
                if q.collection.is_empty() {
                    tr("选择集合").to_owned()
                } else {
                    q.collection.clone()
                },
                self.objects.clone(),
                cx,
                |s, i, _, _| {
                    s.mongo.q.collection = s.objects[i].clone();
                    s.mongo.preview = false;
                    s.error = None;
                },
            ))
            .child(separator());
        for (i, label) in [tr("查找"), tr("聚合管道")].into_iter().enumerate() {
            bar = bar.child(
                choice_chip(("mongo-tab", i), !m.preview && q.aggregate == (i == 1))
                    .child(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.mongo.q.aggregate = i == 1;
                        s.mongo.preview = false;
                        s.error = None;
                        s.message = None;
                        cx.notify()
                    })),
            );
        }
        bar.child(
            choice_chip("mongo-show", m.preview)
                .child(tr("命令"))
                .on_click(cx.listener(|s, _, _, cx| {
                    s.mongo.preview = true;
                    s.error = None;
                    cx.notify()
                })),
        )
        .child(
            compact_tool(
                "mongo-schema-validator",
                I::ShieldCheck,
                tr("校验规则…"),
                tight,
            )
            .disabled(
                q.collection.is_empty()
                    || self.busy.is_some()
                    || self.views.contains(&q.collection),
            )
            .on_click(cx.listener(|s, _, w, cx| s.design_validation(w, cx))),
        )
        .child(div().flex_1())
        .child(
            row()
                .gap_1()
                .child(choice(
                    "mongo-saved",
                    if compact { by_locale(108., 126.) } else { 144. },
                    tr("本地查询"),
                    lists,
                    cx,
                    |s, i, w, cx| {
                        let q = if i == 0 {
                            Some(Query::new(s.mongo.q.collection.clone()))
                        } else {
                            s.mongo
                                .library
                                .as_ref()
                                .and_then(|b| b.data.queries.get(i - 1))
                                .cloned()
                        };
                        if let Some(q) = q {
                            s.mongo.set(q, w, cx);
                            s.error = None;
                            s.message = None
                        }
                    },
                ))
                .child(
                    compact_tool("mongo-save", I::Save, tr("保存"), tight)
                        .disabled(m.library.is_none())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.mongo.store = !s.mongo.store;
                            s.mongo.removing = None;
                            s.message = None;
                            cx.notify()
                        })),
                ),
        )
    }
    pub(super) fn mongo_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.mongo.inspection.is_some() {
            return self.inspection_body(w, cx);
        }
        let mut out = column().size_full().child(self.mongo_bar(compact, cx));
        let m = &self.mongo;
        if m.store {
            let current = value(&m.name, cx);
            let exists = m
                .library
                .as_ref()
                .is_some_and(|b| b.data.queries.iter().any(|q| q.name == current.trim()));
            out = out.child(
                toolbar()
                    .child(field(&m.name, tr("本地查询名称"), 0.))
                    .when(exists, |b| {
                        b.child(
                            tool(
                                "pipeline-remove",
                                I::Trash,
                                if m.removing.as_deref() == Some(current.trim()) {
                                    tr("确认移除")
                                } else {
                                    tr("移除")
                                },
                            )
                            .on_click(cx.listener(|s, _, _, cx| {
                                let current = value(&s.mongo.name, cx);
                                if s.mongo.removing.as_deref() == Some(current.trim()) {
                                    s.save_pipeline(true, cx)
                                } else {
                                    s.mongo.removing = Some(current.trim().to_owned());
                                    cx.notify()
                                }
                            })),
                        )
                    })
                    .child(
                        action_btn(
                            "save-pipeline",
                            I::Save,
                            if exists {
                                tr("更新查询")
                            } else {
                                tr("保存查询")
                            },
                        )
                        .disabled(current.trim().is_empty())
                        .on_click(cx.listener(|s, _, _, cx| s.save_pipeline(false, cx))),
                    )
                    .child(icon_btn("close-pipeline-save", I::X, tr("关闭")).on_click(
                        cx.listener(|s, _, _, cx| {
                            s.mongo.store = false;
                            cx.notify()
                        }),
                    )),
            );
        }
        if m.preview {
            let command = m.query(cx).and_then(|q| q.json());
            return match command {
                Ok(json) => out
                    .child(self.sql_preview(&json, w, cx))
                    .child(self.sql_actions(Some(json), "query.json", cx)),
                Err(e) => out.child(blank(I::Braces, tr("命令尚未就绪"), &error_text(&e))),
            };
        }
        let aggregate = m.q.aggregate;
        let narrow = self.narrow_pane();
        let footer = footer()
            .child(
                compact_tool(
                    "job-aggregate",
                    I::Clock,
                    tr("加入批处理"),
                    narrow || compact && by_locale(false, true),
                )
                .disabled(self.busy.is_some() || m.q.collection.is_empty())
                .on_click(cx.listener(|s, _, w, cx| {
                    match s.mongo.query(cx).and_then(|q| q.json()) {
                        Ok(sql) => s.add_job_action(
                            dbtools::jobs::Action::Query {
                                sql,
                                format: dbtools::jobs::Format::Stream(
                                    crate::export::StreamFormat::Json,
                                ),
                            },
                            w,
                            cx,
                        ),
                        Err(e) => {
                            s.error = Some(error_text(&e));
                            cx.notify();
                        }
                    }
                })),
            )
            .when(!aggregate, |r| {
                r.child(
                    compact_tool("as-stages", I::Workflow, tr("转为管道"), self.half_width())
                        .on_click(cx.listener(|s, _, w, cx| s.convert_find(w, cx))),
                )
            })
            .when(aggregate, |r| {
                r.child(
                    compact_tool(
                        "mongo-save-view",
                        I::Layers,
                        tr("创建视图…"),
                        self.half_width(),
                    )
                    .tooltip(tr("使用启用的阶段创建视图，不包含自动追加的结果上限"))
                    .disabled(
                        self.busy.is_some()
                            || self.active.config.read_only
                            || m.q.collection.is_empty()
                            || !m.q.stages.iter().any(|s| s.enabled)
                            || self.views.contains(&m.q.collection),
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.design_pipeline_view(w, cx))),
                )
            })
            .child(div().flex_1())
            .when(!aggregate, |r| {
                r.child(caption(tr("跳过"))).child(field(
                    &m.skip,
                    tr("跳过文档数"),
                    if narrow { 50. } else { 64. },
                ))
            })
            .child(caption(by_locale(tr("返回"), "Limit")))
            .child(field(
                &m.limit,
                tr("最多返回"),
                if narrow { 56. } else { 72. },
            ))
            .child(
                action_btn(
                    "run-mongo",
                    I::Play,
                    if aggregate {
                        tr("运行管道")
                    } else {
                        tr("运行查询")
                    },
                )
                .disabled(self.busy.is_some() || m.q.collection.is_empty())
                .on_click(cx.listener(|s, _, w, cx| {
                    match s.mongo.query(cx).and_then(|q| q.json()) {
                        Ok(json) => s.to_editor(json, true, w, cx),
                        Err(e) => {
                            s.error = Some(error_text(&e));
                            cx.notify()
                        }
                    }
                })),
            );
        if aggregate {
            out = out.child(self.pipeline_body(compact, w, cx))
        } else {
            out = out.child(self.find_body(compact, cx))
        }
        out.child(footer)
    }
}
