//! Read-only Markdown snapshots. A snapshot never becomes a SQL tab or enters draft storage.
use super::{super::studio::host::dock, *};

struct Transcript {
    title: SharedString,
    text: Entity<EditorState>,
}

struct Close;

impl EventEmitter<Close> for Transcript {}
impl EventEmitter<PanelEvent> for Transcript {}

impl Focusable for Transcript {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.text.focus_handle(cx)
    }
}

impl DockBasePanel for Transcript {
    fn panel_name(&self) -> &'static str {
        "tabula_transcript"
    }
}

impl DockPanel for Transcript {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        row()
            .gap_1()
            .child(glyph(I::FileText, 14.).text_color(muted()))
            .child(
                div()
                    .max_w(rems(14.))
                    .truncate()
                    .child(format!("{}.md", self.title)),
            )
            .child(
                icon_btn(
                    "transcript-close",
                    I::X,
                    by_locale("关闭对话快照", "Close transcript"),
                )
                .xsmall()
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(Close);
                })),
            )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for Transcript {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = by_locale("对话快照 · 只读", "Transcript · Read only");
        column()
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .text_color(ink())
            .on_action(cx.listener(|_, _: &CloseQueryTab, _, cx| cx.emit(Close)))
            .on_action(|_: &ExecuteQuery, _, cx| cx.stop_propagation())
            .on_action(|_: &ExecuteAllQuery, _, cx| cx.stop_propagation())
            .on_action(|_: &CommitGridChanges, _, cx| cx.stop_propagation())
            .on_action(|_: &EditWithAi, _, cx| cx.stop_propagation())
            .child(
                row()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .border_b_1()
                    .border_color(line())
                    .child(glyph(I::LockKeyhole, 14.).text_color(muted()))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .text_sm()
                            .text_color(muted())
                            .child(label),
                    )
                    .child(
                        tool("transcript-copy", I::Copy, tr("复制对话为 Markdown")).on_click(
                            cx.listener(|s, _, _, cx| {
                                let text = s.text.read(cx).value().to_string();
                                cx.write_to_clipboard(text.into());
                            }),
                        ),
                    ),
            )
            .child(
                div().flex_1().min_h_0().px_3().py_2().child(
                    Editor::new(&self.text)
                        .readonly(true)
                        .aria_label(label)
                        .h_full()
                        .text_size(rems(0.86))
                        .line_height(relative(1.55)),
                ),
            )
    }
}

impl Workspace {
    pub(super) fn open_transcript(
        &mut self,
        source: &Entity<Agent>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = source.read(cx);
        if agent.entries.is_empty() {
            return;
        }
        let title = agent.thread_name();
        let contents = agent.markdown();
        let text = reader(contents, "markdown", w, cx);
        let panel = cx.new(|_| Transcript { title, text });
        cx.subscribe_in(&panel, w, |workspace, tab, _: &Close, w, cx| {
            if let Some(area) = &workspace.dock_area {
                area.update(cx, |area, cx| area.remove_panel(tab.clone(), w, cx));
            }
        })
        .detach();
        match dock::place(self, &panel, dock::Position::Tab, w, cx) {
            Ok(()) => w.focus(&panel.focus_handle(cx), cx),
            Err(error) => *self.notice.lock() = error_text(&error),
        }
    }
}
