//! A field drag fills the existing relationship editor. Only its confirm
//! button changes the in-memory model. It never executes schema changes.
use super::*;
use crate::i18n::{tf, tr};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Field {
    owner: EntityId,
    sheet: Option<usize>,
    table: usize,
    column: usize,
    key: (String, String),
}

impl Render for Field {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        row()
            .rounded_md()
            .px_2()
            .py_1()
            .gap_2()
            .bg(paper())
            .border_1()
            .border_color(accent())
            .child(glyph(I::Link2, 14.).text_color(accent()))
            .child(
                div()
                    .max_w(rems(20.))
                    .truncate()
                    .text_sm()
                    .font_medium()
                    .text_color(ink())
                    .child(format!("{}.{}", self.key.0, self.key.1)),
            )
            .child(glyph(I::ArrowRight, 14.).text_color(muted()))
    }
}

impl Model {
    fn endpoint(&self, owner: EntityId, table: usize, column: usize) -> Option<Field> {
        let source = &self.doc.entities.get(table)?.table;
        let field = source.columns.get(column)?;
        Some(Field {
            owner,
            sheet: self.sheet,
            table,
            column,
            key: (source.name.clone(), field.name.clone()),
        })
    }
}

impl Studio {
    pub(super) fn diagram_field(
        &self,
        row: Div,
        table: usize,
        column: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(field) = column.and_then(|c| self.model.endpoint(cx.entity_id(), table, c)) else {
            return row.into_any_element();
        };
        let id = SharedString::from(format!("diagram-field-{}-{}", field.table, field.column));
        row.id(id)
            .cursor_grab()
            .hover(|v| v.bg(hover()).text_color(accent()))
            .on_drag(field.clone(), |start, _, _, cx| cx.new(|_| start.clone()))
            .drag_over::<Field>(|r, _, _, _| r.bg(selected()).text_color(accent()))
            .on_drop(cx.listener(move |s, source: &Field, _, cx| {
                cx.stop_propagation();
                s.begin_relationship(source, &field, cx);
            }))
            .into_any_element()
    }

    fn begin_relationship(&mut self, from: &Field, to: &Field, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.model_editing()
            || self.model.stage != Stage::Diagram
            || self.page != Page::Model
            || from == to
        {
            return;
        }
        for endpoint in [from, to] {
            let current = self
                .model
                .endpoint(cx.entity_id(), endpoint.table, endpoint.column);
            if current.as_ref() != Some(endpoint) {
                self.error = Some(tr("只能在同一图页内拖动字段创建关系。").to_owned());
                cx.notify();
                return;
            }
        }
        self.model.select(from.table);
        self.model.link_col = from.column;
        self.model.other = to.table;
        self.model.foreign = to.column;
        self.model_stage(Stage::Links, cx);
        self.message = Some(tf!(
            "{}.{} → {}.{} · 核对字段和删除规则后，点击「关联」加入模型。",
            "{}.{} → {}.{} · check the columns and the delete rule, then click Relate to add it \
             to the model.",
            from.key.0,
            from.key.1,
            to.key.0,
            to.key.1
        ));
        cx.notify();
    }
}
