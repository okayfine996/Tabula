//! A question that an agent of another vendor works on.
//!
//! It decides itself how often it asks its model. Every call of a tool still becomes a step here,
//! with the same permissions and confirmations as those of a model.
use std::collections::VecDeque;

use tokio::task::JoinSet;

use super::*;
use crate::ai::external::{self, Adapter, Asked, Ended, News as Heard, NoLogin};

/// After this many calls for one question, the agent has to finish.
const MAX_CALLS: usize = 40;
/// An agent that goes on anyway is stopped.
const PATIENCE: usize = 5;
/// A longer text is more than an error about the login.
const MAX_ERROR: usize = 300;

impl Run {
    pub(super) async fn work_external(&mut self, adapter: Adapter) -> End {
        if self.setting.preview {
            self.conversation.take_back_question();
            return End::Failed(
                tr(
                    "外部 Agent 会自己多次请求模型，无法逐次预览。请关闭“每次发送前预览”，\
                     或使用模型配置",
                )
                .to_owned(),
            );
        }
        // Each question starts a new session, which gets the conversation as one message. So
        // nothing of it stays in the agent, and the user can go on with another model.
        let before = self.conversation.says.clone();
        self.conversation.join_whole(self.setting.level.get());
        let outbound = match self.check() {
            Err(OutboundError::TooLong) => {
                self.conversation.says = before;
                self.compact(false).await
            }
            checked => checked,
        };
        let outbound = match outbound {
            Ok(outbound) => Arc::new(outbound),
            Err(error) => {
                self.conversation.take_back_question();
                return End::Failed(too_long(&error));
            }
        };
        self.tell(News::Asking(1)).await;
        self.tell(News::Thinking).await;
        // The channel has no limit, because the adapter must always be able to say that it does
        // not wait any more. `external` limits the text instead.
        let (events, mut heard) = mpsc::unbounded_channel();
        // The agent has its own token, so that it can be stopped when it does not finish.
        let own_stop = self.stop.child_token();
        // It runs beside the steps, because it also has to say that it does not wait any more.
        let mut work = JoinSet::new();
        let stop = own_stop.clone();
        work.spawn(async move { external::converse(&adapter, &outbound, events, &stop).await });
        let (mut text, mut calls) = (String::new(), 0_usize);
        // What arrived before the agent had the last result. It belongs to the same reply.
        let mut earlier = VecDeque::new();
        loop {
            let (event, is_new) = match earlier.pop_front() {
                Some(event) => (event, false),
                None => match heard.recv().await {
                    Some(event) => (event, true),
                    None => break,
                },
            };
            match event {
                Heard::Text(piece) => {
                    // The agent has seen that a write failed, and has said something about it.
                    self.halted &= !is_new || piece.trim().is_empty();
                    text.push_str(&piece);
                    self.tell(News::Text(piece)).await;
                }
                Heard::Asked(asked) => {
                    // Or it looks at the database again. The user still confirms every write.
                    self.halted &= !is_new || asked.call.name == tools::WRITE;
                    calls += 1;
                    if calls > MAX_CALLS + PATIENCE {
                        own_stop.cancel();
                        continue;
                    }
                    let done = self.answer(asked, &mut text, calls > MAX_CALLS).await;
                    earlier.extend(std::iter::from_fn(|| heard.try_recv().ok()));
                    if let Some((answer, result)) = done {
                        let _ = answer.send(result);
                    }
                    self.tell(News::Thinking).await;
                }
            }
        }
        let ended = match work.join_next().await {
            Some(Ok(ended)) => ended,
            Some(Err(_)) | None => Err(anyhow::anyhow!(tr("后台任务中断"))),
        };
        self.end_external(ended, text, calls).await
    }

    async fn end_external(
        &mut self,
        ended: anyhow::Result<Ended>,
        text: String,
        calls: usize,
    ) -> End {
        if let Ok(ended) = &ended
            && !ended.usage.is_empty()
        {
            self.tell(News::Usage(ended.usage)).await;
        }
        if self.stop.is_cancelled() {
            self.keep_partial(text);
            let confirmed = self.ended;
            return End::Stopped { confirmed };
        }
        if calls > MAX_CALLS {
            self.keep_partial(text);
            return End::Limit(tf!(
                "已达到每个问题 {MAX_CALLS} 个步骤的上限",
                "Reached the limit of {MAX_CALLS} steps for one question"
            ));
        }
        let ended = match ended {
            Ok(ended) => ended,
            Err(error) => {
                let problem = error_text(&error);
                // The programs also say as an answer what went wrong at their service.
                let start = text.trim().chars().take(100).collect::<String>();
                let is_short = text.chars().count() <= MAX_ERROR;
                let is_error = is_short && error.is::<NoLogin>() || problem.contains(&start);
                if calls == 0 && is_error {
                    self.conversation.take_back_question();
                    self.tell(News::Unanswered).await;
                } else if !is_error {
                    self.keep_partial(text);
                }
                return End::Failed(problem);
            }
        };
        match ended.finish.problem() {
            None if text.trim().is_empty() => {
                self.keep_partial(text);
                End::Incomplete(tr("外部 Agent 没有回答").to_owned())
            }
            None => {
                self.push_answer(text, Vec::new(), None);
                End::Done
            }
            Some(problem) => {
                let problem = problem.to_owned();
                self.keep_partial(text);
                End::Incomplete(problem)
            }
        }
    }

    /// Runs a step for the agent. If it stops waiting, the step ends and its question goes away.
    /// Returns the result with the way to the agent, or nothing if nobody waits for it.
    async fn answer(
        &mut self,
        asked: Asked,
        text: &mut String,
        over: bool,
    ) -> Option<(oneshot::Sender<String>, String)> {
        let Asked {
            call,
            withdrawn,
            answer,
        } = asked;
        if withdrawn.is_cancelled() || self.stop.is_cancelled() {
            return None;
        }
        let result = if over {
            tr("未执行：已达到上限。请根据已经查到的内容回答").to_owned()
        } else {
            let part = self.stop.child_token();
            let whole = std::mem::replace(&mut self.stop, part);
            let part = self.stop.clone();
            // Either the user or the agent can end this step.
            let gone = withdrawn.clone();
            let watch = tokio::spawn(async move {
                gone.cancelled().await;
                part.cancel();
            });
            let step = self.step(&call).await;
            watch.abort();
            self.stop = whole;
            self.explain_withdrawal(step, &withdrawn).await
        };
        self.push_answer(std::mem::take(text), vec![call.clone()], None);
        let part = Part::new(PartSource::Step(call.name), result.clone());
        self.conversation
            .says
            .push(Say::Results(vec![(call.id, part)]));
        Some((answer, result))
    }

    /// Says that the agent has ended a step, and not the user.
    async fn explain_withdrawal(&self, mut step: Step, withdrawn: &CancellationToken) -> String {
        if withdrawn.is_cancelled() {
            self.tell(News::Expired).await;
            let is_cut = matches!(step.state, StepState::Stopped | StepState::RolledBack);
            if is_cut && !self.stop.is_cancelled() {
                step.result
                    .push_str(tr("（外部 Agent 不再等待此步骤，不是用户停止的）"));
                self.tell(News::Step(step.clone())).await;
                self.tell(News::Abandoned).await;
            }
        }
        step.result
    }
}
