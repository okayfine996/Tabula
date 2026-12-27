//! Changes the matching fields of several entities at once.
use dbtools::model::{FieldChange, FieldFilter};

use super::*;
use crate::i18n::{tf, tr};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    All,
    Sheet,
    Current,
}

impl Scope {
    const ALL: [Self; 3] = [Self::All, Self::Sheet, Self::Current];

    fn label(self) -> &'static str {
        match self {
            Self::All => tr("全部实体"),
            Self::Sheet => tr("当前图页"),
            Self::Current => tr("当前实体"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Type,
    NotNull,
    Nullable,
    Default,
    Comment,
    Rename,
    Add,
    Remove,
}

impl Action {
    const ALL: [Self; 8] = [
        Self::Type,
        Self::NotNull,
        Self::Nullable,
        Self::Default,
        Self::Comment,
        Self::Rename,
        Self::Add,
        Self::Remove,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Type => tr("修改类型"),
            Self::NotNull => tr("设为非空"),
            Self::Nullable => tr("设为可空"),
            Self::Default => tr("设置默认值"),
            Self::Comment => tr("设置注释"),
            Self::Rename => tr("替换名称"),
            Self::Add => tr("添加字段"),
            Self::Remove => tr("移除字段"),
        }
    }

    /// The labels of the inputs that the action uses.
    fn inputs(self) -> (Option<&'static str>, Option<&'static str>) {
        match self {
            Self::Type => (Some(tr("新类型")), None),
            Self::Default => (Some(tr("默认值（留空则清除）")), None),
            Self::Comment => (Some(tr("注释（留空则清除）")), None),
            Self::Rename => (Some(tr("查找文字")), Some(tr("替换为（可留空）"))),
            Self::Add => (Some(tr("字段名称")), Some(tr("字段类型"))),
            Self::NotNull | Self::Nullable | Self::Remove => (None, None),
        }
    }
}

pub(super) struct Bulk {
    scope: Scope,
    action: Action,
    name: Entity<InputState>,
    data_type: Entity<InputState>,
    first: Entity<InputState>,
    second: Entity<InputState>,
}

impl Bulk {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let bulk = Self {
            scope: Scope::All,
            action: Action::Type,
            name: text_input(tr("字段名，* 代表任意文字"), "", w, cx),
            data_type: text_input(tr("原类型，可留空"), "", w, cx),
            first: text_input("", "", w, cx),
            second: text_input("", "", w, cx),
        };
        // The button shows how many fields match.
        for input in [&bulk.name, &bulk.data_type] {
            cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
        bulk
    }
}

impl Studio {
    /// `None` when the scope has no entity, because an empty list would mean all of them.
    fn bulk_filter(&self, cx: &App) -> Option<FieldFilter> {
        let m = &self.model;
        let name = |i: usize| m.doc.entities.get(i).map(|e| e.table.name.clone());
        let entities = match m.bulk.scope {
            Scope::All => vec![],
            Scope::Sheet => m.page().map(|p| p.entities.clone()).unwrap_or_default(),
            Scope::Current => name(m.current).into_iter().collect::<Vec<_>>(),
        };
        if m.bulk.scope != Scope::All && entities.is_empty() {
            return None;
        }
        let adding = m.bulk.action == Action::Add;
        let text = |input: &Entity<InputState>| match adding {
            true => String::new(),
            false => input.read(cx).value().trim().to_owned(),
        };
        Some(FieldFilter {
            entities,
            name: text(&m.bulk.name),
            data_type: text(&m.bulk.data_type),
        })
    }

    fn apply_bulk(&mut self, cx: &mut Context<Self>) {
        let Some(filter) = self.bulk_filter(cx) else {
            return;
        };
        let bulk = &self.model.bulk;
        let first = bulk.first.read(cx).value().trim().to_owned();
        let second = bulk.second.read(cx).value().trim().to_owned();
        let optional = (!first.is_empty()).then(|| first.clone());
        let change = match bulk.action {
            Action::Type => FieldChange::Type(first),
            Action::NotNull => FieldChange::Nullable(false),
            Action::Nullable => FieldChange::Nullable(true),
            Action::Default => FieldChange::Default(optional),
            Action::Comment => FieldChange::Comment(optional),
            Action::Rename => FieldChange::Rename {
                find: first,
                replace: second,
            },
            Action::Add => FieldChange::Add(model::column(first, second, false, true)),
            Action::Remove => FieldChange::Remove,
        };
        let mut changed = 0;
        let done = self.revise(
            |doc| {
                changed = doc.change_fields(&filter, &change)?;
                anyhow::ensure!(changed > 0, tr("没有需要修改的字段"));
                Ok(())
            },
            cx,
        );
        if done {
            self.model.select(self.model.current);
            self.message = Some(tf!(
                "已修改 {changed} 个字段，可撤销",
                "Columns changed: {changed}. You can undo this"
            ));
        }
    }

    pub(super) fn model_bulk_fields(&self, cx: &Context<Self>) -> Div {
        let bulk = &self.model.bulk;
        let adding = bulk.action == Action::Add;
        let filter = self.bulk_filter(cx);
        let count = match &filter {
            None => 0,
            Some(filter) if adding && filter.entities.is_empty() => self.model.doc.entities.len(),
            Some(filter) if adding => filter.entities.len(),
            Some(filter) => self.model.doc.matching_fields(filter).len(),
        };
        let label = match bulk.action {
            Action::Add => tf!("添加到 {count} 个实体", "Add to {count} entities"),
            Action::Remove => tf!("移除 {count} 个字段", "Remove {count} columns"),
            _ => tf!("应用到 {count} 个字段", "Apply to {count} columns"),
        };
        let (first, second) = bulk.action.inputs();
        let field = |label: &'static str, control: AnyElement| {
            column()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(caption(label))
                .child(control)
        };
        let text = |label: &'static str, state: &Entity<InputState>| {
            field(
                label,
                Input::new(state)
                    .small()
                    .aria_label(label)
                    .into_any_element(),
            )
        };
        // Without a selected page, the diagram shows every entity.
        let has_page = self.model.page().is_some();
        let choices = Scope::ALL
            .into_iter()
            .filter(|scope| has_page || *scope != Scope::Sheet)
            .collect::<Vec<_>>();
        let scopes = choice(
            "bulk-field-scope",
            120.,
            bulk.scope.label(),
            names(&choices, Scope::label),
            cx,
            move |s, i, _, _| {
                if let Some(scope) = choices.get(i) {
                    s.model.bulk.scope = *scope;
                }
            },
        );
        let actions = choice(
            "bulk-field-action",
            120.,
            bulk.action.label(),
            names(&Action::ALL, Action::label),
            cx,
            |s, i, w, cx| {
                let Some(action) = Action::ALL.get(i) else {
                    return;
                };
                s.model.bulk.action = *action;
                // A value typed for one action means something else in the next.
                for input in [&s.model.bulk.first, &s.model.bulk.second] {
                    input.update(cx, |input, cx| input.set_value("", w, cx));
                }
            },
        );
        section()
            .child(heading(I::ListChecks, tr("批量改字段")))
            .child(
                row()
                    .gap_2()
                    .items_end()
                    .child(field(tr("范围"), scopes).flex_none())
                    .when(!adding, |r| {
                        r.child(text(tr("字段名"), &bulk.name))
                            .child(text(tr("原类型"), &bulk.data_type))
                    }),
            )
            .child(
                row()
                    .gap_2()
                    .items_end()
                    .child(field(tr("操作"), actions).flex_none())
                    .children(first.map(|label| text(label, &bulk.first)))
                    .children(second.map(|label| text(label, &bulk.second)))
                    .child(
                        tool("apply-bulk-fields", I::Check, label)
                            .disabled(count == 0)
                            .on_click(cx.listener(|s, _, _, cx| s.apply_bulk(cx))),
                    ),
            )
    }
}
