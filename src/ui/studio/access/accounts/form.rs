//! The review owns a protected password. Password widgets are recreated when
//! returning to the form, so undo and redo cannot restore a previous secret.
use anyhow::Result;

use super::*;
use crate::i18n::tr;

pub(super) enum Mode {
    Create,
    Password,
    Remove,
    Active(bool),
    Rules,
    Grant,
    Revoke(Role),
}
impl Mode {
    pub(super) fn editable(&self) -> bool {
        matches!(
            self,
            Self::Create | Self::Grant | Self::Rules | Self::Password
        )
    }
    fn title(&self) -> &'static str {
        match self {
            Self::Create => tr("新建用户"),
            Self::Grant => tr("授予角色"),
            Self::Rules => tr("编辑权限"),
            Self::Password => tr("重置密码"),
            Self::Remove | Self::Active(_) | Self::Revoke(_) => tr("确认变更"),
        }
    }
}

enum Fields {
    Mongo {
        db: Entity<InputState>,
        role: Entity<InputState>,
    },
    Redis {
        commands: Entity<InputState>,
        keys: Entity<InputState>,
        channels: Entity<InputState>,
    },
    None,
}

pub(super) struct Draft {
    pub(super) mode: Mode,
    pub(super) previous: Option<FocusHandle>,
    pub(super) change: Option<Change>,
    user: Entity<InputState>,
    password: Option<Entity<InputState>>,
    fields: Fields,
}

const READ: &str = "-@all +ping +get +mget +exists +type +ttl +pttl";
const WRITE: &str = "-@all +ping +get +mget +exists +type +ttl +pttl +set +expire +del";

fn password_input(w: &mut Window, cx: &mut Context<Studio>) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(w, cx)
            .masked(true)
            .placeholder(tr("仅用于这次操作"))
    })
}

impl Draft {
    fn new(dir: &Directory, mode: Mode, w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let selected = dir.selected.as_ref();
        let creating = matches!(mode, Mode::Create);
        let user = if creating {
            ""
        } else {
            selected.map_or("", |u| u.name.as_str())
        };
        let fields = match (&dir.realm, &mode) {
            (Realm::Mongo(database), Mode::Create | Mode::Grant) => Fields::Mongo {
                db: text_input(tr("角色所在库"), database, w, cx),
                role: text_input(tr("内置或自定义角色"), "read", w, cx),
            },
            (Realm::Redis, Mode::Create | Mode::Rules) => {
                let (commands, keys, channels) = match selected.map(|u| &u.details) {
                    Some(Details::Redis(person)) if !creating => (
                        person.rules.commands(),
                        person.rules.keys(),
                        person.rules.channels(),
                    ),
                    _ => (READ, "~app:*", ""),
                };
                Fields::Redis {
                    commands: text_input(tr("如 -@all +get +set"), commands, w, cx),
                    keys: text_input(tr("如 ~app:* 或 %R~public:*"), keys, w, cx),
                    channels: text_input(tr("如 &news:*，留空不允许频道"), channels, w, cx),
                }
            }
            _ => Fields::None,
        };
        let password = matches!(mode, Mode::Create | Mode::Password).then(|| password_input(w, cx));
        Self {
            mode,
            previous: w.focused(cx),
            change: None,
            user: text_input(tr("登录名"), user, w, cx),
            password,
            fields,
        }
    }

    pub(super) fn focus(&self, w: &mut Window, cx: &mut Context<Studio>) {
        let field = match (&self.mode, &self.fields) {
            (Mode::Create, _) => Some(&self.user),
            (Mode::Password, _) => self.password.as_ref(),
            (_, Fields::Mongo { role, .. }) => Some(role),
            (_, Fields::Redis { commands, .. }) => Some(commands),
            _ => None,
        };
        if let Some(input) = field {
            w.focus(input.read(cx).presentation().focus_handle(), cx);
        }
    }

    fn proposal(&self, directory: &Directory, cx: &App) -> Result<Change> {
        let password = || {
            let input = self.password.as_ref().context(tr("缺少密码框"))?;
            let secret = SecretString::from(value(input, cx));
            Ok::<_, anyhow::Error>(secret)
        };
        let action = match (&self.mode, &self.fields) {
            (Mode::Create | Mode::Grant, Fields::Mongo { db, role }) => {
                let role = Role::new(&value(db, cx), &value(role, cx))?;
                if matches!(self.mode, Mode::Create) {
                    Operation::CreateMongo {
                        role,
                        password: password()?,
                    }
                } else {
                    Operation::Grant(role)
                }
            }
            (
                Mode::Create | Mode::Rules,
                Fields::Redis {
                    commands,
                    keys,
                    channels,
                },
            ) => {
                let rules =
                    Rules::parse(&value(commands, cx), &value(keys, cx), &value(channels, cx))?;
                if matches!(self.mode, Mode::Create) {
                    Operation::CreateRedis {
                        rules,
                        password: password()?,
                    }
                } else {
                    Operation::RedisRules(rules)
                }
            }
            (Mode::Password, _) => Operation::Password(password()?),
            (Mode::Active(on), _) => Operation::Active(*on),
            (Mode::Remove, _) => Operation::Remove,
            (Mode::Revoke(role), _) => Operation::Revoke(role.clone()),
            _ => anyhow::bail!(tr("目录与操作类型不匹配")),
        };
        directory.propose(&value(&self.user, cx), action)
    }
}

impl Studio {
    pub(super) fn start_account(&mut self, mode: Mode, w: &mut Window, cx: &mut Context<Self>) {
        if self.account_locked() || self.access.native.drafting() {
            return;
        }
        let Some(directory) = &self.access.native.directory else {
            return;
        };
        if !matches!(mode, Mode::Create) && directory.selected.as_ref().is_none_or(|p| p.protected)
        {
            return;
        }
        let draft = Draft::new(directory, mode, w, cx);
        let editable = draft.mode.editable();
        draft.focus(w, cx);
        self.access.native.draft = Some(draft);
        self.error = None;
        self.message = None;
        if !editable {
            self.review_account(w, cx);
        }
        cx.notify();
    }

    fn review_account(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.account_locked() {
            return;
        }
        let d = &mut self.access.native;
        let (Some(directory), Some(draft)) = (&d.directory, &mut d.draft) else {
            return;
        };
        match draft.proposal(directory, cx) {
            Ok(change) => {
                if draft.password.is_some() {
                    draft.password = Some(password_input(w, cx));
                }
                draft.change = Some(change);
                self.error = None;
                w.focus(&self.focus, cx);
            }
            Err(error) => self.error = Some(error_text(&error)),
        }
        cx.notify();
    }

    pub(super) fn account_form(&self, draft: &Draft, cx: &Context<Self>) -> Div {
        let mut header = toolbar().child(heading(I::User, draft.mode.title()));
        if !matches!(draft.mode, Mode::Create) {
            header = header.child(cell(0., value(&draft.user, cx)).text_color(subtext()));
        }
        if let Some(realm) = &self.access.native.realm {
            header = header.child(div().flex_1()).child(caption(realm.label()));
        }
        let mut body = section().gap_3();
        if matches!(draft.mode, Mode::Create) {
            body = body.child(input_row(tr("用户名"), &draft.user));
        }
        if let Some(password) = &draft.password {
            body = body.child(input_row(tr("新密码"), password));
        }
        match &draft.fields {
            Fields::Mongo { db, role } => {
                let presets = ["read", "readWrite", "dbAdmin", "userAdmin", "dbOwner"];
                body = body
                    .child(input_row(tr("角色所在库"), db))
                    .child(
                        row()
                            .gap_2()
                            .child(caption(tr("角色名称")).w_24())
                            .child(field(role, tr("角色名称"), 0.))
                            .child(choice(
                                "user-role-menu",
                                125.,
                                tr("选择预设"),
                                presets.map(str::to_owned).to_vec(),
                                cx,
                                move |s, i, w, cx| {
                                    if let Some(form) = &s.access.native.draft
                                        && let Fields::Mongo { role, .. } = &form.fields
                                        && let Some(preset) = presets.get(i)
                                    {
                                        role.update(cx, |input, cx| {
                                            input.set_value(*preset, w, cx)
                                        });
                                    }
                                },
                            )),
                    )
                    .child(caption(tr(
                        "可填写自定义角色名。角色必须已存在于指定数据库。",
                    )));
            }
            Fields::Redis {
                commands,
                keys,
                channels,
            } => {
                let preset = |id: &'static str, label: &'static str, pattern: &'static str| {
                    tool(id, I::ListChecks, label).on_click(cx.listener(move |s, _, w, cx| {
                        if let Some(draft) = &s.access.native.draft
                            && let Fields::Redis { commands, .. } = &draft.fields
                        {
                            commands.update(cx, |input, cx| input.set_value(pattern, w, cx));
                        }
                    }))
                };
                body = body
                    .child(
                        row()
                            .gap_2()
                            .child(caption(tr("命令预设")).w_24().flex_shrink_0())
                            .child(
                                row()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(preset("acl-read", tr("字符串只读"), READ))
                                    .child(preset("acl-write", tr("字符串读写"), WRITE)),
                            ),
                    )
                    .child(input_row(tr("命令规则"), commands))
                    .child(input_row(tr("键范围"), keys))
                    .child(input_row(tr("频道范围"), channels))
                    .child(caption(tr(
                        "同组规则用空格分隔。留空键或频道范围会撤销该组访问权限。",
                    )));
            }
            Fields::None => (),
        }
        if draft.password.is_some() {
            body = body.child(caption(tr(
                "密码不会写入历史。请通过受信任的加密连接设置密码。",
            )));
        }
        let controls = footer()
            .child(div().flex_1())
            .child(
                tool("account-cancel", I::X, tr("取消"))
                    .on_click(cx.listener(|s, _, w, cx| s.cancel_account(w, cx))),
            )
            .child(
                action_btn("account-preview", I::Eye, tr("预览变更"))
                    .disabled(self.account_locked())
                    .on_click(cx.listener(|s, _, w, cx| s.review_account(w, cx))),
            );
        column()
            .size_full()
            .child(header)
            .child(scroll_body(column().child(body)))
            .child(controls)
    }
}

fn input_row(label: &'static str, state: &Entity<InputState>) -> Div {
    row()
        .gap_2()
        .child(caption(label).w_24())
        .child(field(state, label, 0.))
}
