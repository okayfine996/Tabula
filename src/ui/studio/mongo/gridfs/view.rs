//! The file list and the selected revision share a stable layout across pages.
use gpui_kit::component::Selectable as _;

use super::*;
use crate::i18n::{tf, tr};

fn descriptor(label: &'static str, text: String) -> Div {
    row()
        .gap_3()
        .child(div().w_20().child(caption(label)))
        .child(div().flex_1().min_w_0().truncate().child(text))
}

impl Studio {
    fn bucket_picker(&self, cx: &Context<Self>) -> AnyElement {
        let mut buckets = BTreeSet::from(["fs".to_owned()]);
        buckets.extend(
            self.objects
                .iter()
                .filter_map(|x| x.strip_suffix(".files"))
                .filter(|x| Bucket::try_from(*x).is_ok())
                .map(str::to_owned),
        );
        let weak = cx.weak_entity();
        icon_btn("gridfs-buckets", I::ChevronDown, tr("选择存储桶"))
            .disabled(self.busy.is_some())
            .dropdown_menu(move |menu, w, _| {
                let mut menu = menu
                    .min_w(w.rem_size() * 10.)
                    .max_h(w.rem_size() * 16.)
                    .scrollable(true);
                for name in &buckets {
                    let name = name.clone();
                    let owner = weak.clone();
                    menu =
                        menu.item(PopupMenuItem::new(name.clone()).on_click(move |_, w, app| {
                            let _ = owner.update(app, |s, cx| {
                                if s.busy.is_none() && s.page == Page::GridFs {
                                    s.gridfs
                                        .bucket
                                        .update(cx, |t, cx| t.set_value(name.clone(), w, cx));
                                    s.load_files(0, cx);
                                }
                            });
                        }));
                }
                menu
            })
            .into_any_element()
    }

    fn file_toolbar(&self, compact: bool, cx: &Context<Self>) -> Div {
        let files = &self.gridfs;
        let busy = self.busy.is_some();
        let loaded = files.snapshot(cx).is_some();
        // In a narrow pane the filter starts the second line, with the commands beside it.
        let filter_width = if self.narrow_pane() { 200. } else { 0. };
        self.page_toolbar()
            .child(caption(tr("存储桶")))
            .child(
                div().w(rems(if compact { 7. } else { 10. })).child(
                    text_field(&files.bucket)
                        .aria_label(tr("GridFS 存储桶"))
                        .disabled(busy),
                ),
            )
            .child(self.bucket_picker(cx))
            .child(
                div().flex_1().min_w(px(filter_width)).child(
                    text_field(&files.query)
                        .aria_label(tr("文件名筛选"))
                        .disabled(busy),
                ),
            )
            .child(
                compact_tool(
                    "gridfs-open",
                    if loaded { I::RefreshCw } else { I::Search },
                    if loaded { tr("刷新") } else { tr("查询") },
                    self.half_width(),
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| s.load_files(0, cx))),
            )
            .child(
                action_btn("gridfs-upload", I::FileUp, tr("上传…"))
                    .disabled(!loaded || busy || self.active.config.read_only)
                    .tooltip(if self.active.config.read_only {
                        tr("只读连接不能上传文件")
                    } else {
                        tr("向当前存储桶上传新版本")
                    })
                    .on_click(cx.listener(|s, _, w, cx| s.choose_upload(w, cx))),
            )
    }

    fn revision_row(
        &self,
        file: &Version,
        selected_row: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> Button {
        let id = file.id();
        let title = tf!(
            "{} · {} 字节 · {}",
            "{} · {} bytes · {}",
            file.name(),
            file.size(),
            id
        );
        let date = file.date();
        let narrow = self.narrow_pane();
        let text = row()
            .w_full()
            .gap_2()
            .child(glyph(I::FileText, 15.).text_color(if selected_row {
                accent()
            } else {
                muted()
            }))
            .child(if narrow {
                stacked(file.name().to_owned(), date.clone()).text_left()
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(file.name().to_owned())
            })
            .child(div().w_24().text_right().child(byte_label(file.size())))
            .when(!compact, |r| {
                r.child(div().w_16().text_right().child(file.chunks().to_string()))
            })
            .when(!narrow, |r| {
                r.child(
                    div()
                        .w(rems(11.))
                        .text_right()
                        .text_color(subtext())
                        .child(date),
                )
            });
        Button::new(SharedString::from(format!("gridfs-revision-{id}")))
            .ghost()
            .small()
            .h(if narrow { STACKED_ROW } else { px(36.) })
            .w_full()
            .px_4()
            .selected(selected_row)
            .toggled(selected_row)
            .accessibility_label(title.clone())
            .tooltip(title)
            .disabled(self.busy.is_some())
            .when(selected_row, |b| b.bg(selected()).text_color(accent()))
            .child(text)
            .on_click(cx.listener(move |s, _, _, cx| {
                if let Some(loaded) = s.gridfs.loaded.as_mut()
                    && let Some(i) = loaded.list.items.iter().position(|entry| entry.id() == id)
                {
                    loaded.selected = i;
                    cx.notify();
                }
            }))
    }

    fn file_actions(&self, file: &Version, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let blocked = busy || self.active.config.read_only;
        let id = file.id();
        let copy = id.clone();
        let mut content = column()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1()
            .border_t_1()
            .border_color(line());
        content = content.child(
            row()
                .gap_1()
                .child(caption(tr("版本")))
                .child(div().min_w_0().truncate().child(id))
                .child(
                    icon_btn("gridfs-copy-id", I::Copy, tr("复制版本 ID")).on_click(cx.listener(
                        move |s, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            s.message = Some(tr("已复制版本 ID").into());
                            cx.notify();
                        },
                    )),
                )
                .child(div().flex_1())
                .child(
                    tool("gridfs-rename", I::Pencil, tr("重命名…"))
                        .disabled(blocked)
                        .on_click(cx.listener(|s, _, w, cx| s.stage_revision(false, w, cx))),
                )
                .child(
                    icon_btn("gridfs-delete", I::Trash, tr("删除此版本…"))
                        .disabled(blocked)
                        .on_click(cx.listener(|s, _, w, cx| s.stage_revision(true, w, cx))),
                )
                .child(
                    action_btn("gridfs-download", I::Download, tr("下载…"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, _, cx| s.choose_download(cx))),
                ),
        );
        content.child(
            caption(tf!(
                "{} 字节 · {} 块{}",
                "{} bytes · Chunks: {}{}",
                file.size(),
                file.chunks(),
                file.sha256()
                    .map_or_else(String::new, |s| format!(" · SHA-256  {s}"))
            ))
            .truncate(),
        )
    }

    fn review_file(&self, change: &Change, request: &Request, cx: &Context<Self>) -> Div {
        let target = value(&self.gridfs.target, cx);
        let mut details = column()
            .p_4()
            .gap_3()
            .child(heading(I::FileText, change.title()))
            .child(descriptor(
                tr("存储桶"),
                format!("{} / {}", self.ns(), request.bucket.name()),
            ));
        let (label, can_commit) = match change {
            Change::Upload(file) => {
                details = details
                    .child(descriptor(tr("源文件"), file.name.clone()))
                    .child(descriptor(
                        tr("文件大小"),
                        tf!("{} 字节", "{} bytes", file.size),
                    ))
                    .child(descriptor("SHA-256", file.sha256.clone()))
                    .child(caption(tr(
                        "上传为独立版本，保留同名文件。目标名称留空时使用原文件名。"
                    )));
                (tr("确认上传"), true)
            }
            Change::Rename(file) | Change::Delete(file) => {
                details = details
                    .child(descriptor(tr("文件名"), file.name().to_owned()))
                    .child(descriptor(tr("版本 ID"), file.id()))
                    .child(descriptor(tr("上传时间"), file.date()))
                    .child(descriptor(
                        tr("文件大小"),
                        tf!(
                            "{} 字节 · {} 块",
                            "{} bytes · Chunks: {}",
                            file.size(),
                            file.chunks()
                        ),
                    ));
                if matches!(change, Change::Delete(_)) {
                    details = details.child(
                        caption(tr(
                            "将永久删除此版本和所有关联分块，同名的其他版本不受影响。"
                        ))
                        .text_color(danger()),
                    );
                    (tr("确认删除"), true)
                } else {
                    (
                        tr("确认重命名"),
                        !target.trim().is_empty() && target != file.name(),
                    )
                }
            }
        };
        let removing = matches!(change, Change::Delete(_));
        if !removing {
            details = details
                .child(caption(tr("目标文件名")))
                .child(text_field(&self.gridfs.target).aria_label(tr("目标文件名")));
        }
        column().flex_1().child(scroll_body(details)).child(
            footer()
                .child(div().flex_1())
                .child(
                    Button::new("cancel-gridfs-change")
                        .small()
                        .ghost()
                        .label(tr("取消"))
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.cancel_file_change(w, cx);
                        })),
                )
                .child(
                    Button::new("commit-gridfs-change")
                        .small()
                        .label(label)
                        .when(removing, |b| b.danger())
                        .when(!removing, |b| b.primary())
                        .disabled(
                            !can_commit || self.active.config.read_only || self.busy.is_some(),
                        )
                        .on_click(cx.listener(|s, _, w, cx| {
                            w.focus(&s.focus, cx);
                            s.commit_file(cx);
                        })),
                ),
        )
    }

    pub(in crate::ui::studio) fn files_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let files = &self.gridfs;
        if let (Some(change), Some(request)) = (&files.pending, files.snapshot(cx)) {
            return self.review_file(change, request, cx);
        }
        let root = column()
            .flex_1()
            .overflow_hidden()
            .child(self.file_toolbar(compact, cx));
        let busy = self.busy.is_some();
        let (Some(loaded), Some(request)) = (&files.loaded, files.snapshot(cx)) else {
            return root.child(blank(
                I::FolderOpen,
                if busy {
                    tr("正在读取文件")
                } else {
                    tr("按 Enter 查询")
                },
                tr("输入存储桶和文件名，文件名留空时显示所有版本。"),
            ));
        };
        let list = &loaded.list;
        let start = request
            .offset
            .saturating_add(usize::from(!list.items.is_empty()));
        let end = request.offset.saturating_add(list.items.len());
        let prev = request.offset.saturating_sub(PAGE);
        let pager = footer()
            .h_11()
            .child(footer_note(if list.items.is_empty() {
                tr("没有文件").into()
            } else {
                tf!("第 {start}–{end} 个版本", "Versions {start}–{end}")
            }))
            .when(self.active.config.read_only, |r| {
                r.child(caption(tr("只读连接")))
            })
            .child(
                icon_btn("gridfs-prev", I::ChevronLeft, tr("上一页"))
                    .disabled(busy || start <= 1)
                    .on_click(cx.listener(move |s, _, _, cx| s.load_files(prev, cx))),
            )
            .child(
                icon_btn("gridfs-next", I::ChevronRight, tr("下一页"))
                    .disabled(busy || !list.more)
                    .on_click(cx.listener(move |s, _, _, cx| s.load_files(end, cx))),
            );
        if list.items.is_empty() {
            return root
                .child(blank(
                    I::FolderOpen,
                    if request.filter.is_empty() {
                        tr("存储桶中没有文件")
                    } else {
                        tr("没有匹配的文件")
                    },
                    tr("可选择其他存储桶，或清空文件名筛选后再试。"),
                ))
                .child(pager);
        }
        root.child(
            table_header()
                .child(div().flex_1().child(tr("文件名")))
                .child(div().w_24().text_right().child(tr("大小")))
                .when(!compact, |r| {
                    r.child(div().w_16().text_right().child(tr("分块")))
                })
                .when(!self.narrow_pane(), |r| {
                    r.child(div().w(rems(11.)).text_right().child(tr("上传时间 ↓")))
                }),
        )
        .child(scroll_body(
            column().children(
                list.items
                    .iter()
                    .enumerate()
                    .map(|(i, f)| self.revision_row(f, i == loaded.selected, compact, cx)),
            ),
        ))
        .when_some(files.current(), |r, v| r.child(self.file_actions(v, cx)))
        .child(pager)
    }
}
