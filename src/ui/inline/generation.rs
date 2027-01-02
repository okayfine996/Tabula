//! A group of independent model streams. One preview covers every recipient and selection.
//! Selection, switching alternatives and reviewing a diff never send another request.
use super::*;

const CONTEXT: &str = "TabulaInline";
gpui_kit::actions!([PreviousAlternative, NextAlternative]);

pub(in crate::ui) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-[", PreviousAlternative, Some(CONTEXT)),
        KeyBinding::new("ctrl-]", NextAlternative, Some(CONTEXT)),
    ]);
}

pub(super) fn with_keys(body: Div, owner: &Entity<Inline>, reviewing: bool) -> Div {
    let (previous, next) = (owner.clone(), owner.clone());
    body.key_context(if reviewing {
        "TabulaInline phase=review"
    } else {
        "TabulaInline phase=prompt"
    })
    // The prompt and diff have distinct focus trees. Neither may run the full SQL buffer.
    .on_action(|_: &ExecuteAllQuery, _, cx| cx.stop_propagation())
    .on_action(move |_: &PreviousAlternative, w, cx| {
        previous.update(cx, |s, cx| s.cycle(false, w, cx));
    })
    .on_action(move |_: &NextAlternative, w, cx| {
        next.update(cx, |s, cx| s.cycle(true, w, cx));
    })
}

/// Limit simultaneous upstream requests across all of a prompt's selections and models.
const MAX_IN_FLIGHT: usize = 3;

pub(super) struct Batch {
    pub(super) profiles: Vec<Profile>,
    pub(super) requests: Vec<Request>,
    pub(super) skills: BTreeMap<String, String>,
}

impl Batch {
    pub(super) fn preview(&self) -> String {
        if let [request] = self.requests.as_slice() {
            return request.preview();
        }
        self.requests
            .iter()
            .zip(1..)
            .map(|(request, n)| {
                let title = tf!("选区 {n}", "Selection {n}");
                format!("── {title} ──\n{}", request.preview())
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub(super) fn recipients(&self) -> String {
        if let [request] = self.requests.as_slice()
            && self.profiles.len() == 1
        {
            let receiver = &request.receiver;
            return tf!(
                "发送到 {} · {} · {}",
                "To {} · {} · {}",
                receiver.name,
                receiver.target.endpoint.label(),
                receiver.target.model
            );
        }
        let targets = self
            .profiles
            .iter()
            .map(|profile| format!("{} · {} · {}", profile.name, profile.host(), profile.model))
            .collect::<Vec<_>>()
            .join(tr("、"));
        let count = self.requests.len() * self.profiles.len();
        tf!(
            "发送到 {targets} · 共 {count} 次请求",
            "To {targets} · {count} requests"
        )
    }

    /// Construct every job before starting any stream. A bad selection blocks the entire send.
    fn begin(self) -> anyhow::Result<(Generation, Vec<Job>)> {
        let mut candidates = Vec::with_capacity(self.profiles.len());
        let mut jobs = Vec::with_capacity(self.requests.len() * self.profiles.len());
        for (model, profile) in self.profiles.into_iter().enumerate() {
            let mut turns = Vec::with_capacity(self.requests.len());
            for (position, request) in self.requests.iter().enumerate() {
                turns.push(request.turn()?);
                jobs.push(Job {
                    model,
                    position,
                    request: request.for_profile(&profile)?,
                });
            }
            candidates.push(Candidate {
                profile,
                outcome: Outcome::Receiving {
                    pending: turns.len(),
                    turns,
                },
            });
        }
        // Alternate between models so a long multi-cursor task cannot starve other candidates.
        jobs.sort_by_key(|job| job.position);
        Ok((
            Generation {
                candidates,
                active: 0,
            },
            jobs,
        ))
    }
}

struct Job {
    model: usize,
    position: usize,
    request: Request,
}

pub(super) struct Generation {
    pub(super) candidates: Vec<Candidate>,
    active: usize,
}

pub(super) struct Candidate {
    pub(super) profile: Profile,
    pub(super) outcome: Outcome,
}

pub(super) enum Outcome {
    Receiving { turns: Vec<Turn>, pending: usize },
    Ready(Box<Ending>),
}

impl Generation {
    pub(super) fn current(&self) -> Option<&Candidate> {
        self.candidates.get(self.active)
    }

    pub(super) fn busy(&self) -> bool {
        self.candidates
            .iter()
            .any(|c| matches!(c.outcome, Outcome::Receiving { .. }))
    }

    pub(super) fn ending(&self) -> Option<&Ending> {
        match &self.current()?.outcome {
            Outcome::Ready(ending) => Some(ending),
            Outcome::Receiving { .. } => None,
        }
    }

    pub(super) fn ending_mut(&mut self) -> Option<&mut Ending> {
        match &mut self.candidates.get_mut(self.active)?.outcome {
            Outcome::Ready(ending) => Some(ending),
            Outcome::Receiving { .. } => None,
        }
    }

    /// When the last channel for a candidate closes, hand its turns over to the reviewer.
    fn complete(&mut self, model: usize, position: usize) -> Option<Vec<Turn>> {
        let Outcome::Receiving { turns, pending } = &mut self.candidates.get_mut(model)?.outcome
        else {
            return None;
        };
        turns.get_mut(position)?.close(tr("后台任务中断"));
        *pending = pending.checked_sub(1)?;
        (*pending == 0).then(|| std::mem::take(turns))
    }
}

impl Inline {
    pub(super) fn cycle(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        if let State::Generating(generation) = &mut self.state {
            let count = generation.candidates.len();
            if count > 1 {
                let step = if forward { 1 } else { count - 1 };
                generation.active = (generation.active + step) % count;
                w.focus(&self.focus, cx);
                cx.notify();
            }
        }
    }

    pub(super) fn select_candidate(
        &mut self,
        id: &ProfileId,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let State::Generating(generation) = &mut self.state
            && let Some(index) = generation
                .candidates
                .iter()
                .position(|c| &c.profile.id == id)
        {
            generation.active = index;
            w.focus(&self.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn send(&mut self, batch: Batch, w: &mut Window, cx: &mut Context<Self>) {
        // An open preview is not authority to send to a modified service or revoked recipient.
        if batch
            .skills
            .iter()
            .any(|(name, digest)| self.models.skills().get(name) != Some(digest))
        {
            self.fail(tr("引用的技能已更改或停用，请重新选择").to_owned(), w, cx);
            return;
        }
        if !self.still_allowed(&batch.profiles) {
            self.fail(tr("模型或发送权限已更改，请重新核对").to_owned(), w, cx);
            return;
        }
        let (generation, jobs) = match batch.begin() {
            Ok(group) => group,
            Err(error) => {
                self.fail(error_text(&error), w, cx);
                return;
            }
        };
        self.previous = None;
        self.record_prompt(cx);
        self.preview_once = false;
        self.state = State::Generating(generation);
        self.revision += 1;
        let token = CancellationToken::new();
        self.stop = Some(token.clone().drop_guard());
        w.focus(&self.focus, cx);
        let limit = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
        for job in jobs {
            self.stream(job, limit.clone(), token.clone(), w, cx);
        }
        cx.notify();
    }

    fn stream(
        &self,
        job: Job,
        limit: Arc<Semaphore>,
        token: CancellationToken,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Job {
            model,
            position,
            request,
        } = job;
        let revision = self.revision;
        let (updates, mut news) = channel::<Update>(EVENT_BUFFER);
        // Closing the channel turns any lost worker into a failed turn.
        let worker = self.runtime.spawn(async move {
            let _permit = tokio::select! {
                () = token.cancelled() => {
                    let _ = updates.send(Update::End(Ok(Finish::Stopped))).await;
                    return;
                },
                permit = limit.acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => return,
                },
            };
            request.send(updates, &token).await;
        });
        cx.spawn_in(w, async move |this, cx| {
            while let Some(first) = news.recv().await {
                let mut batch = vec![first];
                while let Ok(update) = news.try_recv() {
                    batch.push(update);
                }
                let current = this.update(cx, |s, cx| {
                    let group = s.generation_mut(revision)?;
                    let candidate = group.candidates.get_mut(model)?;
                    let Outcome::Receiving { turns, .. } = &mut candidate.outcome else {
                        return None;
                    };
                    let turn = turns.get_mut(position)?;
                    for update in batch {
                        turn.answer.apply(update);
                    }
                    if group.active == model {
                        cx.notify();
                    }
                    Some(())
                });
                if !matches!(current, Ok(Some(()))) {
                    return;
                }
                cx.background_executor().timer(REDRAW).await;
            }
            if let Err(error) = worker.await {
                tracing::warn!(%error, "inline request task interrupted");
            }
            let _ = this.update_in(cx, |s, w, cx| {
                let Some(group) = s.generation_mut(revision) else {
                    return;
                };
                let Some(turns) = group.complete(model, position) else {
                    cx.notify();
                    return;
                };
                let ending = s.finish(turns, w, cx);
                let Some(group) = s.generation_mut(revision) else {
                    return;
                };
                if let Some(candidate) = group.candidates.get_mut(model) {
                    candidate.outcome = Outcome::Ready(Box::new(ending));
                }
                if !group.busy() {
                    s.stop = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn generation_mut(&mut self, revision: u64) -> Option<&mut Generation> {
        match &mut self.state {
            State::Generating(group) if self.revision == revision => Some(group),
            _ => None,
        }
    }

    /// Incomplete responses stay readable. No selection is replaced from a partial set.
    fn finish(&self, turns: Vec<Turn>, w: &mut Window, cx: &mut Context<Self>) -> Ending {
        let mut notes = Vec::new();
        let mut changes = Vec::new();
        let mut filter = None;
        let many = turns.len() > 1;
        for ((turn, scope), index) in turns.iter().zip(self.scopes.iter()).zip(1..) {
            let text = turn.answer.body().trim();
            let complete = turn.answer.state == AnswerState::Done(Finish::Complete);
            let read = if complete && !self.task.only_explains() {
                Proposal::read(text, scope.sql())
            } else {
                Proposal {
                    note: text.to_owned(),
                    sql: None,
                }
            };
            let mut note = read.note.clone();
            if let Some(sql) = read.sql.as_deref() {
                if self.setting.place == Place::Filter {
                    match read.condition(&self.setting.source.kind) {
                        Ok(text) => filter = Some(Change { text, diff: None }),
                        Err(error) => note = error_text(&error),
                    }
                } else {
                    changes.push((scope, sql.to_owned()));
                }
            }
            if !note.is_empty() {
                notes.push(if many {
                    tf!("选区 {index} · {note}", "Selection {index} · {note}")
                } else {
                    note
                });
            }
        }
        let proposal = if !changes.is_empty() && changes.len() == turns.len() {
            let edits = changes
                .iter()
                .map(|(scope, sql)| (*scope, sql.as_str()))
                .collect::<Vec<_>>();
            Some(self.change_for_editor(&edits, w, cx))
        } else {
            if !changes.is_empty() {
                notes = vec![tr("有选区未收到完整修改，原文已保留。").to_owned()];
                notes.extend(turns.iter().zip(1..).map(|(turn, index)| {
                    let body = turn.answer.body();
                    tf!("选区 {index} · {body}", "Selection {index} · {body}")
                }));
            }
            filter
        };
        let note = notes.join("\n\n");
        let reader = proposal
            .is_none()
            .then(|| reader(note.clone(), "text", w, cx));
        let ending = Ending {
            turns,
            note,
            proposal,
            reader,
        };
        self.check_names(&ending, cx);
        ending
    }
}
