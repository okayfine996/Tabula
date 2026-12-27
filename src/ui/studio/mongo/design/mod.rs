//! MongoDB collection design has its own draft and returns from a read-only
//! sample or a command review without destroying the editor state.
use anyhow::{Result, ensure};
use gpui_kit::component::Selectable as _;
use mongodb::bson::Bson;

use super::*;
use crate::{
    engine::mongodb::driver::value_json,
    i18n::{tf, tr},
    studio::mongo::{
        Sample,
        design::{
            ACTIONS, Catalog, Change, Effect, Index, IndexAction, IndexDraft, LEVELS,
            pipeline_json, validation_preview, view_pipeline,
        },
        editor_json, sample_pipeline,
    },
};

mod indexes;
mod review;
mod schema;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Index,
    Validator,
    View,
}

#[derive(Default)]
pub(super) struct Designer {
    name: String,
    tab: Tab,
    catalog: Option<Rc<Catalog>>,
    selected: Option<String>,
    form: Option<indexes::Form>,
    expires: Option<Entity<InputState>>,
    rule: Option<schema::Rule>,
    view: Option<schema::View>,
    initial_pipeline: Option<String>,
    detail: Option<review::Detail>,
}

impl Designer {
    fn new(name: String, tab: Tab) -> Self {
        Self {
            name,
            tab,
            ..Self::default()
        }
    }
    fn selected(&self) -> Option<&Index> {
        let items = &self.catalog.as_ref()?.indexes;
        self.selected
            .as_ref()
            .and_then(|s| items.iter().find(|i| i.name == *s))
            .or_else(|| items.first())
    }
}

fn editor(text: String, w: &mut Window, cx: &mut Context<Studio>) -> Entity<EditorState> {
    cx.new(|cx| {
        EditorState::new(w, cx)
            .language("json")
            .searchable(true)
            .default_value(text)
    })
}

fn editor_body(input: &Entity<EditorState>, label: &'static str, blocked: bool) -> Div {
    div().flex_1().min_h_0().p_2().child(
        Editor::new(input)
            .appearance(false)
            .bordered(false)
            .readonly(blocked)
            .h(relative(1.))
            .aria_label(label)
            .text_sm()
            .line_height(relative(1.6)),
    )
}

impl Studio {
    pub(in crate::ui::studio) fn design_collection(
        &mut self,
        name: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_mongo_design(Designer::new(name, Tab::Index), w, cx);
    }

    pub(super) fn design_validation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_mongo_design(
            Designer::new(self.mongo.q.collection.clone(), Tab::Validator),
            w,
            cx,
        );
    }

    pub(super) fn design_pipeline_view(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.mongo.q.enabled_pipeline().and_then(pipeline_json) {
            Ok(pipeline) => {
                let mut d = Designer::new(self.mongo.q.collection.clone(), Tab::View);
                d.initial_pipeline = Some(pipeline);
                self.open_mongo_design(d, w, cx);
            }
            Err(error) => {
                self.error = Some(error_text(&error));
                cx.notify();
            }
        }
    }

    fn open_mongo_design(&mut self, d: Designer, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.mongo.design = d;
        self.change_page(Page::MongoDesign, w, cx);
    }

    pub(in crate::ui::studio) fn init_design(&mut self, cx: &mut Context<Self>) {
        if self.mongo.design.catalog.is_some() || self.busy.is_some() {
            return;
        }
        if self.mongo.design.name.is_empty() {
            self.mongo.design.name = self.table.clone();
        }
        if !self.mongo.design.name.is_empty() {
            self.read_design(None, cx);
        }
    }

    fn read_design(&mut self, message: Option<String>, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let db = self.source();
        let name = self.mongo.design.name.clone();
        let feedback = message.clone();
        self.run(
            tr("读取集合定义"),
            move |cancel| async move {
                Catalog::load(&db, &name, &cancel).await.with_context(|| {
                    feedback.map_or_else(
                        || tr("读取集合定义失败").to_owned(),
                        |ok| {
                            tf!(
                                "{ok}。重新读取定义失败，请刷新",
                                "{ok}. Could not read the definition again. Refresh"
                            )
                        },
                    )
                })
            },
            move |s, c, cx| {
                let d = &mut s.mongo.design;
                if c.view {
                    d.tab = Tab::View;
                    s.views.insert(c.name.clone());
                } else {
                    s.views.remove(&c.name);
                }
                d.catalog = Some(Rc::new(c));
                s.message = message;
                cx.notify();
            },
            cx,
        );
    }

    fn select_definition(&mut self, name: String, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.mongo.design = Designer::new(name, self.mongo.design.tab);
        self.read_design(None, cx);
    }

    fn design_bar(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.mongo.design;
        let view = d.catalog.as_ref().is_some_and(|c| c.view);
        let narrow = self.narrow_pane();
        let reload = icon_btn("design-reload", I::RefreshCw, tr("放弃草稿，重新读取定义"))
            .disabled(self.busy.is_some() || d.name.is_empty())
            .on_click(
                cx.listener(|s, _, _, cx| s.select_definition(s.mongo.design.name.clone(), cx)),
            );
        let bar = self.page_toolbar().gap_1().child(choice(
            "design-collection",
            if narrow {
                // The name takes the first line and the tabs go below it.
                340.
            } else if compact {
                154.
            } else {
                212.
            },
            if d.name.is_empty() {
                tr("选择集合或视图").into()
            } else {
                d.name.clone()
            },
            self.objects.clone(),
            cx,
            |s, i, _, cx| {
                if let Some(name) = s.objects.get(i).cloned() {
                    s.select_definition(name, cx)
                }
            },
        ));
        let (mut bar, last) = if narrow {
            (bar.child(reload), None)
        } else {
            (bar.child(separator()), Some(reload))
        };
        for (tab, id, label) in [
            (
                Tab::Index,
                "design-indexes",
                by_locale(tr("索引"), "Indexes"),
            ),
            (Tab::Validator, "design-validator", tr("校验规则")),
            (Tab::View, "design-view", tr("视图")),
        ] {
            let current = d.tab == tab;
            bar = bar.child(
                Button::new(id)
                    .small()
                    .ghost()
                    .label(label)
                    .selected(current)
                    .toggled(current)
                    .disabled(
                        self.busy.is_some() || d.catalog.is_none() || (view && tab != Tab::View),
                    )
                    .when(current, |b| b.bg(selected()).text_color(accent()))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.mongo.design.tab = tab;
                        s.error = None;
                        s.message = None;
                        cx.notify();
                    })),
            );
        }
        bar.child(div().flex_1()).children(last)
    }

    pub(in crate::ui::studio) fn design_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.mongo.design.detail.is_some() {
            return self.design_detail(w, cx);
        }
        let outer = column().size_full().child(self.design_bar(compact, cx));
        let d = &self.mongo.design;
        let Some(catalog) = d.catalog.clone() else {
            let (title, help) = if self.busy.is_some() {
                (tr("正在读取定义"), tr("等待服务器返回集合与索引信息。"))
            } else if d.name.is_empty() {
                (tr("没有可设计的集合"), tr("先在文档与结构中新建集合。"))
            } else {
                (
                    tr("未读取到集合定义"),
                    tr("请核对当前连接、权限和集合名称后刷新。"),
                )
            };
            return outer.child(blank(I::Layers, title, help));
        };
        let content = match d.tab {
            Tab::Index => self.index_design(&catalog, compact, w, cx),
            Tab::Validator => self.validator_design(&catalog, w, cx),
            Tab::View => self.view_design(&catalog, w, cx),
        };
        outer.child(content)
    }

    fn design_locked(&self) -> bool {
        self.active.config.read_only || self.busy.is_some()
    }
}
