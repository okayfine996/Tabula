//! One offline introduction per dashboard page, previewed with the page's filters.
use dbtools::charts::note::{Block, Note, Style as NoteStyle};

use super::*;
use crate::i18n::tr;

pub(super) struct Editor {
    input: Entity<TextareaState>,
    previous: Option<FocusHandle>,
}

fn styled(block: &Block) -> StyledText {
    let mut body = String::new();
    let mut highlights = Vec::with_capacity(block.spans.len());
    for (style, text) in &block.spans {
        let start = body.len();
        body.push_str(text);
        highlights.push((
            start..body.len(),
            HighlightStyle {
                font_weight: style.strong.then_some(FontWeight::SEMIBOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                background_color: style.code.then(|| selected().into()),
                color: style.code.then(|| accent().into()),
                ..Default::default()
            },
        ));
    }
    StyledText::new(body).with_highlights(highlights)
}

pub(super) fn render(note: &Note) -> Div {
    column()
        .w_full()
        .flex_shrink_0()
        .gap_1()
        .px_3()
        .py_2()
        .bg(paper())
        .rounded_lg()
        .border_1()
        .border_color(line())
        .children(note.blocks.iter().map(|block| {
            div()
                .w_full()
                .text_sm()
                .text_color(subtext())
                .when(block.style == NoteStyle::Heading, |b| {
                    b.text_base().font_semibold().text_color(ink())
                })
                .when(block.style == NoteStyle::Quote, |b| {
                    b.pl_2()
                        .border_l_2()
                        .border_color(accent())
                        .text_color(muted())
                })
                .when(block.style == NoteStyle::Code, |b| {
                    b.bg(panel()).rounded_md().p_2().font_family("monospace")
                })
                .child(styled(block))
        }))
}

impl Studio {
    pub(super) fn edit_board_note(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let c = &self.charts;
        if self.busy.is_some() || c.editing_controls() || c.presenting {
            return;
        }
        let Some(page) = c.current_page() else { return };
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .placeholder(tr("# 看板标题\n说明指标含义、范围和数据口径…"))
                .default_value(page.note.source().to_owned())
        });
        cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let previous = w.focused(cx);
        w.focus(input.read(cx).presentation().focus_handle(), cx);
        self.charts.controls.note = Some(Editor { input, previous });
        self.charts.deleting = None;
        self.error = None;
        self.message = None;
        cx.notify();
    }

    pub(super) fn close_board_note(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.charts.controls.note.take() {
            w.focus(draft.previous.as_ref().unwrap_or(&self.focus), cx);
            cx.notify();
        }
    }

    fn apply_note(&mut self, note: Note, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut page) = self.charts.current_page().cloned()
            && page.note.source() != note.source()
        {
            page.note = note;
            self.charts.controls.preview = Some(page);
        }
        self.close_board_note(w, cx);
    }

    pub(super) fn board_note_editor(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let result = Note::try_from(editor.input.read(cx).value().to_string());
        let preview = match &result {
            Ok(note) if note.is_empty() => caption(tr("内容为空时会移除说明")),
            Ok(note) => render(note),
            Err(e) => caption(e.to_string()).text_color(danger()),
        };
        column()
            .flex_1()
            .child(
                toolbar()
                    .child(heading(I::FileText, tr("看板说明")))
                    .child(div().flex_1())
                    .child(caption(tr("Markdown · 最多 24 行"))),
            )
            .child(scroll_body(
                column()
                    .p_4()
                    .gap_3()
                    .child(
                        Textarea::new(&editor.input)
                            .small()
                            .h(rems(9.))
                            .aria_label(tr("看板说明内容")),
                    )
                    .child(caption(tr(
                        "支持标题、列表、引用、粗体、斜体和代码。仅在本机排版，不加载图片和外链。"
                    )))
                    .child(heading(I::Eye, tr("预览")))
                    .child(preview),
            ))
            .child(
                footer()
                    .child(caption(tr("应用后，点「设为默认」保存到本机。")))
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-board-note")
                            .small()
                            .ghost()
                            .label(tr("取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.close_board_note(w, cx))),
                    )
                    .child(
                        action_btn("apply-board-note", I::Check, tr("应用"))
                            .disabled(result.is_err())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Ok(note) = &result {
                                    s.apply_note(note.clone(), w, cx);
                                }
                            })),
                    ),
            )
    }
}
