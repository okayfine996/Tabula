//! SQL assistant. Opening a panel and previewing a draft never contact a model.
use std::{ops::Range, time::Duration};

use dbtools::{
    assistant::{
        Actions, Draft, Request, Room, Shared,
        tables::{self, MAX_TABLES, Selection, Suggestion, suggest},
    },
    library::{Library, Snapshot},
};
use gpui_kit::component::input::{IndentInline, OutdentInline};

use super::*;
use crate::{
    config::ai::{AiSettings, Profile, ProfileId},
    db::sql_splitter::statement_at_cursor_with_kind,
    i18n::{tf, tr},
};

mod live;
use live::{Live, answer_problem, answer_tabs, name_checks, receivers};

/// How long the user has to pause before tables are suggested again.
const SUGGEST_AFTER: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Chat,
    Tables,
    Action,
    ConfirmDelete,
}

/// What to fill in when the assistant opens for an object or a failed query. Nothing is sent
/// until the user has reviewed it.
pub(in crate::ui) struct Preset {
    pub action: BuiltIn,
    pub tables: Vec<String>,
    pub question: String,
    pub with_sql: bool,
}

pub(super) struct Assistant {
    preset: Option<Preset>,
    book: Shared,
    models: AiSettings,
    /// The first model, or the default one if this one is gone.
    first: Option<ProfileId>,
    second: Option<ProfileId>,
    editor: Option<Entity<EditorState>>,
    question: Entity<TextareaState>,
    compare: bool,
    history: bool,
    with_sql: bool,
    action: String,
    pub(super) tables: Selection,
    /// Counts the changes that need new suggestions. The latest one wins.
    asked: u64,
    /// A change is not in the suggestions yet.
    stale: bool,
    /// The place in the editor that the suggestions belong to.
    place: (Range<usize>, usize),
    actions: Option<Snapshot<Actions>>,
    action_name: Entity<InputState>,
    instruction: Entity<TextareaState>,
    editing: Option<String>,
    confirm_remove: bool,
    view: View,
    request: Option<Request>,
    live: Option<Live>,
    turn: usize,
    show_sent: bool,
    reading: Option<(String, Entity<EditorState>)>,
    clear_input: bool,
    /// The input gets the focus when it is shown again, because the control that had it is gone.
    focus_input: bool,
    /// The same for the preview, so that the next Tab reaches its buttons.
    focus_preview: bool,
}

/// The SQL that a question is about. Finding it can take a moment in a long script.
struct CurrentSql {
    text: SharedString,
    selection: Range<usize>,
    cursor: usize,
    kind: DatabaseKind,
}

impl CurrentSql {
    fn read(&self) -> Option<String> {
        if self.selection.is_empty() {
            statement_at_cursor_with_kind(&self.text, self.cursor, Some(&self.kind))
        } else {
            self.text.get(self.selection.clone()).map(str::to_owned)
        }
    }
}

/// Everything a suggestion needs, so that it can be made on another thread.
struct Clues {
    sql: Option<CurrentSql>,
    question: String,
    kind: DatabaseKind,
    namespace: String,
    catalog: Vec<String>,
}

impl Clues {
    fn suggest(&self) -> Suggestion {
        let sql = self.sql.as_ref().and_then(CurrentSql::read);
        suggest(tables::Context {
            kind: &self.kind,
            namespace: &self.namespace,
            catalog: &self.catalog,
            sql: sql.as_deref(),
            question: &self.question,
        })
    }
}

impl Assistant {
    pub(super) fn new(
        book: Shared,
        models: AiSettings,
        editor: Option<Entity<EditorState>>,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let question =
            cx.new(|cx| TextareaState::new(w, cx).placeholder(tr("输入问题或补充要求…")));
        cx.subscribe(&question, |s, _, event: &InputEvent, cx| match event {
            InputEvent::Change => s.suggest_tables(cx),
            // Ctrl+Enter, or ⌘+Enter on a Mac. The user still has to confirm the preview.
            InputEvent::PressEnter {
                secondary: true, ..
            } if s.busy.is_none() && s.assistant.actions.is_some() => s.review_assistant(cx),
            _ => {}
        })
        .detach();
        if let Some(editor) = &editor {
            cx.subscribe(editor, |s, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    s.suggest_tables(cx);
                }
            })
            .detach();
            // Moving the cursor to another statement sends no event.
            cx.observe(editor, |s, editor, cx| {
                let editor = editor.read(cx);
                let place = (editor.selected_range(), editor.cursor());
                if s.assistant.place != place {
                    s.assistant.place = place;
                    s.suggest_tables(cx);
                }
            })
            .detach();
        }
        let instruction = cx.new(|cx| {
            TextareaState::new(w, cx).placeholder(tr("写下每次使用这个操作时需要发送的指令…"))
        });
        Self {
            preset: None,
            book,
            models,
            first: None,
            second: None,
            editor,
            question,
            instruction,
            action_name: text_input(tr("操作名称"), "", w, cx),
            compare: false,
            history: true,
            with_sql: false,
            action: BuiltIn::Ask.name().into(),
            tables: Selection::default(),
            asked: 0,
            stale: false,
            place: (0..0, 0),
            actions: None,
            editing: None,
            confirm_remove: false,
            view: View::Chat,
            request: None,
            live: None,
            turn: usize::MAX,
            show_sent: false,
            reading: None,
            clear_input: false,
            focus_input: false,
            focus_preview: false,
        }
    }
    pub(super) fn is_receiving(&self) -> bool {
        self.live.is_some()
    }

    fn reset_dialog(&mut self) {
        self.turn = usize::MAX;
        self.show_sent = false;
        self.view = View::Chat;
        self.request = None;
        self.reading = None;
    }
    /// The configurations to ask. The second one is missing if there is only one.
    fn chosen(&self) -> (Option<&Profile>, Option<&Profile>) {
        let find = |id: &Option<ProfileId>| id.as_ref().and_then(|id| self.models.get(id));
        let first = find(&self.first).or_else(|| self.models.default_profile());
        let other = |profile: &&Profile| first.is_none_or(|first| first.id != profile.id);
        let second = find(&self.second)
            .filter(other)
            .or_else(|| self.models.profiles().iter().find(other));
        (first, second)
    }

    fn prepare(&self, kind: &DatabaseKind, tables: Vec<String>, cx: &App) -> anyhow::Result<Draft> {
        let instruction = self
            .actions
            .as_ref()
            .context(tr("请先读取本地操作"))?
            .data
            .instruction(&self.action)?
            .to_string();
        let (first, second) = self.chosen();
        let mut models = vec![first.context(tr("请先在设置中添加模型配置"))?.clone()];
        if self.compare {
            models.push(
                second
                    .context(tr("双模型需要两套不同的配置，请在设置中添加"))?
                    .clone(),
            );
        }
        let sql = if self.with_sql {
            Some(
                self.current_sql(kind, cx)?
                    .read()
                    .context(tr("请将光标放在查询中"))?,
            )
        } else {
            None
        };
        let history = if self.history {
            self.book.lock().room().history()
        } else {
            vec![]
        };
        Ok(Draft {
            models,
            action: self.action.clone(),
            instruction,
            question: self.question.read(cx).value().to_string(),
            tables,
            sql,
            history,
        })
    }

    /// Where the current SQL is: the selection, or the statement at the cursor.
    fn current_sql(&self, kind: &DatabaseKind, cx: &App) -> anyhow::Result<CurrentSql> {
        let editor = self
            .editor
            .as_ref()
            .context(tr("请打开一个查询标签页"))?
            .read(cx);
        Ok(CurrentSql {
            text: editor.value(),
            selection: editor.selected_range(),
            cursor: editor.cursor(),
            kind: kind.clone(),
        })
    }

    fn reader(&mut self, text: &str, w: &mut Window, cx: &mut Context<Studio>) -> Div {
        if self.reading.as_ref().is_none_or(|(old, _)| old != text) {
            self.reading = Some((
                text.into(),
                cx.new(|cx| {
                    EditorState::new(w, cx)
                        .line_number(false)
                        .active_line_only_when_focused(true)
                        .default_value(text.to_owned())
                        .searchable(true)
                }),
            ));
        }
        let Some((_, reader)) = &self.reading else {
            return div().child(tr("无法打开对话内容"));
        };
        div().flex_1().min_h_0().px_3().py_1().child(
            Editor::new(reader)
                .readonly(true)
                .bordered(false)
                .appearance(false)
                .h(relative(1.))
                .aria_label(tr("对话内容"))
                .text_size(px(13.))
                .line_height(relative(1.6)),
        )
    }
}

impl Workspace {
    /// Offers the saved models in the assistants that are open.
    pub(in crate::ui) fn offer_ai_models(&self, cx: &mut Context<Self>) {
        for studio in self
            .studio
            .iter()
            .chain(self.tools.values().map(|t| &t.tool))
        {
            studio.update(cx, |s, cx| {
                s.assistant.models = self.settings_snapshot.ai.clone();
                cx.notify();
            });
        }
    }

    pub(in crate::ui) fn ask_assistant(
        &mut self,
        preset: Preset,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_tool(Page::Assistant, None, w, cx);
        if let Some(studio) = self.studio.clone() {
            studio.update(cx, |s, cx| {
                if s.page != Page::Assistant {
                    return;
                }
                let question = preset.question.clone();
                s.assistant
                    .question
                    .update(cx, |input, cx| input.set_value(question, w, cx));
                s.assistant.preset = Some(preset);
                if s.busy.is_none() {
                    s.apply_preset(cx);
                }
            });
        }
    }
}

impl Studio {
    fn apply_preset(&mut self, cx: &mut Context<Self>) {
        let Some(preset) = self.assistant.preset.take() else {
            return;
        };
        self.assistant.action = preset.action.name().into();
        self.assistant.with_sql = preset.with_sql && self.assistant.editor.is_some();
        self.start_tables(preset.tables, cx);
        cx.notify();
    }

    /// Starts the next question with these tables and new suggestions.
    fn start_tables(&mut self, chosen: Vec<String>, cx: &mut Context<Self>) {
        let known = |table: &String| self.objects.contains(table);
        self.assistant.tables = Selection::with(chosen.into_iter().filter(known).collect());
        let shown = self.assistant.tables.tables();
        self.picker.set(self.objects.clone(), shown, MAX_TABLES);
        self.suggest_tables(cx);
    }

    fn clues(&self, cx: &App) -> Clues {
        Clues {
            sql: self.assistant.current_sql(self.kind(), cx).ok(),
            question: self.assistant.question.read(cx).value().to_string(),
            kind: self.kind().clone(),
            namespace: self.ns().to_owned(),
            catalog: self.objects.clone(),
        }
    }

    /// Suggests tables again once the user pauses.
    fn suggest_tables(&mut self, cx: &mut Context<Self>) {
        if self.page != Page::Assistant {
            return;
        }
        self.assistant.asked += 1;
        self.assistant.stale = true;
        let asked = self.assistant.asked;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUGGEST_AFTER).await;
            let clues = this.read_with(cx, |s, cx| {
                (s.assistant.asked == asked && s.assistant.stale).then(|| s.clues(cx))
            });
            let Ok(Some(clues)) = clues else { return };
            let found = cx
                .background_executor()
                .spawn(async move { clues.suggest() })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.assistant.asked == asked && s.assistant.stale {
                    s.show_suggestion(found);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_suggestion(&mut self, found: Suggestion) {
        self.assistant.stale = false;
        self.assistant.tables.suggest(found);
        self.picker.show(self.assistant.tables.tables());
    }

    pub(super) fn init_assistant(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.assistant.reset_dialog();
        self.picker.clear_filter(w, cx);
        self.start_tables(vec![], cx);
        self.run(
            tr("正在读取本地操作"),
            move |_| async move { Library::local("ai-actions.json")?.load::<Actions>() },
            |s, actions, cx| {
                s.apply_preset(cx);
                if actions.data.instruction(&s.assistant.action).is_err() {
                    s.assistant.action = BuiltIn::Ask.name().into();
                }
                s.assistant.actions = Some(actions);
            },
            cx,
        );
    }
    fn review_assistant(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if self.assistant.stale {
            // The user did not pause before the preview.
            let found = self.clues(cx).suggest();
            self.show_suggestion(found);
        }
        let draft = match self
            .assistant
            .prepare(self.kind(), self.assistant.tables.tables(), cx)
        {
            Err(e) => {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
            Ok(draft) => draft,
        };
        let db = self.source();
        self.run(
            tr("正在整理发送内容"),
            move |cancel| async move { draft.prepare(&db, &cancel).await },
            |s, request, _| {
                s.assistant.request = Some(request);
                s.assistant.focus_preview = true;
            },
            cx,
        );
    }
    fn edit_ai_action(&mut self, create: bool, w: &mut Window, cx: &mut Context<Self>) {
        let a = &mut self.assistant;
        let Some(snapshot) = &a.actions else { return };
        let (name, prompt) = if create {
            (String::new(), String::new())
        } else {
            (
                a.action.clone(),
                snapshot
                    .data
                    .instruction(&a.action)
                    .unwrap_or_default()
                    .to_string(),
            )
        };
        a.editing = snapshot
            .data
            .custom
            .contains_key(&name)
            .then(|| name.clone());
        a.confirm_remove = false;
        a.action_name.update(cx, |f, cx| {
            f.set_value(
                if a.editing.is_some() {
                    name
                } else {
                    String::new()
                },
                w,
                cx,
            )
        });
        a.instruction.update(cx, |f, cx| f.set_value(prompt, w, cx));
        a.view = View::Action;
        self.error = None;
        self.message = None;
        cx.notify();
    }
    fn save_ai_actions(
        &mut self,
        updated: Snapshot<Actions>,
        name: String,
        cx: &mut Context<Self>,
    ) {
        self.writing = true;
        self.run(
            tr("正在保存本地操作"),
            move |_| async move { Library::local("ai-actions.json")?.save(updated) },
            move |s, actions, _| {
                s.assistant.actions = Some(actions);
                s.assistant.action = name;
                s.assistant.view = View::Chat;
                s.message = Some(tr("已保存本地操作").into());
            },
            cx,
        );
    }
    fn change_ai_action(&mut self, remove: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let a = &mut self.assistant;
        let Some(mut snapshot) = a.actions.clone() else {
            return;
        };
        if remove && !a.confirm_remove {
            a.confirm_remove = true;
            cx.notify();
            return;
        }
        let name = if remove {
            BuiltIn::Ask.name().to_owned()
        } else {
            a.action_name.read(cx).value().trim().to_owned()
        };
        if !remove {
            if snapshot.data.custom.contains_key(&name) && a.editing.as_ref() != Some(&name) {
                self.error = Some(tr("同名操作已经存在，请选择其他名称").into());
                cx.notify();
                return;
            }
            if let Err(e) = snapshot.data.save(&name, &a.instruction.read(cx).value()) {
                self.error = Some(e.to_string());
                cx.notify();
                return;
            }
        }
        if let Some(old) = &a.editing
            && *old != name
        {
            snapshot.data.custom.remove(old);
            if snapshot.data.pinned.remove(old) && !remove {
                snapshot.data.pinned.insert(name.clone());
            }
        }
        self.save_ai_actions(snapshot, name, cx);
    }
    fn pin_ai_action(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let a = &self.assistant;
        let Some(mut snapshot) = a.actions.clone() else {
            return;
        };
        if !snapshot.data.pinned.remove(&a.action) {
            snapshot.data.pinned.insert(a.action.clone());
        }
        self.save_ai_actions(snapshot, a.action.clone(), cx);
    }
}

impl Studio {
    fn show_assistant_view(&mut self, view: View, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.error = None;
        self.message = None;
        self.assistant.request = None;
        self.assistant.focus_input = view == View::Chat;
        self.assistant.view = view;
        cx.notify();
    }
    fn change_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.assistant.reset_dialog();
        self.assistant
            .question
            .update(cx, |input, cx| input.set_value("", w, cx));
        self.assistant.with_sql = false;
        self.start_tables(vec![], cx);
        self.error = None;
        self.message = None;
        cx.notify();
    }
    fn open_ai_settings(&self, cx: &mut Context<Self>) {
        self.handoff(cx, |workspace, w, cx| {
            workspace.preferences(3, w, cx);
            Ok(())
        });
    }

    fn assistant_conversations(&self, compact: bool, cx: &Context<Self>) -> Div {
        let book = self.assistant.book.lock();
        let labels = book
            .rooms
            .iter()
            .enumerate()
            .map(|(i, r)| r.title(i))
            .collect::<Vec<_>>();
        let title = labels[book.current].clone();
        let empty = book.rooms.len() == 1 && book.room().turns.is_empty();
        let busy = self.busy.is_some();
        toolbar()
            .h(px(46.))
            .child(choice(
                "assistant-room",
                if compact { 174. } else { 260. },
                title,
                labels,
                cx,
                |s, i, w, cx| {
                    s.assistant.book.lock().current = i;
                    s.change_dialog(w, cx);
                },
            ))
            .child(
                icon_btn("assistant-new", I::Plus, tr("新建对话"))
                    .disabled(busy || book.room().turns.is_empty())
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.assistant.book.lock().new_room(None);
                        s.change_dialog(w, cx);
                    })),
            )
            .child(
                icon_btn("assistant-remove", I::Trash, tr("删除此对话"))
                    .disabled(busy || empty)
                    .on_click(
                        cx.listener(|s, _, _, cx| s.show_assistant_view(View::ConfirmDelete, cx)),
                    ),
            )
            .child(div().flex_1())
            .child(
                tool("assistant-server", I::Settings2, tr("AI 设置"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.open_ai_settings(cx))),
            )
    }
    fn assistant_actions(&self, cx: &Context<Self>) -> Div {
        let a = &self.assistant;
        let busy = self.busy.is_some();
        let editing = a.editing.is_some();
        column()
            .flex_1()
            .child(
                toolbar()
                    .child(heading(
                        I::Wand,
                        if editing {
                            tr("编辑操作")
                        } else {
                            tr("自定义操作")
                        },
                    ))
                    .child(div().flex_1())
                    .when(editing, |r| {
                        r.child(
                            tool("assistant-action-new", I::Plus, tr("新建"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, w, cx| s.edit_ai_action(true, w, cx))),
                        )
                    }),
            )
            .child(scroll_body(
                column()
                    .p_4()
                    .gap_2()
                    .child(caption(tr("名称")))
                    .child(
                        Input::new(&a.action_name)
                            .small()
                            .aria_label(tr("操作名称")),
                    )
                    .child(caption(tr("指令")))
                    .child(
                        Textarea::new(&a.instruction)
                            .small()
                            .h(px(148.))
                            .aria_label(tr("指令")),
                    )
                    .child(caption(tr(
                        "指令保存在本机，每次会和你填写的问题一起发送。请勿保存密钥或密码。",
                    ))),
            ))
            .child(
                footer()
                    .when(editing, |r| {
                        r.child(
                            tool(
                                "assistant-action-delete",
                                I::Trash,
                                if a.confirm_remove {
                                    tr("确认删除")
                                } else {
                                    tr("删除")
                                },
                            )
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| s.change_ai_action(true, cx))),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        tool("assistant-action-back", I::ArrowLeft, tr("返回"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(|s, _, _, cx| s.show_assistant_view(View::Chat, cx)),
                            ),
                    )
                    .child(
                        action_btn("assistant-action-save", I::Save, tr("保存操作"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| s.change_ai_action(false, cx))),
                    ),
            )
    }

    /// What the page shows before the first question.
    fn assistant_welcome(&self, cx: &Context<Self>) -> Div {
        let busy = self.busy.is_some();
        let mut quick = row().gap_2();
        for (i, action) in [BuiltIn::Explain, BuiltIn::Optimize, BuiltIn::DesignTable]
            .into_iter()
            .enumerate()
        {
            quick = quick.child(
                Button::new(("ai-question", i))
                    .label(Actions::title(action.name()))
                    .small()
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.assistant.action = action.name().to_owned();
                        s.assistant.with_sql = i < 2 && s.assistant.editor.is_some();
                        cx.notify()
                    })),
            );
        }
        column()
            .flex_1()
            .min_h_0()
            .justify_center()
            .items_center()
            .gap_3()
            .child(glyph(I::Sparkles, 24.).text_color(accent()))
            .child(
                div()
                    .font_semibold()
                    .text_size(px(16.))
                    .child(tr("想了解这个数据库的什么内容？")),
            )
            .child(quick)
            .child(caption(
                tr("每次发送前都可核对内容。对话只保留到断开连接。"),
            ))
    }

    fn assistant_chat(
        &mut self,
        room: &Room,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.busy.is_some();
        if room.turns.is_empty() {
            return self.assistant_welcome(cx);
        }
        let i = self.assistant.turn.min(room.turns.len() - 1);
        let entry = &room.turns[i];
        let shown = entry.selected;
        let answer = &entry.turn.answers[shown];
        let sent = self.assistant.show_sent;
        let body = if sent {
            &entry.turn.sent.content
        } else {
            answer.body()
        };
        let mut snippets = if answer.is_usable() && !sent {
            crate::ai::sql_suggestions(body)
        } else {
            vec![]
        };
        let turns = room.turns.len();
        let copy = body.to_owned();
        let select = row()
            .px_3()
            .h(px(38.))
            .flex_shrink_0()
            .gap_1()
            .child(
                icon_btn("ai-turn-prev", I::ChevronLeft, tr("上一问"))
                    .disabled(i == 0 || busy)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.assistant.turn = i.saturating_sub(1);
                        s.assistant.show_sent = false;
                        cx.notify();
                    })),
            )
            .child(caption(format!("{} / {}", i + 1, turns)))
            .child(
                icon_btn("ai-turn-next", I::ChevronRight, tr("下一问"))
                    .disabled(i + 1 >= turns || busy)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.assistant.turn = i + 1;
                        s.assistant.show_sent = false;
                        cx.notify();
                    })),
            )
            .child(cell(0., entry.turn.question.clone()).font_medium())
            .child(
                tool(
                    "ai-turn-prompt",
                    I::FileText,
                    if sent {
                        tr("查看回复")
                    } else {
                        tr("提问内容")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| {
                    s.assistant.show_sent = !s.assistant.show_sent;
                    cx.notify();
                })),
            )
            .child(
                icon_btn("ai-turn-fork", I::GitFork, tr("从这一问创建对话分支"))
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.assistant.book.lock().new_room(Some(i));
                        s.change_dialog(w, cx);
                    })),
            );
        let mut models = row()
            .px_4()
            .gap_2()
            .h(px(38.))
            .flex_shrink_0()
            .children(answer_tabs(
                &entry.turn.answers,
                shown,
                compact,
                cx,
                move |s, index, _| {
                    if s.busy.is_none() {
                        s.assistant.book.lock().choose(i, index);
                        s.assistant.show_sent = false;
                    }
                },
            ));
        models = models.child(div().flex_1()).child(
            icon_btn("ai-copy", I::Copy, tr("复制当前内容")).on_click(
                cx.listener(move |_, _, _, cx| cx.write_to_clipboard(copy.clone().into())),
            ),
        );
        if snippets.len() > 1 {
            let labels = snippets
                .iter()
                .enumerate()
                .map(|(idx, sql)| {
                    format!(
                        "{} · {}",
                        idx + 1,
                        sql.lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(28)
                            .collect::<String>()
                    )
                })
                .collect();
            models = models.child(choice(
                "ai-open-sql",
                143.,
                tr("打开 SQL 片段"),
                labels,
                cx,
                move |s, n, w, cx| s.to_editor(snippets[n].clone(), false, w, cx),
            ));
        } else if let Some(sql) = snippets.pop() {
            models = models.child(
                tool("ai-editor", I::SquareTerminal, tr("在查询中打开"))
                    .disabled(busy)
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.to_editor(sql.clone(), false, w, cx)),
                    ),
            );
        }
        column()
            .flex_1()
            .min_h_0()
            .child(select)
            .child(self.assistant.reader(body, w, cx))
            .children((!sent).then(|| answer_problem(answer)).flatten())
            .children((!sent).then(|| name_checks(&entry.turn, shown)).flatten())
            .child(models)
    }
    fn assistant_composer(&self, empty: bool, compact: bool, cx: &Context<Self>) -> Div {
        let a = &self.assistant;
        let busy = self.busy.is_some();
        let actions = a
            .actions
            .as_ref()
            .map(|s| s.data.clone())
            .unwrap_or_default();
        let pinned = actions.pinned.contains(&a.action);
        let options = actions.names();
        let n = a.tables.tables().len();
        let bar = row()
            .gap_1()
            .h(px(36.))
            .flex_shrink_0()
            .child(choice(
                "ai-options",
                if compact { 128. } else { 170. },
                Actions::title(&a.action),
                options
                    .iter()
                    .map(|n| Actions::title(n).to_owned())
                    .collect(),
                cx,
                move |s, i, _, _| {
                    s.assistant.action = options[i].clone();
                },
            ))
            .child(
                icon_btn(
                    "ai-pin",
                    if pinned { I::PinOff } else { I::Pin },
                    if pinned {
                        tr("取消置顶操作")
                    } else {
                        tr("置顶当前操作")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| s.pin_ai_action(cx))),
            )
            .child(
                icon_btn(
                    "ai-actions",
                    I::Pencil,
                    if actions.custom.contains_key(&a.action) {
                        tr("编辑操作")
                    } else {
                        tr("基于此操作自定义指令")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, w, cx| s.edit_ai_action(false, w, cx))),
            )
            .child(div().flex_1())
            .when(!empty, |r| {
                r.child(
                    switch("ai-history", tr("携带历史"), a.history).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.assistant.history = !s.assistant.history;
                            cx.notify()
                        },
                    )),
                )
            })
            .when(a.editor.is_some(), |r| {
                r.child(
                    switch("ai-sql", tr("附加 SQL"), a.with_sql).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.assistant.with_sql = !s.assistant.with_sql;
                            cx.notify()
                        },
                    )),
                )
            })
            .child(
                tool(
                    "ai-tables",
                    I::Table2,
                    if n == 0 {
                        tr("选表结构").to_owned()
                    } else {
                        tf!("已选 {n} 张表", "{n} tables selected")
                    },
                )
                .tooltip(tr("按当前 SQL 和问题自动选择，可以修改"))
                .disabled(busy || self.objects.is_empty())
                .on_click(cx.listener(|s, _, _, cx| s.show_assistant_view(View::Tables, cx))),
            );
        let too_many = a.tables.too_many().map(|count| {
            caption(tf!(
                "SQL 引用了 {count} 张表，已选前 {MAX_TABLES} 张",
                "The SQL refers to {count} tables. The first {MAX_TABLES} are selected"
            ))
            .text_color(warning())
        });
        column()
            .px_4()
            .py_2()
            .gap_1()
            .flex_shrink_0()
            .border_t_1()
            .border_color(line())
            .child(bar)
            .children(too_many)
            .child(
                div()
                    // A question needs no tab character, and without this the keyboard could not
                    // leave the input.
                    .capture_action(|_: &IndentInline, w, cx| {
                        cx.stop_propagation();
                        w.focus_next(cx);
                    })
                    .capture_action(|_: &OutdentInline, w, cx| {
                        cx.stop_propagation();
                        w.focus_prev(cx);
                    })
                    .child(
                        Textarea::new(&a.question)
                            .small()
                            .h(px(if compact { 56. } else { 74. }))
                            .aria_label(tr("助手问题")),
                    ),
            )
            .child(
                row()
                    .h(px(38.))
                    .gap_2()
                    .children(self.model_choices(compact, cx))
                    .child(div().flex_1())
                    .child(
                        action_btn("ai-review", I::Eye, tr("预览发送内容"))
                            .disabled(busy || a.actions.is_none())
                            .on_click(cx.listener(|s, _, _, cx| s.review_assistant(cx))),
                    ),
            )
    }

    fn model_choices(&self, compact: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let a = &self.assistant;
        let profiles = a.models.profiles();
        let title = |profile: &Profile| format!("{} · {}", profile.name, profile.host());
        let width = if compact { 150. } else { 220. };
        let (first, second) = a.chosen();
        let Some(first) = first else {
            return vec![
                tool("ai-add-model", I::Plus, tr("添加模型配置"))
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| s.open_ai_settings(cx)))
                    .into_any_element(),
            ];
        };
        let ids = profiles.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
        let mut choices = vec![choice(
            "ai-profile",
            width,
            title(first),
            profiles.iter().map(title).collect(),
            cx,
            move |s, i, _, _| s.assistant.first = ids.get(i).cloned(),
        )];
        if let Some(second) = second.filter(|_| a.compare) {
            let others = profiles.iter().filter(|p| p.id != first.id);
            let ids = others.clone().map(|p| p.id.clone()).collect::<Vec<_>>();
            choices.push(choice(
                "ai-second-profile",
                width,
                title(second),
                others.map(title).collect(),
                cx,
                move |s, i, _, _| s.assistant.second = ids.get(i).cloned(),
            ));
        }
        if profiles.len() > 1 {
            choices.push(
                switch("ai-compare", tr("双模型"), a.compare)
                    .test_support()
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.assistant.compare = !s.assistant.compare;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        choices
    }

    pub(super) fn assistant_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.busy.is_some();
        if self.assistant.clear_input {
            self.assistant.clear_input = false;
            self.assistant
                .question
                .update(cx, |t, cx| t.set_value("", w, cx));
        }
        if let Some(request) = &self.assistant.request {
            let preview = request.preview();
            let (messages, models) = (request.message_count(), request.receivers.len());
            let receivers = receivers(request).collect::<Vec<_>>();
            let reader = self.assistant.reader(&preview, w, cx);
            if self.assistant.focus_preview {
                self.assistant.focus_preview = false;
                if let Some((_, reader)) = &self.assistant.reading {
                    reader.update(cx, |reader, cx| reader.focus(w, cx));
                }
            }
            return column()
                .flex_1()
                .min_h_0()
                .child(
                    section()
                        .child(heading(I::ShieldCheck, tr("核对发送内容")))
                        .children(receivers)
                        .child(caption(tr(
                            "请检查 SQL 字面值、表名和历史中是否包含敏感信息。"
                        ))),
                )
                .child(reader)
                .child(
                    footer()
                        .child(caption(tf!(
                            "{messages} 条消息 · {models} 个模型",
                            "{messages} messages · {models} models"
                        )))
                        .child(div().flex_1())
                        .child(
                            tool("ai-back", I::ArrowLeft, tr("修改"))
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|s, _, _, cx| {
                                        s.show_assistant_view(View::Chat, cx)
                                    }),
                                ),
                        )
                        .child(
                            action_btn("ai-send", I::ArrowUpRight, tr("确认发送"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| s.send_assistant(cx))),
                        ),
                );
        }
        if self.assistant.focus_input {
            self.assistant.focus_input = false;
            self.assistant
                .question
                .update(cx, |input, cx| input.focus(w, cx));
        }
        match self.assistant.view {
            View::Tables => {
                column()
                    .flex_1()
                    .min_h_0()
                    .child(
                        toolbar()
                            .child(heading(I::Table2, tr("附加表结构")))
                            .child(caption(tr("仅包含表名、字段、类型与键，最多 20 张表。"))),
                    )
                    .child(self.table_picker(cx))
                    .child(footer().child(div().flex_1()).child(
                        action_btn("ai-tables-ok", I::Check, tr("完成")).on_click(
                            cx.listener(|s, _, _, cx| s.show_assistant_view(View::Chat, cx)),
                        ),
                    ))
            }
            View::Action => self.assistant_actions(cx),
            View::ConfirmDelete => column()
                .flex_1()
                .child(blank(
                    I::Trash,
                    tr("删除此对话？"),
                    tr("当前对话中的所有问答都会被移除，其他对话和分支会保留。"),
                ))
                .child(
                    footer()
                        .child(div().flex_1())
                        .child(tool("ai-delete-back", I::ArrowLeft, tr("取消")).on_click(
                            cx.listener(|s, _, _, cx| s.show_assistant_view(View::Chat, cx)),
                        ))
                        .child(
                            action_btn("ai-delete-ok", I::Trash, tr("删除此对话")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    s.assistant.book.lock().remove();
                                    s.change_dialog(w, cx);
                                }),
                            ),
                        ),
                ),
            View::Chat => {
                let room = self.assistant.book.lock().room().clone();
                column()
                    .flex_1()
                    .min_h_0()
                    .child(self.assistant_conversations(compact, cx))
                    .child(match &self.assistant.live {
                        Some(live) => self.live_chat(live, compact, cx),
                        None => self.assistant_chat(&room, compact, w, cx),
                    })
                    .child(self.assistant_composer(room.turns.is_empty(), compact, cx))
            }
        }
    }
}
