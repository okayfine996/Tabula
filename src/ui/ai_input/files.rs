//! Files and pictures that go with a question.
//!
//! The user chooses, drops or pastes them. They are read at once, so that the user sees what is
//! sent before sending it.
use std::path::PathBuf;

use dbtools::agent::{Attachment, Content, attach};
use gpui_kit::{
    ClipboardEntry, ExternalPaths, Image, ImageFormat,
    component::input::{Escape, Paste},
    img,
};

use super::{
    super::ai_parts::{caption_text, full_text, reader},
    *,
};

/// More files than this at once are a mistake.
const MAX_AT_ONCE: usize = 20;

/// A file as the interface keeps it.
#[derive(Clone)]
pub(in crate::ui) struct Added {
    pub(in crate::ui) file: Attachment,
    shown: Option<Arc<Image>>,
}

/// What the user looks at before sending.
pub(in crate::ui) enum Viewed {
    Text(Entity<EditorState>),
    Picture(Arc<Image>),
}

#[derive(Default)]
pub(in crate::ui) struct Files {
    pub(in crate::ui) added: Vec<Added>,
    /// How many are still being read.
    reading: usize,
    viewed: Option<Preview>,
    scroll: ScrollHandle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    File(String),
    Reference(SharedString),
}

struct Preview {
    name: String,
    source: Source,
    content: Viewed,
}

impl Added {
    fn new(file: Attachment) -> Self {
        let shown = match file.content() {
            Content::Text(_) => None,
            Content::Picture(picture) => {
                let format = match picture.media() {
                    "image/png" => ImageFormat::Png,
                    _ => ImageFormat::Jpeg,
                };
                let bytes = picture.bytes().to_vec();
                Some(Arc::new(Image::from_bytes(format, bytes)))
            }
        };
        Self { file, shown }
    }
}

impl Files {
    pub(in crate::ui) fn is_reading(&self) -> bool {
        self.reading > 0
    }

    pub(in crate::ui) fn has_pictures(&self) -> bool {
        self.added.iter().any(|added| added.file.is_picture())
    }

    /// Takes the files for a question.
    pub(in crate::ui) fn take(&mut self) -> Vec<Added> {
        self.viewed = None;
        std::mem::take(&mut self.added)
    }
}

pub(in crate::ui) trait Attach: Composer {
    fn choose_files(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr("附加到问题").into()),
        });
        cx.spawn(async move |this, cx| {
            let paths = receiver.await;
            let _ = this.update(cx, |s, cx| match paths {
                Ok(Ok(Some(paths))) => s.attach_paths(paths, cx),
                // The user has closed the window.
                Ok(Ok(None)) | Err(_) => {}
                Ok(Err(error)) => {
                    *s.problem() = Some(error_text(&error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.add_files(
            move || {
                let paths = paths.iter().take(MAX_AT_ONCE);
                paths.map(|path| Attachment::read(path)).collect()
            },
            cx,
        );
    }

    fn add_files(
        &mut self,
        read: impl FnOnce() -> Vec<anyhow::Result<Attachment>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_material() {
            return;
        }
        self.files_mut().reading += 1;
        *self.problem() = None;
        let runtime = self.runtime().clone();
        cx.spawn(async move |this, cx| {
            let read = runtime.run_blocking(move || Ok(read())).await;
            let _ = this.update(cx, |s, cx| {
                s.files_mut().reading = s.files().reading.saturating_sub(1);
                if !s.accepts_material() {
                    cx.notify();
                    return;
                }
                let problems = match read {
                    Ok(files) => s.accept_files(files),
                    Err(error) => vec![error_text(&error)],
                };
                if !problems.is_empty() {
                    *s.problem() = Some(problems.join("\n"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Adds what fits and returns why the others do not.
    fn accept_files(&mut self, files: Vec<anyhow::Result<Attachment>>) -> Vec<String> {
        let mut problems = Vec::new();
        let added = self.files().added.iter().map(|added| added.file.clone());
        let mut all = added.collect::<Vec<_>>();
        for file in files {
            if let Err(error) = file.and_then(|file| attach(&mut all, file)) {
                problems.push(error_text(&error));
            }
        }
        let known = self.files().added.len();
        let new = all.into_iter().skip(known).map(Added::new);
        self.files_mut().added.extend(new);
        if self.files().added.len() > known {
            self.show_attachments();
        }
        problems
    }

    /// Takes pictures, files and the SQL just copied from the editor. Other text goes into the
    /// question as usual.
    fn paste(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        // `text()` would also return the paths of copied files.
        let is_text = |entry: &ClipboardEntry| matches!(entry, ClipboardEntry::String(text) if !text.text().is_empty());
        if clipboard.entries().iter().any(is_text) {
            if let Some(text) = clipboard.text()
                && self.paste_editor_sql(&text, w, cx)
            {
                cx.stop_propagation();
            }
            return;
        }
        for entry in clipboard.into_entries() {
            match entry {
                ClipboardEntry::Image(image) => {
                    cx.stop_propagation();
                    let name = tr("粘贴的图片");
                    self.add_files(move || vec![Attachment::picture(name, image.bytes())], cx);
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    cx.stop_propagation();
                    self.attach_paths(paths.paths().to_vec(), cx);
                }
                ClipboardEntry::String(_) => {}
            }
        }
    }

    fn show_attachments(&mut self) {
        self.files_mut().viewed = None;
        self.files().scroll.scroll_to_bottom();
    }

    fn view_file(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let mut added = self.files().added.iter();
        let Some(added) = added.find(|added| added.file.name() == name) else {
            return;
        };
        let viewed = match (added.file.content(), &added.shown) {
            (Content::Text(excerpt), _) => Some(Viewed::Text(reader(
                excerpt.text().to_owned(),
                "text",
                w,
                cx,
            ))),
            (Content::Picture(_), Some(shown)) => Some(Viewed::Picture(shown.clone())),
            (Content::Picture(_), None) => None,
        };
        self.files_mut().viewed = viewed.map(|content| Preview {
            name: name.to_owned(),
            source: Source::File(name.to_owned()),
            content,
        });
        self.field().update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn previewing(&self, token: &SharedString) -> bool {
        matches!(self.files().viewed.as_ref().map(|p| &p.source), Some(Source::Reference(id)) if id == token)
    }

    fn view_reference(&mut self, id: &SharedString, w: &mut Window, cx: &mut Context<Self>) {
        if self.previewing(id) {
            self.close_preview(w, cx);
            return;
        }
        let Some((name, text, language)) = self.mentions().preview_text(id) else {
            return;
        };
        let title = name.to_owned();
        let text = reader(text.to_owned(), language, w, cx);
        self.files_mut().viewed = Some(Preview {
            name: title,
            source: Source::Reference(id.clone()),
            content: Viewed::Text(text),
        });
        self.field().update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn close_preview(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.files_mut().viewed = None;
        self.field().update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    /// A deleted token or a different draft must not leave private text on screen.
    fn check_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(Source::Reference(token)) = self.files().viewed.as_ref().map(|p| &p.source)
            && !self
                .field()
                .read(cx)
                .tokens()
                .iter()
                .any(|span| span.token().id() == token)
        {
            self.files_mut().viewed = None;
            cx.notify();
        }
    }

    fn with_preview_keys(&self, body: Div, cx: &Context<Self>) -> Div {
        if self.files().viewed.is_none()
            || self.mentions().is_open()
            || self.field().read(cx).is_composing()
        {
            return body;
        }
        body.capture_action(cx.listener(|s, _: &Escape, w, cx| {
            cx.stop_propagation();
            s.close_preview(w, cx);
        }))
        .capture_action(cx.listener(|s, _: &StopQuery, w, cx| {
            cx.stop_propagation();
            s.close_preview(w, cx);
        }))
    }

    /// Keep the review in place. Cycling never re-reads a file or the original
    /// query, and never navigates to an implicitly inferred database object.
    fn preview_navigation(&self, cx: &Context<Self>) -> Option<Div> {
        let current = &self.files().viewed.as_ref()?.source;
        let prompt = self.field().read(cx).content();
        let references = self
            .mentions()
            .marked(&prompt)
            .into_iter()
            .filter(|(id, _)| self.mentions().preview_text(id).is_some())
            .map(|(id, _)| Source::Reference(id.clone()));
        let files = self
            .files()
            .added
            .iter()
            .map(|f| Source::File(f.file.name().to_owned()));
        let choices = references.chain(files).collect::<Vec<_>>();
        let count = choices.len();
        if count < 2 {
            return None;
        }
        let index = choices.iter().position(|source| source == current)?;
        let position = index.saturating_add(1);
        let button = |id: &'static str, icon, label: &'static str, source: &Source| {
            let source = source.clone();
            icon_btn(id, icon, label).size_6().on_click(cx.listener(
                move |s, _, w, cx| match &source {
                    Source::Reference(id) => s.view_reference(id, w, cx),
                    Source::File(name) => s.view_file(name, w, cx),
                },
            ))
        };
        let previous = index.checked_sub(1).unwrap_or(count - 1);
        Some(
            row()
                .flex_shrink_0()
                .gap_1()
                .child(button(
                    "ai-preview-previous",
                    I::ChevronLeft,
                    by_locale("上一个引用或附件", "Previous reference or file"),
                    choices.get(previous)?,
                ))
                .child(caption_text(
                    "ai-preview-position",
                    format!("{position} / {count}"),
                ))
                .child(button(
                    "ai-preview-next",
                    I::ChevronRight,
                    by_locale("下一个引用或附件", "Next reference or file"),
                    choices.get(position % count)?,
                )),
        )
    }

    fn preview_block(&self, cx: &Context<Self>) -> Option<Div> {
        let preview = self.files().viewed.as_ref()?;
        let content = match &preview.content {
            Viewed::Text(text) => full_text("agent-file-text", tr("将发送的内容"), text)
                .h(rems(9.))
                .min_h_0()
                .flex_shrink(1.)
                .into_any_element(),
            Viewed::Picture(picture) => img(picture.clone())
                .w_full()
                .h(rems(10.))
                .min_h_0()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
        };
        Some(
            column()
                .min_w_0()
                .gap_1()
                .child(
                    row()
                        .gap_1()
                        .flex_shrink_0()
                        .child(glyph(I::Eye, 14.).text_color(muted()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(preview.name.clone()),
                        )
                        .children(self.preview_navigation(cx))
                        .child(
                            icon_btn(
                                "ai-close-context-preview",
                                I::X,
                                by_locale("关闭上下文预览", "Close context preview"),
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.close_preview(w, cx))),
                        ),
                )
                .child(content),
        )
    }

    fn drop_file(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let mut added = self.files().added.iter();
        if let Some(index) = added.position(|added| added.file.name() == name) {
            self.files_mut().added.remove(index);
        }
        self.files_mut().viewed = None;
        // The button that had the focus is gone.
        self.field().update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    fn with_dropped_files(&self, page: Div, cx: &Context<Self>) -> Div {
        page.drag_over::<ExternalPaths>(|style, _, _, _| style.bg(selected()))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| {
                s.attach_paths(paths.paths().to_vec(), cx);
            }))
            .capture_action(cx.listener(|s, _: &Paste, w, cx| s.paste(w, cx)))
    }

    /// A detail replaces the list instead of pushing the editor and Send out of
    /// the pane. Keep the list's scroll handle across a trip into the preview.
    fn context_area(&self, cx: &Context<Self>) -> Option<Div> {
        if let Some(preview) = self.preview_block(cx) {
            return Some(preview);
        }
        let references = self.attached(cx);
        let files = self.file_list(cx);
        if references.is_none() && files.is_none() {
            return None;
        }
        let scroll = &self.files().scroll;
        Some(
            column().max_h(rems(6.5)).child(
                column()
                    .id("ai-context-list")
                    .test_support()
                    .role(Role::Group)
                    .aria_label(by_locale("引用和附件", "References and files"))
                    .gap_1()
                    .pr_1()
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .vertical_scrollbar(scroll)
                    .children(references)
                    .children(files),
            ),
        )
    }

    /// The files of the next question, with what is sent of each.
    fn file_list(&self, cx: &Context<Self>) -> Option<Div> {
        if self.files().added.is_empty() && !self.files().is_reading() {
            return None;
        }
        let rows = self.files().added.iter().map(|added| {
            let name = added.file.name().to_owned();
            let summary = added.file.summary();
            let is_cut = matches!(added.file.content(), Content::Text(text) if text.is_cut());
            let (viewing, dropping) = (name.clone(), name.clone());
            let icon = if added.file.is_picture() {
                I::Image
            } else {
                I::FileText
            };
            row()
                .id(SharedString::from(format!("agent-file-{name}")))
                .test_support()
                .role(Role::Group)
                .aria_label(format!("{name} · {summary}"))
                .flex_shrink_0()
                .gap_2()
                .text_size(rems(0.75))
                .map(|line| match &added.shown {
                    Some(shown) => line.child(
                        img(shown.clone())
                            .size(rems(2.))
                            .rounded(rems(0.25))
                            .object_fit(ObjectFit::Cover),
                    ),
                    None => line.child(glyph(icon, 14.)),
                })
                .child(div().min_w_0().truncate().child(name.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(if is_cut { warning() } else { muted() })
                        .child(summary),
                )
                .child(
                    icon_btn(
                        SharedString::from(format!("agent-file-view-{name}")),
                        I::Eye,
                        tf!("查看“{name}”", "View “{name}”"),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.view_file(&viewing, w, cx))),
                )
                .child(
                    icon_btn(
                        SharedString::from(format!("agent-file-drop-{name}")),
                        I::X,
                        tf!("移除“{name}”", "Remove “{name}”"),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.drop_file(&dropping, w, cx))),
                )
        });
        Some(
            column()
                .gap_1()
                .flex_shrink_0()
                .children(rows)
                .when(self.files().is_reading(), |list| {
                    list.child(caption_text("agent-files-reading", tr("正在读取附件…")))
                })
                .when(
                    self.files().added.iter().any(|one| !one.file.is_picture()),
                    |list| {
                        list.child(caption_text(
                            "agent-files-check",
                            tr("Tabula 只能发现常见写法的密码和密钥，请自行确认文件内容。"),
                        ))
                    },
                )
                .when(self.files().has_pictures(), |list| {
                    list.child(caption_text(
                        "agent-files-note",
                        tr("位置等附加信息已去除。Tabula \
                            无法检查图片中的密码、密钥或个人信息，请自行确认。"),
                    ))
                }),
        )
    }
}
