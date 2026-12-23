//! Native Redis ACL and MongoDB user management. The form belongs to its
//! directory, and cannot change targets while an edit is active.
use gpui_kit::component::Selectable as _;
use secrecy::SecretString;

use super::{
    super::mongo::{field, value},
    *,
};
use crate::{
    i18n::tr,
    studio::{
        access::accounts::{Account, Change, Details, Directory, Operation},
        mongo::access::Role,
        redis::access::Rules,
    },
};

mod directory;
mod form;
mod review;

use form::{Draft, Mode};

const PER_PAGE: usize = 50;

#[derive(Default)]
pub(super) struct Accounts {
    connected: Option<Realm>,
    realm: Option<Realm>,
    directory: Option<Directory>,
    draft: Option<Draft>,
}

impl Accounts {
    pub(super) fn drafting(&self) -> bool {
        self.draft.is_some()
    }
    pub(super) fn connected(&self) -> bool {
        self.connected.is_some()
    }
    fn account(&self) -> Option<&Account> {
        self.directory.as_ref()?.selected.as_ref()
    }
    fn visible(&self, query: &str) -> Vec<&str> {
        let Some(dir) = &self.directory else {
            return vec![];
        };
        dir.names
            .iter()
            .filter(|name| query.is_empty() || name.to_lowercase().contains(query))
            .map(String::as_str)
            .collect()
    }
}

impl Studio {
    pub(super) fn init_native_accounts(&mut self, realm: Realm, cx: &mut Context<Self>) {
        let d = &mut self.access.native;
        if d.connected.as_ref() != Some(&realm) {
            d.connected = Some(realm.clone());
            d.realm = Some(realm);
            d.directory = None;
        }
        if d.directory.is_none() {
            self.read_users(None, None, cx);
        }
    }

    fn read_users(&mut self, name: Option<String>, note: Option<String>, cx: &mut Context<Self>) {
        let state = &self.access.native;
        if state.drafting() || self.busy.is_some() {
            return;
        }
        let Some(realm) = state.realm.clone() else {
            return;
        };
        let target = name.or_else(|| state.account().map(|a| a.name.clone()));
        let db = self.source();
        self.run(
            tr("读取用户与权限"),
            move |cancel| async move { realm.read(&db, target.as_deref(), &cancel).await },
            move |s, dir, cx| {
                let state = &mut s.access.native;
                state.directory = Some(dir);
                let query = value(&s.access.filter, cx).to_lowercase();
                let pos = state.account().and_then(|user| {
                    state
                        .visible(&query)
                        .iter()
                        .position(|name| *name == user.name)
                });
                s.access.offset = pos.unwrap_or_default() / PER_PAGE * PER_PAGE;
                s.message = note;
            },
            cx,
        );
    }

    fn account_locked(&self) -> bool {
        self.active.config.read_only
            || self.busy.is_some()
            || self
                .access
                .native
                .directory
                .as_ref()
                .is_none_or(|d| d.restriction.is_some())
    }

    pub(super) fn native_accounts(&self, compact: bool, cx: &Context<Self>) -> Div {
        let d = &self.access.native;
        if let Some(draft) = &d.draft {
            return if let Some(change) = &draft.change {
                self.account_review(change, cx)
            } else {
                self.account_form(draft, cx)
            };
        }
        let header = self.accounts_toolbar(compact, cx);
        let mut out = column().flex_1().min_h_0().child(header);
        let Some(dir) = d.directory.as_ref() else {
            return out.child(blank(
                I::ShieldCheck,
                tr("用户目录"),
                tr("读取用户列表和直接授权需要账户管理权限。"),
            ));
        };
        if let Some(reason) = &dir.restriction {
            out = out.child(table_header().child(cell(0., reason.clone()).text_color(warning())));
        }
        let detail = if let Some(person) = &dir.selected {
            self.user_detail(person, compact, cx)
        } else {
            blank(
                I::User,
                tr("当前目录没有用户"),
                tr("使用「新建用户」为应用分配独立的访问权限。"),
            )
        };
        out.child(
            row()
                .flex_1()
                .min_h_0()
                .child(self.account_list(compact, cx))
                .child(detail),
        )
    }

    pub(in crate::ui::studio) fn dismiss_account(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.busy.is_some() {
            return false;
        }
        if self.back_from_login(false, w, cx)
            || self.back_from_policy(w, cx)
            || self.back_from_matrix(w, cx)
        {
            return true;
        }
        let Some(form) = self.access.native.draft.as_mut() else {
            return false;
        };
        if form.change.take().is_some() && form.mode.editable() {
            form.focus(w, cx);
        } else {
            self.cancel_account(w, cx);
        }
        self.error = None;
        cx.notify();
        true
    }

    fn cancel_account(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.access.native.draft.take() {
            w.focus(old.previous.as_ref().unwrap_or(&self.focus), cx);
        }
        self.error = None;
        cx.notify();
    }
}
