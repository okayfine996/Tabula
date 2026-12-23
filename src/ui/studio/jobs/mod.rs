use std::path::PathBuf;

use anyhow::ensure;
use dbtools::{
    jobs::{self as engine, Action, Binding, Format, Job, Notify, Schedule, Status, Step},
    library::Snapshot,
};

use super::{
    mongo::{field, value},
    *,
};
use crate::i18n::{tf, tr};
mod editor;
mod history;
mod mail;
mod panel;
mod provider;
use editor::Edit;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Setup,
    History,
    Step,
    Delete,
    Start(bool),
    Discard(Option<usize>),
    Mail,
}
pub(super) struct Jobs {
    hub: engine::Hub,
    library: Option<Snapshot<Vec<Job>>>,
    current: Option<Job>,
    name: Entity<InputState>,
    folder: Entity<InputState>,
    time: Entity<InputState>,
    recipients: Entity<InputState>,
    mail: Option<mail::MailForm>,
    mode: usize,
    screen: Screen,
    queued: Option<Step>,
    editing: Option<Edit>,
    acknowledged: bool,
    generation: u64,
    history_index: usize,
}

fn default_output() -> PathBuf {
    directories::UserDirs::new()
        .map(|dir| {
            dir.download_dir()
                .filter(|p| p.is_dir())
                .unwrap_or(dir.home_dir())
                .to_owned()
        })
        .unwrap_or_default()
}
fn set(
    input: &Entity<InputState>,
    data: impl Into<String>,
    w: &mut Window,
    cx: &mut Context<Studio>,
) {
    let v = data.into();
    input.update(cx, |i, cx| i.set_value(v, w, cx));
}

impl Jobs {
    pub(super) fn new(hub: engine::Hub, w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            hub,
            library: None,
            current: None,
            screen: Screen::Setup,
            queued: None,
            editing: None,
            name: text_input(tr("任务名称"), "", w, cx),
            folder: text_input(tr("输出目录"), "", w, cx),
            time: text_input("08:30", "", w, cx),
            recipients: text_input("name@example.com", "", w, cx),
            mail: None,
            mode: 0,
            acknowledged: false,
            generation: 0,
            history_index: 0,
        }
    }
    pub(super) fn leave(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.acknowledged = false;
    }
    fn snapshot(&self, cx: &App) -> anyhow::Result<Job> {
        let mut job = self.current.clone().context(tr("请先建立任务"))?;
        job.name = value(&self.name, cx).trim().into();
        job.output = PathBuf::from(value(&self.folder, cx).trim());
        job.schedule = Schedule::parse(self.mode, &value(&self.time, cx))?;
        if let Some(notify) = &mut job.notify {
            notify.to = dbtools::mail::recipients(&value(&self.recipients, cx))?;
        }
        Ok(job)
    }
    fn unsaved(&self, cx: &App) -> bool {
        let Ok(job) = self.snapshot(cx) else {
            return self.current.is_some();
        };
        if let Some(saved) = self
            .library
            .as_ref()
            .and_then(|l| l.data.iter().find(|v| v.id == job.id))
        {
            serde_json::to_vec(&job).ok() != serde_json::to_vec(saved).ok()
        } else {
            !job.steps.is_empty()
        }
    }
    fn replace(&mut self, job: Job, w: &mut Window, cx: &mut Context<Studio>) {
        self.mode = job.schedule.mode();
        set(&self.name, job.name.clone(), w, cx);
        set(
            &self.folder,
            job.output.to_string_lossy().into_owned(),
            w,
            cx,
        );
        set(&self.time, job.schedule.field(), w, cx);
        let to = job.notify.as_ref().map(|n| n.to.join(", "));
        set(&self.recipients, to.unwrap_or_default(), w, cx);
        self.mail = None;
        self.current = Some(job);
        self.screen = Screen::Setup;
        self.editing = None;
        self.history_index = 0;
    }
    fn is_active(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|j| self.hub.is_active(&j.id))
    }
    fn fresh(&self) -> anyhow::Result<Job> {
        let mut n = 1;
        while self
            .library
            .as_ref()
            .is_some_and(|l| l.data.iter().any(|j| j.name == tf!("任务 {n}", "Job {n}")))
        {
            n += 1;
        }
        Job::new(tf!("任务 {n}", "Job {n}"), default_output())
    }
}

impl Studio {
    pub(super) fn add_job_action(
        &mut self,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let source = match Binding::try_from(&self.active.config) {
            Ok(source) => source,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let step = Step { source, action };
        if let Err(e) = step.action.validate(&step.source.kind) {
            self.error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        self.jobs.queued = Some(step);
        self.change_page(Page::Jobs, w, cx)
    }
    fn load_job_at(&mut self, index: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        let result = index
            .and_then(|i| self.jobs.library.as_ref()?.data.get(i).cloned())
            .map(Ok)
            .unwrap_or_else(|| self.jobs.fresh());
        match result {
            Ok(job) => {
                self.jobs.replace(job, w, cx);
                self.message = None;
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }
    fn change_job(&mut self, index: Option<usize>, w: &mut Window, cx: &mut Context<Self>) {
        if self.jobs.unsaved(cx) {
            self.jobs.screen = Screen::Discard(index);
            cx.notify();
        } else {
            self.load_job_at(index, w, cx);
        }
    }
    fn add_queued_step(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.jobs.queued.is_none() {
            return;
        }
        if self.jobs.is_active() || self.jobs.current.is_none() {
            self.load_job_at(None, w, cx);
        }
        if let Some(job) = self.jobs.current.as_mut()
            && let Some(step) = self.jobs.queued.take()
        {
            job.steps.push(step);
            self.jobs.screen = Screen::Setup;
            self.message = Some(tr("已添加到当前任务，请检查步骤并保存").into());
        }
    }
    pub(super) fn init_jobs(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let generation = self.jobs.generation.wrapping_add(1);
        self.jobs.generation = generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(550))
                    .await;
                if !this
                    .update(cx, |s, cx| {
                        if s.page != Page::Jobs || s.jobs.generation != generation {
                            return false;
                        }
                        if s.jobs.hub.active() > 0 {
                            cx.notify()
                        }
                        true
                    })
                    .unwrap_or_default()
                {
                    break;
                }
            }
        })
        .detach();
        if self.jobs.library.is_some() {
            if !matches!(self.jobs.screen, Screen::Step | Screen::Mail) {
                self.jobs.screen = Screen::Setup
            }
            self.add_queued_step(w, cx);
            return;
        }
        let handle = w.window_handle();
        self.run(
            tr("正在读取本地任务"),
            move |_| async move { engine::library()?.load::<Vec<Job>>() },
            move |s, library, cx| {
                let initial = if s.jobs.queued.is_some() {
                    None
                } else {
                    library
                        .data
                        .iter()
                        .position(|j| s.jobs.hub.is_active(&j.id))
                        .or_else(|| (!library.data.is_empty()).then_some(0))
                };
                s.jobs.library = Some(library);
                let entity = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, w, cx| {
                        let _ = entity.update(cx, |s, cx| {
                            s.load_job_at(initial, w, cx);
                            s.add_queued_step(w, cx);
                        });
                    });
                });
            },
            cx,
        )
    }
    fn start_review(&mut self, armed: bool, cx: &mut Context<Self>) {
        let result = self.jobs.snapshot(cx).and_then(|job| {
            ensure!(
                !armed || job.schedule != Schedule::Manual,
                tr("请先设置运行周期")
            );
            self.provider(&job, armed)?;
            if job.notify.is_some() {
                ensure!(
                    dbtools::mail::library()?
                        .load::<Option<dbtools::mail::Server>>()?
                        .data
                        .is_some(),
                    tr("请先设置邮件服务器")
                );
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                self.jobs.acknowledged = false;
                self.jobs.screen = Screen::Start(armed);
                self.error = None;
                self.message = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        cx.notify()
    }
    fn save_job(
        &mut self,
        delete: bool,
        start: Option<bool>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || self.jobs.is_active() {
            return;
        }
        let Some(mut library) = self.jobs.library.clone() else {
            return;
        };
        let Some(current) = self.jobs.current.clone() else {
            return;
        };
        let result = (|| -> anyhow::Result<_> {
            if delete {
                library.data.retain(|j| j.id != current.id);
                return Ok((current, None));
            }
            let job = self.jobs.snapshot(cx)?;
            job.validate()?;
            ensure!(
                !library
                    .data
                    .iter()
                    .any(|j| j.name == job.name && j.id != job.id),
                tr("名称已存在，请换一个名称")
            );
            let launch = if let Some(armed) = start {
                ensure!(
                    !job.writes() || self.jobs.acknowledged,
                    tr("请先确认写入步骤和目标")
                );
                Some((armed, self.provider(&job, armed)?))
            } else {
                None
            };
            if let Some(old) = library.data.iter_mut().find(|j| j.id == job.id) {
                *old = job.clone();
            } else {
                library.data.push(job.clone())
            }
            Ok((job, launch))
        })();
        let (job, launch) = match result {
            Ok(r) => r,
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        let handle = w.window_handle();
        self.writing = true;
        self.run(
            tr("正在保存本地任务"),
            move |_| async move { engine::library()?.save(library) },
            move |s, library, cx| {
                let first = (!library.data.is_empty()).then_some(0);
                s.jobs.library = Some(library);
                s.jobs.screen = Screen::Setup;
                if delete {
                    s.jobs.hub.forget(&job.id);
                    let entity = cx.weak_entity();
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, w, cx| {
                            let _ = entity.update(cx, |s, cx| s.load_job_at(first, w, cx));
                        });
                    });
                    return;
                }
                s.jobs.current = Some(job.clone());
                if let Some((armed, provider)) = launch {
                    match s.jobs.hub.launch(
                        &s.runtime,
                        job.clone(),
                        provider,
                        armed,
                        s.jobs.acknowledged,
                    ) {
                        Err(e) => s.error = Some(format!("{e:#}")),
                        Ok(()) => {
                            s.jobs.history_index = 0;
                            s.jobs.screen = Screen::History;
                            s.watch_background_job(job, cx);
                        }
                    }
                } else {
                    s.message = Some(tf!("已保存「{}」", "\"{}\" saved", job.name));
                }
            },
            cx,
        );
    }
    fn watch_background_job(&self, job: Job, cx: &mut Context<Self>) {
        let hub = self.jobs.hub.clone();
        let _ = self.owner.update(cx, |_, cx| {
            cx.notify();
            cx.spawn(async move |ws, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(600))
                        .await;
                    if !hub.is_active(&job.id) {
                        break;
                    }
                    if ws.upgrade().is_none() {
                        return;
                    }
                }
                let state = hub.status(&job.id);
                let _ = ws.update(cx, |ws, cx| {
                    let label = state
                        .error
                        .or_else(|| state.history.front().map(|h| h.label()))
                        .unwrap_or_else(|| tr("已停止").into());
                    *ws.notice.lock() = format!("{} · {label}", job.name);
                    if job.writes() && !ws.grid_locked() {
                        ws.reload_catalog(false, cx);
                    }
                    for s in ws
                        .studio
                        .iter()
                        .chain(ws.tools.values().map(|entry| &entry.tool))
                    {
                        s.update(cx, |_, cx| cx.notify());
                    }
                    cx.notify();
                });
            })
            .detach();
        });
    }
    fn job_path(
        &self,
        directory: bool,
        input: Entity<InputState>,
        w: &Window,
        cx: &mut Context<Self>,
    ) {
        let select = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple: false,
            prompt: Some(
                if directory {
                    tr("选择输出目录")
                } else {
                    tr("选择导入文件")
                }
                .into(),
            ),
        });
        let handle = w.window_handle();
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = select.await
                && let Some(path) = paths.first()
            {
                let _ = handle.update(cx, |_, w, cx| {
                    let _ = this.update(cx, |s, cx| {
                        if s.page == Page::Jobs {
                            set(&input, path.to_string_lossy().into_owned(), w, cx);
                            cx.notify()
                        }
                    });
                });
            }
        })
        .detach();
    }
}
