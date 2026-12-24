//! GridFS owns its list, selected revision and explicit write confirmation.
//! Requests capture the bucket, search and revision before opening file pickers.
use std::path::{Path, PathBuf};

use dbtools::mongo::gridfs::{Bucket, List, PAGE, Upload, Version};

use super::*;
use crate::i18n::{tf, tr};

mod view;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    bucket: Bucket,
    filter: String,
    offset: usize,
}

struct Loaded {
    request: Request,
    list: List,
    selected: usize,
}

enum Change {
    Upload(Upload),
    Rename(Version),
    Delete(Version),
}

impl Change {
    fn title(&self) -> &'static str {
        match self {
            Self::Upload(_) => tr("上传新版本"),
            Self::Rename(_) => tr("重命名文件"),
            Self::Delete(_) => tr("删除此版本"),
        }
    }
}

pub(in crate::ui::studio) struct Browser {
    bucket: Entity<InputState>,
    query: Entity<InputState>,
    target: Entity<InputState>,
    loaded: Option<Loaded>,
    pending: Option<Change>,
}

impl Browser {
    pub(in crate::ui::studio) fn new(
        table: &str,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let prefix = table
            .strip_suffix(".files")
            .or_else(|| table.strip_suffix(".chunks"))
            .filter(|s| Bucket::try_from(*s).is_ok())
            .unwrap_or("fs");
        let bucket = text_input(tr("存储桶"), prefix, w, cx);
        let query = text_input(tr("按文件名查找"), "", w, cx);
        for input in [&bucket, &query] {
            cx.subscribe(input, |s, _, event: &InputEvent, cx| {
                if s.page == Page::GridFs
                    && matches!(event, InputEvent::PressEnter { .. })
                    && s.gridfs.pending.is_none()
                {
                    s.load_files(0, cx);
                }
            })
            .detach();
        }
        Self {
            bucket,
            query,
            target: text_input(tr("文件名"), "", w, cx),
            loaded: None,
            pending: None,
        }
    }

    fn current(&self) -> Option<&Version> {
        let loaded = self.loaded.as_ref()?;
        loaded.list.items.get(loaded.selected)
    }
    fn request(&self, offset: usize, cx: &App) -> anyhow::Result<Request> {
        Ok(Request {
            bucket: Bucket::try_from(value(&self.bucket, cx).as_str())?,
            filter: value(&self.query, cx),
            offset,
        })
    }
    fn snapshot(&self, cx: &App) -> Option<&Request> {
        let request = &self.loaded.as_ref()?.request;
        (self.request(request.offset, cx).ok().as_ref() == Some(request)).then_some(request)
    }
    fn accept(&mut self, request: Request, list: List, id: Option<&str>) {
        let selected = id
            .and_then(|key| list.items.iter().position(|v| v.id() == key))
            .unwrap_or_default();
        self.loaded = Some(Loaded {
            request,
            list,
            selected,
        });
        self.pending = None;
    }
}

impl Studio {
    pub(in crate::ui::studio) fn init_files(&mut self, cx: &mut Context<Self>) {
        if self.gridfs.loaded.is_none() {
            self.load_files(0, cx);
        }
    }
    pub(in crate::ui::studio) fn cancel_file_change(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.gridfs.pending.take().is_some() {
            self.error = None;
            w.focus(&self.focus, cx);
            cx.notify();
            return true;
        }
        false
    }

    fn load_files(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.gridfs.pending.is_some() {
            return;
        }
        let request = match self.gridfs.request(offset, cx) {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        };
        let current = self.gridfs.current().map(Version::id);
        let db = self.source();
        self.run(
            tr("读取 GridFS 文件"),
            move |cancel| async move {
                let list = request
                    .bucket
                    .list(&db, &request.filter, request.offset, &cancel)
                    .await?;
                Ok((request, list))
            },
            move |s, (request, list), _| s.gridfs.accept(request, list, current.as_deref()),
            cx,
        );
    }

    fn choose_upload(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.active.config.read_only {
            return;
        }
        let Some(request) = self.gridfs.snapshot(cx).cloned() else {
            return;
        };
        self.gridfs
            .target
            .update(cx, |t, cx| t.set_value("", w, cx));
        w.focus(&self.focus, cx);
        let choose = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("选择要上传的文件").into()),
        });
        cx.spawn(async move |this, cx| {
            let result = choose.await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::GridFs
                    || s.busy.is_some()
                    || s.gridfs.snapshot(cx) != Some(&request)
                    || s.gridfs.pending.is_some()
                {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            s.stage_upload(path, cx);
                        }
                    }
                    Ok(Err(e)) => {
                        s.error = Some(e.to_string());
                        cx.notify();
                    }
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn stage_upload(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.active.config.read_only || self.gridfs.snapshot(cx).is_none() {
            return;
        }
        self.run(
            tr("校验待上传文件"),
            move |cancel| async move { Upload::inspect(path, &cancel).await },
            |s, file, _| s.gridfs.pending = Some(Change::Upload(file)),
            cx,
        );
    }

    fn choose_download(&mut self, cx: &mut Context<Self>) {
        let (Some(version), Some(request)) = (
            self.gridfs.current().cloned(),
            self.gridfs.snapshot(cx).cloned(),
        ) else {
            return;
        };
        let choose = cx.prompt_for_new_path(Path::new("."), Some(version.suggested_name()));
        cx.spawn(async move |this, cx| {
            let result = choose.await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::GridFs
                    || s.busy.is_some()
                    || s.gridfs.snapshot(cx) != Some(&request)
                    || s.gridfs.pending.is_some()
                {
                    return;
                }
                match result {
                    Ok(Ok(Some(path))) => s.download_revision(version, path, cx),
                    Ok(Err(e)) => {
                        s.error = Some(e.to_string());
                        cx.notify();
                    }
                    _ => {}
                }
            });
        })
        .detach();
    }

    fn download_revision(&mut self, version: Version, path: PathBuf, cx: &mut Context<Self>) {
        let db = self.source();
        self.run(
            tr("下载并校验 GridFS 文件"),
            move |cancel| async move {
                let n = version.download(&db, path.clone(), &cancel).await?;
                Ok(tf!(
                    "已保存 {} · {} 字节",
                    "Saved {} · {} bytes",
                    path.display(),
                    n
                ))
            },
            |s, msg, _| s.message = Some(msg),
            cx,
        );
    }

    fn stage_revision(&mut self, remove: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.active.config.read_only || self.busy.is_some() || self.gridfs.snapshot(cx).is_none()
        {
            return;
        }
        let Some(file) = self.gridfs.current().cloned() else {
            return;
        };
        self.gridfs.pending = Some(if remove {
            w.focus(&self.focus, cx);
            Change::Delete(file)
        } else {
            self.gridfs
                .target
                .update(cx, |t, cx| t.set_value(file.name().to_owned(), w, cx));
            w.focus(
                self.gridfs.target.read(cx).presentation().focus_handle(),
                cx,
            );
            Change::Rename(file)
        });
        self.error = None;
        self.message = None;
        cx.notify();
    }

    fn commit_file(&mut self, cx: &mut Context<Self>) {
        let readonly = self.active.config.read_only;
        if self.busy.is_some() || readonly {
            return;
        }
        let Some(mut request) = self.gridfs.snapshot(cx).cloned() else {
            return;
        };
        let Some(change) = self.gridfs.pending.take() else {
            return;
        };
        let target = value(&self.gridfs.target, cx);
        let db = self.source();
        self.writing = !matches!(change, Change::Upload(_));
        self.run(
            change.title(),
            move |cancel| async move {
                dbtools::check_cancel(&cancel)?;
                let (msg, id) = match change {
                    Change::Upload(file) => {
                        let name = if target.is_empty() {
                            &file.name
                        } else {
                            &target
                        };
                        let id = file
                            .save(&db, &request.bucket, name, readonly, &cancel)
                            .await?;
                        request.offset = 0;
                        (
                            tf!(
                                "已上传 {name} · 版本 {id}",
                                "Uploaded {name} · version {id}"
                            ),
                            Some(id),
                        )
                    }
                    Change::Delete(file) => {
                        file.delete(&db, readonly).await?;
                        (tf!("已删除版本 {}", "Version {} deleted", file.id()), None)
                    }
                    Change::Rename(file) => {
                        file.rename(&db, &target, readonly).await?;
                        (
                            tf!("已重命名为 {target}", "Renamed to {target}"),
                            Some(file.id()),
                        )
                    }
                };
                let fresh = CancellationToken::new();
                let mut list = request
                    .bucket
                    .list(&db, &request.filter, request.offset, &fresh)
                    .await;
                if request.offset > 0 && list.as_ref().is_ok_and(|l| l.items.is_empty()) {
                    request.offset = request.offset.saturating_sub(PAGE);
                    list = request
                        .bucket
                        .list(&db, &request.filter, request.offset, &fresh)
                        .await;
                }
                Ok((msg, id, request, list))
            },
            |s, (msg, id, request, list), _| match list {
                Ok(list) => {
                    s.gridfs.accept(request, list, id.as_deref());
                    s.message = Some(msg);
                }
                Err(e) => {
                    s.gridfs.loaded = None;
                    s.error = Some(tf!(
                        "{msg}，刷新列表失败 · {e}",
                        "{msg}. Could not refresh the list · {e}",
                        e = error_text(&e)
                    ));
                }
            },
            cx,
        );
    }
}
