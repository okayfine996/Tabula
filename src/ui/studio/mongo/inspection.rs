//! Inspect server output without taking over the query editor or stage draft.
use super::*;
use crate::{
    i18n::{tf, tr},
    studio::mongo::{Sample, sample_pipeline},
};

pub(super) struct Inspection {
    index: usize,
    data: Rc<Sample>,
    previous: Option<FocusHandle>,
}

impl Studio {
    pub(in crate::ui::studio) fn close_inspection(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        let Some(view) = self.mongo.inspection.take() else {
            return false;
        };
        w.focus(view.previous.as_ref().unwrap_or(&self.focus), cx);
        self.error = None;
        cx.notify();
        true
    }

    pub(super) fn inspect_stage(&mut self, index: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.page != Page::Mongo {
            return;
        }
        let q = self.mongo.q.clone();
        let stages = match q.stages_through(index) {
            Ok(stages) => stages,
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        let db = self.source();
        let name = q.collection.clone();
        let previous = self
            .mongo
            .inspection
            .as_ref()
            .map_or_else(|| w.focused(cx), |v| v.previous.clone());
        w.focus(&self.focus, cx);
        self.run(
            tf!("读取至阶段 {}", "Read up to stage {}", index + 1),
            move |cancel| async move { sample_pipeline(&db, &name, stages, &cancel).await },
            move |s, data, cx| {
                if s.mongo.q != q || s.mongo.preview {
                    s.error = Some(tr("管道已更改，请重新预览").into());
                } else {
                    s.mongo.inspection = Some(Inspection {
                        index,
                        data: Rc::new(data),
                        previous,
                    });
                }
                cx.notify();
            },
            cx,
        );
    }

    fn step_button(&self, target: Option<usize>, back: bool, cx: &Context<Self>) -> Button {
        let (id, icon, label) = if back {
            ("inspect-prev", I::ChevronLeft, tr("前一启用阶段"))
        } else {
            ("inspect-next", I::ChevronRight, tr("后一启用阶段"))
        };
        icon_btn(id, icon, label)
            .disabled(target.is_none() || self.busy.is_some())
            .on_click(cx.listener(move |s, _, w, cx| {
                if let Some(i) = target {
                    s.inspect_stage(i, w, cx)
                }
            }))
    }

    pub(super) fn inspection_body(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let m = &self.mongo;
        let Some(view) = m.inspection.as_ref() else {
            return div();
        };
        let data = view.data.clone();
        let index = view.index;
        let stages = &m.q.stages;
        let mut active = stages
            .iter()
            .enumerate()
            .filter(|(_, s)| s.enabled)
            .map(|(i, _)| i);
        let prev = active.clone().rev().find(|i| *i < index);
        let next = active.find(|i| *i > index);
        let op = stages.get(index).map_or("", |s| s.op.as_str());
        let busy = self.busy.is_some();
        let copy = data.clone();
        let bar = toolbar()
            .child(
                tool("inspect-back", I::ArrowLeft, tr("返回管道"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.close_inspection(w, cx);
                    })),
            )
            .child(separator())
            .child(self.step_button(prev, true, cx))
            .child(
                div()
                    .font_semibold()
                    .child(format!("{} / {}  {op}", index + 1, stages.len())),
            )
            .child(self.step_button(next, false, cx))
            .child(cell(0., m.q.collection.clone()).text_color(muted()))
            .child(
                icon_btn("inspect-copy", I::Copy, tr("复制预览结果"))
                    .disabled(busy)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.write_to_clipboard(copy.json.clone().into())
                    })),
            )
            .child(
                icon_btn("inspect-reload", I::RefreshCw, tr("重新读取"))
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, w, cx| s.inspect_stage(index, w, cx))),
            );
        let summary = if data.more {
            tf!(
                "前 {} 条 · 结果已截取",
                "First {} · result cut off",
                data.count
            )
        } else {
            tf!("{} 条结果", "{} results", data.count)
        };
        let body = if data.count == 0 {
            blank(
                I::Braces,
                tr("此阶段没有结果"),
                tr("可返回上一阶段，检查筛选条件与字段名称。"),
            )
        } else {
            self.sql_preview(&data.json, w, cx)
        };
        column().size_full().child(bar).child(body).child(
            table_header()
                .child(cell(
                    0.,
                    tr("执行至所选阶段 · 已跳过停用阶段 · 最多 20 条或 1 MiB"),
                ))
                .child(caption(summary).text_color(ink())),
        )
    }
}
