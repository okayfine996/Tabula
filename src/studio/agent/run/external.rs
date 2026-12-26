//! A question that an agent of another vendor works on.
//!
//! It decides itself how often it asks its model. Every call of a tool still becomes a step here,
//! with the same permissions and confirmations as those of a model.
use tokio::task::JoinSet;

use super::*;
use crate::ai::external::{self, Adapter, Asked, Ended, News as Heard};

/// After this many calls for one question, the agent has to finish.
const MAX_CALLS: usize = 40;
/// An agent that goes on anyway is stopped.
const PATIENCE: usize = 5;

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
        self.conversation.compact(self.setting.level.get());
        let outbound = match self.check() {
            Ok(outbound) => Arc::new(outbound),
            Err(error) => {
                self.conversation.take_back_question();
                return End::Failed(too_long(&error));
            }
        };
        self.tell(News::Asking(1)).await;
        let (events, mut heard) = mpsc::channel(EVENT_BUFFER);
        // The agent has its own token, so that it can be stopped when it does not finish.
        let own_stop = self.stop.child_token();
        // It runs beside the steps, because it also has to say that it does not wait any more.
        let mut work = JoinSet::new();
        let stop = own_stop.clone();
        work.spawn(async move { external::converse(&adapter, &outbound, events, &stop).await });
        let (mut text, mut calls) = (String::new(), 0_usize);
        while let Some(event) = heard.recv().await {
            match event {
                Heard::Text(piece) => {
                    text.push_str(&piece);
                    self.tell(News::Text(piece)).await;
                }
                Heard::Asked(asked) => {
                    calls += 1;
                    if calls > MAX_CALLS + PATIENCE {
                        own_stop.cancel();
                        continue;
                    }
                    self.answer(asked, &mut text, calls > MAX_CALLS).await;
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
        let ended = match ended {
            Ok(ended) => ended,
            Err(error) => {
                self.keep_partial(text);
                return End::Failed(error_text(&error));
            }
        };
        if !ended.usage.is_empty() {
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
    async fn answer(&mut self, asked: Asked, text: &mut String, over: bool) {
        let Asked {
            call,
            withdrawn,
            answer,
        } = asked;
        let result = if over {
            tr("未执行：已达到上限。请根据已经查到的内容回答").to_owned()
        } else if withdrawn.is_cancelled() {
            return;
        } else {
            self.halted = false;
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
            if withdrawn.is_cancelled() {
                self.tell(News::Expired).await;
            }
            step.result
        };
        self.push_answer(std::mem::take(text), vec![call.clone()], None);
        let part = Part::new(PartSource::Step(call.name), result.clone());
        self.conversation
            .says
            .push(Say::Results(vec![(call.id, part)]));
        let _ = answer.send(result);
    }
}
