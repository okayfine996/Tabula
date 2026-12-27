//! The skills on this computer, and which of them the agent may read.
use super::*;
use crate::{
    config::dirs::skills_dir,
    studio::agent::skill::{self, Installed},
    ui::ai_parts::{full_text, reader},
};

#[derive(Default)]
pub(super) struct Skills {
    found: Vec<Installed>,
    problem: Option<String>,
    /// The list is folded, so that it does not push the log out of view.
    is_shown: bool,
    /// The skill whose text is open.
    opened: Option<(String, Entity<EditorState>)>,
}

impl AiPanel {
    /// Reads the folder again. The user can have installed a skill since.
    pub(super) fn load_skills(&mut self, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let found = runtime
                .run_blocking(|| {
                    let folder = skills_dir().context(tr("找不到用户主目录"))?;
                    skill::installed(&folder)
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                let is_shown = s.skills.is_shown;
                s.skills = match found {
                    Ok(found) => Skills {
                        found,
                        is_shown,
                        ..Skills::default()
                    },
                    Err(error) => Skills {
                        problem: Some(error_text(&error)),
                        is_shown,
                        ..Skills::default()
                    },
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn view_skill(&mut self, name: &str, w: &mut Window, cx: &mut Context<Self>) {
        let is_open = matches!(&self.skills.opened, Some((open, _)) if open == name);
        let mut found = self.skills.found.iter();
        let skill = found.find(|one| one.name == name);
        let text = skill.and_then(|one| Some(one.skill.as_ref().ok()?.text.clone()));
        self.skills.opened = text
            .filter(|_| !is_open)
            .map(|text| (name.to_owned(), reader(text, "markdown", w, cx)));
        cx.notify();
    }

    fn skill_line(&self, one: &Installed, cx: &Context<Self>) -> Div {
        let name = one.name.clone();
        let agreed = self.saved.skills().get(&name);
        let skill = match &one.skill {
            Ok(skill) => skill,
            Err(problem) => {
                return column()
                    .py_1()
                    .border_b_1()
                    .border_color(hairline())
                    .child(name)
                    .child(
                        div()
                            .text_xs()
                            .text_color(warning())
                            .child(tf!("无法使用：{problem}", "Cannot be used: {problem}")),
                    );
            }
        };
        let on = agreed == Some(&skill.digest);
        let (toggled, viewed, digest) = (name.clone(), name.clone(), skill.digest.clone());
        let text = self
            .skills
            .opened
            .as_ref()
            .filter(|(open, _)| *open == name);
        column()
            .gap_1()
            .py_1()
            .border_b_1()
            .border_color(hairline())
            .child(
                row()
                    .gap_2()
                    .child(
                        check_chip(
                            SharedString::from(format!("ai-skill-{name}")),
                            name.clone(),
                            on,
                        )
                        .test_support()
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let (name, digest) = (toggled.clone(), digest.clone());
                            let digest = (!on).then_some(digest);
                            let found = s.skills.found.iter();
                            let usable = found.filter(|one| one.skill.is_ok());
                            let usable = usable.map(|one| one.name.clone()).collect();
                            s.write(
                                move || ai::set_skill(&name, digest.as_deref(), &usable),
                                w,
                                cx,
                            );
                        })),
                    )
                    .child(div().flex_1())
                    .child(
                        icon_btn(
                            SharedString::from(format!("ai-skill-view-{name}")),
                            I::Eye,
                            tf!("查看技能“{name}”", "View the skill “{name}”"),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.view_skill(&viewed, w, cx))),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(skill.description.clone()),
            )
            .when(agreed.is_some() && !on, |line| {
                let changed = tr("内容已改变，因此已停用。请查看后重新启用。");
                line.child(
                    div()
                        .id(SharedString::from(format!("ai-skill-changed-{name}")))
                        .test_support()
                        .role(Role::Status)
                        .aria_label(changed)
                        .text_xs()
                        .text_color(warning())
                        .child(changed),
                )
            })
            .children(text.map(|(_, text)| full_text("ai-skill-text", tr("技能的全文"), text)))
    }

    pub(super) fn skill_list(&self, cx: &Context<Self>) -> Div {
        let is_shown = self.skills.is_shown;
        let is_on = |one: &&Installed| {
            let skill = one.skill.as_ref().ok();
            skill.is_some_and(|skill| self.saved.skills().get(&one.name) == Some(&skill.digest))
        };
        let on = self.skills.found.iter().filter(is_on).count();
        let (icon, label) = if is_shown {
            (I::ChevronUp, tr("收起技能").to_owned())
        } else {
            let label = tf!(
                "显示技能（共 {} 项，已启用 {on} 项）",
                "Show skills ({} found, {on} on)",
                self.skills.found.len()
            );
            (I::ChevronDown, label)
        };
        let switch = tool("ai-skills-show", icon, label).on_click(cx.listener(|s, _, _, cx| {
            s.skills.is_shown = !s.skills.is_shown;
            cx.notify();
        }));
        let list = column()
            .gap_1()
            .child(
                row()
                    .gap_2()
                    .child(div().font_medium().child(tr("Agent 技能")))
                    .child(switch)
                    .when(is_shown, |head| {
                        head.child(
                            tool("ai-skills-reload", I::RefreshCw, tr("重新读取技能"))
                                .on_click(cx.listener(|s, _, _, cx| s.load_skills(cx))),
                        )
                    }),
            )
            .children(self.skills.problem.clone().map(problem));
        if !is_shown {
            return list;
        }
        let lines = self.skills.found.iter().map(|one| self.skill_line(one, cx));
        list.child(
            div()
                .text_xs()
                .text_color(muted())
                .child(tr("技能是给 Agent 的说明，放在 ~/.agents/skills \
                           中，每项一个文件夹。启用后，描述会随 Agent \
                           的请求发送，全文在 Agent 需要时发送。Tabula 只读取 \
                           SKILL.md，不运行脚本。更改对新对话生效。")),
        )
        .when(
            self.skills.found.is_empty() && self.skills.problem.is_none(),
            |list| list.child(div().text_color(muted()).child(tr("还没有安装技能。"))),
        )
        .children(lines)
    }
}
