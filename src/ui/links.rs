//! Local object URIs land in the command palette. An explicit choice is
//! required before opening a saved connection or fetching any object.
use super::*;
use crate::{i18n::tr, studio::collections::ObjectLink};

#[derive(Default)]
pub(super) struct Links {
    incoming: Option<ObjectLink>,
    /// A link to open once this connection is in front.
    opening: Option<(ObjectLink, String)>,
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
        if let Some(active) = self
            .open_sessions()
            .filter_map(|session| session.active.as_ref())
            .find(|active| link.matches(&active.config))
        {
            return Some(&active.config);
        }
        self.configs.iter().find(|cfg| {
            link.matches(cfg)
                || cfg.schema.is_none()
                    && cfg.kind.info().default_schema.is_some()
                    && link.matches(&ConnectionConfig {
                        schema: cfg.kind.info().default_schema.map(Into::into),
                        ..(*cfg).clone()
                    })
        })
    }

    pub(super) fn open_link(&mut self, link: &ObjectLink, w: &mut Window, cx: &mut Context<Self>) {
        if self
            .session
            .active
            .as_ref()
            .is_some_and(|a| link.matches(&a.config))
        {
            if self.session.object_catalog_loading {
                self.links.opening = self.session.id().map(|id| (link.clone(), id.to_owned()));
            } else if self.session.objects.lock().contains(&link.name) {
                self.open_sidebar_table(&link.name, w, cx);
            } else {
                *self.notice.lock() = tr("当前数据库中未找到链接指向的对象，请刷新目录").into();
            }
        } else if let Some(config) = self.link_profile(link).cloned() {
            if !config.is_demo && config.lacks_file() {
                *self.notice.lock() = tr("链接指向的 SQLite 文件不存在").into();
                cx.notify();
                return;
            }
            let id = config.id.clone();
            let open = self
                .session_for(&id)
                .and_then(|session| session.active.as_ref())
                .is_some_and(|active| link.matches(&active.config));
            if open && self.switch_blocker().is_none() {
                self.wanted_connection = Some(id.clone());
            } else {
                self.connect_config(config, cx);
            }
            if self.wanted_connection.as_ref() == Some(&id) || self.login_request.is_some() {
                self.links.opening = Some((link.clone(), id));
            }
        } else {
            *self.notice.lock() = tr("没有匹配此链接的连接和数据库").into();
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
        if self.session.object_catalog_loading
            || self.session.is_running
            || self.wanted_connection.is_some()
        {
            return;
        }
        if let Some((link, id)) = &self.links.opening {
            if self.session.id() != Some(id.as_str()) {
                self.links.opening = None;
            } else if let Some(active) = &self.session.active {
                let matches = link.matches(&active.config);
                let link = link.clone();
                self.links.opening = None;
                if matches {
                    self.open_link(&link, w, cx);
                } else {
                    *self.notice.lock() = tr("已连接的数据库与链接不符，请检查当前架构").into();
                    cx.notify();
                }
            }
        }
    }
}
