//! Files and pictures that go with a question.
//!
//! The user chooses, drops or pastes them. They are read at once, so that the user sees what is
//! sent before sending it.
use std::path::PathBuf;

use dbtools::agent::{Attachment, Content, attach};
use gpui_kit::{ClipboardEntry, ExternalPaths, Image, ImageFormat, component::input::Paste, img};

use super::{
    super::ai_parts::{caption_text, full_text, reader},
    *,
};

/// More files than this at once are a mistake.
const MAX_AT_ONCE: usize = 20;

/// A file as the interface keeps it.
#[derive(Clone)]
pub(super) struct Added {
    pub(super) file: Attachment,
    shown: Option<Arc<Image>>,
}

/// What the user looks at before sending.
pub(super) enum Viewed {
    Text(Entity<EditorState>),
    Picture(Arc<Image>),
}

#[derive(Default)]
pub(super) struct Files {
    pub(super) added: Vec<Added>,
    /// How many are still being read.
    reading: usize,
    viewed: Option<(String, Viewed)>,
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
    pub(super) fn is_reading(&self) -> bool {
        self.reading > 0
    }

    pub(super) fn has_pictures(&self) -> bool {
        self.added.iter().any(|added| added.file.is_picture())
    }

    /// Takes the files for a question.
    pub(super) fn take(&mut self) -> Vec<Added> {
        self.viewed = None;
        std::mem::take(&mut self.added)
    }
}

impl Agent {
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
                    s.problem = Some(error_text(&error));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::ui) fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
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
        self.files.reading += 1;
        self.problem = None;
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let read = runtime.run_blocking(move || Ok(read())).await;
            let _ = this.update(cx, |s, cx| {
                s.files.reading = s.files.reading.saturating_sub(1);
                let problems = match read {
                    Ok(files) => s.accept_files(files),
                    Err(error) => vec![error_text(&error)],
                };
                if !problems.is_empty() {
                    s.problem = Some(problems.join("\n"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Adds what fits and returns why the others do not.
    pub(super) fn accept_files(&mut self, files: Vec<anyhow::Result<Attachment>>) -> Vec<String> {
        let mut problems = Vec::new();
        let added = self.files.added.iter().map(|added| added.file.clone());
        let mut all = added.collect::<Vec<_>>();
        for file in files {
            if let Err(error) = file.and_then(|file| attach(&mut all, file)) {
                problems.push(error_text(&error));
            }
        }
        let known = self.files.added.len();
        let new = all.into_iter().skip(known).map(Added::new);
        self.files.added.extend(new);
        problems
    }

    /// Takes pictures and files from the clipboard. Text goes into the question as usual.
    fn paste_files(&mut self, cx: &mut Context<Self>) {
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        // `text()` would also return the paths of copied files.
        let is_text = |entry: &ClipboardEntry| matches!(entry, ClipboardEntry::String(text) if !text.text().is_empty());
        if clipboard.entries().iter().any(is_text) {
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

    fn view_file(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let is_open = matches!(&self.files.viewed, Some((open, _)) if open == name);
        self.files.viewed = None;
        cx.notify();
        if is_open {
            return;
        }
        let mut added = self.files.added.iter();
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
        self.files.viewed = viewed.map(|viewed| (name.to_owned(), viewed));
    }

    fn drop_file(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let mut added = self.files.added.iter();
        if let Some(index) = added.position(|added| added.file.name() == name) {
            self.files.added.remove(index);
        }
        self.files.viewed = None;
        // The button that had the focus is gone.
        self.input.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    pub(super) fn with_dropped_files(&self, page: Div, cx: &Context<Self>) -> Div {
        page.drag_over::<ExternalPaths>(|style, _, _, _| style.bg(selected()))
            .on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| {
                s.attach_paths(paths.paths().to_vec(), cx);
            }))
            .capture_action(cx.listener(|s, _: &Paste, _, cx| s.paste_files(cx)))
    }

    pub(super) fn file_button(&self, cx: &Context<Self>) -> Button {
        tool("agent-attach", I::Paperclip, tr("附件"))
            .tooltip(tr("附加文本、CSV、JSON、SQL 文件或图片，也可以拖入或粘贴"))
            .on_click(cx.listener(|s, _, _, cx| s.choose_files(cx)))
    }

    /// The files of the next question, with what is sent of each.
    pub(super) fn file_list(&self, cx: &Context<Self>) -> Option<Div> {
        if self.files.added.is_empty() && !self.files.is_reading() {
            return None;
        }
        let rows = self.files.added.iter().map(|added| {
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
                .gap_2()
                .text_size(px(12.))
                .map(|line| match &added.shown {
                    Some(shown) => line.child(
                        img(shown.clone())
                            .size(rems(2.))
                            .rounded(px(4.))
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
        let viewed = self.files.viewed.as_ref().map(|(_, viewed)| match viewed {
            Viewed::Text(text) => {
                full_text("agent-file-text", tr("将发送的内容"), text).into_any_element()
            }
            Viewed::Picture(picture) => img(picture.clone())
                .w_full()
                .h(rems(16.))
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
        });
        Some(
            column()
                .gap_1()
                .children(rows)
                .when(self.files.is_reading(), |list| {
                    list.child(caption_text("agent-files-reading", tr("正在读取附件…")))
                })
                .children(viewed)
                .when(
                    self.files.added.iter().any(|one| !one.file.is_picture()),
                    |list| {
                        list.child(caption_text(
                            "agent-files-check",
                            tr("Tabula 只能发现常见写法的密码和密钥，请自行确认文件内容。"),
                        ))
                    },
                )
                .when(self.files.has_pictures(), |list| {
                    list.child(caption_text(
                        "agent-files-note",
                        tr("位置等附加信息已去除。Tabula \
                            无法检查图片中的密码、密钥或个人信息，请自行确认。"),
                    ))
                }),
        )
    }
}
