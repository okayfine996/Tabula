//! The steps that reach the user and no database.
use tokio::sync::oneshot;

use super::{
    super::talk::{self, Draft, Inquiry},
    News, Run, Step, StepKind, StepState, stopped_text,
};
use crate::{
    ai::Call,
    error_text::error_text,
    i18n::{by_locale, tf},
};

fn invalid(error: &anyhow::Error) -> (StepState, String) {
    let text = tf!("无效的请求：{}", "Invalid request: {}", error_text(error));
    (StepState::Failed, text)
}

impl Run {
    /// Keeps a draft in the conversation. The editor only changes when the user accepts it there.
    pub(super) async fn propose_sql(&mut self, call: &Call) -> Step {
        let mut step = self.new_step(by_locale("SQL 草稿", "SQL draft").to_owned(), None);
        (step.state, step.result) = match Draft::read(call) {
            Err(error) => invalid(&error),
            Ok(Draft { sql, summary }) => {
                step.kind = StepKind::Draft;
                step.title = tf!("SQL 草稿：{summary}", "SQL draft: {summary}");
                step.sql = Some(sql);
                let text = by_locale(
                    "草稿已交给用户审阅，没有执行，编辑器也没有改动。用户是否采用，\
                     你不会收到通知。",
                    "The user has the draft to review. It has not run, and the editor has not \
                     changed. You are not told whether the user accepts it.",
                );
                (StepState::Done, text.to_owned())
            }
        };
        self.end_step(step).await
    }

    /// Waits for an answer, for as long as the user needs.
    pub(super) async fn ask_user(&mut self, call: &Call) -> Step {
        let mut step = self.new_step(by_locale("提问", "Question").to_owned(), None);
        (step.state, step.result) = match Inquiry::read(call) {
            Err(error) => invalid(&error),
            Ok(inquiry) => {
                step.kind = StepKind::Question;
                step.title = tf!("提问：{}", "Question: {}", inquiry.question);
                step.state = StepState::Asking;
                self.tell(News::Step(step.clone())).await;
                let (answer, answered) = oneshot::channel();
                self.tell(News::AskUser { inquiry, answer }).await;
                let answer = self.answered(answered).await.flatten();
                match answer.as_deref().and_then(talk::answered) {
                    _ if self.stop.is_cancelled() => (StepState::Stopped, stopped_text()),
                    Some(answer) => {
                        let text = tf!("用户的回答：{answer}", "The user answered: {answer}");
                        (StepState::Done, text)
                    }
                    None => {
                        let text = by_locale(
                            "用户没有回答。请用已有的信息继续，并说明你采用的假设。",
                            "The user did not answer. Go on with what you know, and say what you \
                             assume.",
                        );
                        (StepState::Refused, text.to_owned())
                    }
                }
            }
        };
        self.end_step(step).await
    }
}
