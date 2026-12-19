//! Local object URIs land in the command palette. An explicit choice is
//! required before opening a saved connection or fetching any object.
use super::*;
use crate::studio::collections::ObjectLink;

#[derive(Default)]
pub(super) struct Links {
    incoming: Option<ObjectLink>,
    opening: Option<(ObjectLink, u64)>,
}

impl Workspace {
    pub fn listen_links(rx: async_channel::Receiver<ObjectLink>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(link) = rx.recv().await {
                if this
                    .update(cx, |s, cx| {
                        s.links.incoming = Some(link);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
    pub(super) fn link_profile(&self, link: &ObjectLink) -> Option<&ConnectionConfig> {
        if let Some(a) = &self.active
            && link.matches(&a.config)
        {
            return Some(&a.config);
        }
        self.configs.iter().find(|cfg| {
            link.matches(cfg)
                || cfg.kind == DatabaseKind::Postgres
                    && cfg.schema.is_none()
                    && link.matches(&ConnectionConfig {
                        schema: Some("public".into()),
                        ..(*cfg).clone()
                    })
        })
    }

    pub(super) fn open_link(&mut self, link: &ObjectLink, w: &mut Window, cx: &mut Context<Self>) {
        if self
            .active
            .as_ref()
            .is_some_and(|a| link.matches(&a.config))
        {
            if self.object_catalog_loading {
                self.links.opening = Some((
                    link.clone(),
                    self.connection_revision.load(Ordering::Relaxed),
                ));
            } else if self.objects.lock().contains(&link.name) {
                self.open_sidebar_table(&link.name, w, cx);
            } else {
                *self.notice.lock() = "当前数据库中未找到链接指向的对象，请刷新目录".into();
            }
        } else if let Some(config) = self.link_profile(link).cloned() {
            if config.kind == DatabaseKind::Sqlite
                && !config.is_demo
                && !config
                    .sqlite_path
                    .as_ref()
                    .is_some_and(|path| std::path::Path::new(path).is_file())
            {
                *self.notice.lock() = "链接指向的 SQLite 文件不存在".into();
                cx.notify();
                return;
            }
            let revision = self.connection_revision.load(Ordering::Relaxed);
            self.connect_config(config, cx);
            if self.connection_revision.load(Ordering::Relaxed) != revision
                || self.login_request.is_some()
            {
                self.links.opening = Some((link.clone(), revision + 1));
            }
        } else {
            *self.notice.lock() = "没有匹配此链接的连接和数据库".into();
        }
        cx.notify();
    }
    pub(super) fn deliver_links(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay() {
            return;
        }
        if let Some(link) = self.links.incoming.take() {
            self.open_palette(false, w, cx);
            {
                let input = &self.fields.palette;
                input.update(cx, |state, cx| {
                    state.set_value(link.uri(), w, cx);
                    state.select_all(w, cx);
                });
            }
            return;
        }
        if self.object_catalog_loading || self.is_running {
            return;
        }
        if let Some((link, expected)) = &self.links.opening {
            if self.connection_revision.load(Ordering::Relaxed) != *expected {
                self.links.opening = None;
            } else if let Some(active) = &self.active {
                let matches = link.matches(&active.config);
                let link = link.clone();
                self.links.opening = None;
                if matches {
                    self.open_link(&link, w, cx);
                } else {
                    *self.notice.lock() = "已连接的数据库与链接不符，请检查当前架构".into();
                    cx.notify();
                }
            }
        }
    }
}
