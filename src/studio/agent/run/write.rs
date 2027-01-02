//! Runs a statement that writes, after the user has confirmed exactly this one.
//!
//! ```text
//!  level ─▶ facts for the user ─▶ confirmation ─▶ level again ─▶ BEGIN, run once
//!                                                                  │ rows as expected? ─▶ COMMIT
//!                                                                  └ otherwise the user decides
//! ```
//!
//! Nothing here runs a statement a second time.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::{sync::oneshot, time::timeout};

use super::{
    super::{
        change::{Change, Expected, Object},
        permission::Operation,
        session::Open,
        tools,
    },
    GRACE, News, Run, Step, StepState, refused, stopped_text,
};
use crate::{
    db::{
        DatabaseDriver,
        reading::read_statement,
        value::DbValue,
        writing::{Judge, Write, Written, decision},
    },
    error_text::error_text,
    i18n::{tf, tr},
    state::QueryOutcome,
};

/// How long the database may count the rows before the confirmation.
const COUNT_WAIT: Duration = Duration::from_secs(10);
/// How long an open transaction waits for the user. It holds locks.
pub const DECISION_WAIT: Duration = Duration::from_secs(120);
/// How long a COMMIT or a ROLLBACK may take.
const END_WAIT: Duration = Duration::from_secs(30);

/// What the user reads before a statement runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub sql: String,
    /// What the model says about it. It can be wrong.
    pub purpose: String,
    /// Whether it changes rows and not the structure.
    pub data: bool,
    /// Whether it changes the structure.
    pub structure: bool,
    /// How many rows it should change, if that is known.
    pub expected: Option<u64>,
    /// A query for these rows.
    pub rows: Option<String>,
    /// Whether the statement runs in a transaction.
    pub can_roll_back: bool,
    /// The user has to type this name first.
    pub name: Option<String>,
}

/// Why a statement did not go on by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    Stopped,
    TooLong,
    /// The number of rows was not the expected one, and the user did not keep the change.
    NotKept,
    /// The user did not decide in time.
    NotDecided,
}

/// The first thing that a running statement does.
enum Event {
    Ended(Result<Written>),
    /// It has changed so many rows and waits.
    Ran(u64),
}

impl Run {
    pub(super) async fn write(
        &mut self,
        change: &Change,
        purpose: &str,
        step: &Step,
    ) -> (StepState, String) {
        self.touched = false;
        self.affected = None;
        if self.unclear {
            let text = tr("未执行：此问题中有一条写入的结果未知。请先让用户核对。");
            return (StepState::Refused, text.to_owned());
        }
        if self.halted {
            let text =
                tr("未执行：前一条写入没有完成。请先说明情况或重新查看数据，再提出新的写入。");
            return (StepState::Refused, text.to_owned());
        }
        let done = self.confirm_and_run(change, purpose, step).await;
        self.halted = done.0 != StepState::Done;
        done
    }

    async fn confirm_and_run(
        &mut self,
        change: &Change,
        purpose: &str,
        step: &Step,
    ) -> (StepState, String) {
        let operation = Operation::Write;
        if let Some(refusal) = self.beyond_level(operation) {
            return refusal;
        }
        if self
            .conversation
            .decisions
            .is_refused(operation, &change.sql)
        {
            return refused();
        }
        let proposal = match self.propose(change, purpose).await {
            Ok(Some(proposal)) => proposal,
            Ok(None) => return (StepState::Stopped, stopped_text()),
            Err(error) => {
                let text = tools::shorten(&error_text(&error), 2_000);
                return (StepState::Failed, tf!("失败：{text}", "Failed: {text}"));
            }
        };
        if !self.setting.level.skips_confirmation(operation) {
            self.tell(News::Step(Step {
                state: StepState::Asking,
                ..step.clone()
            }))
            .await;
            let (answer, answered) = oneshot::channel();
            self.tell(News::Write {
                proposal: proposal.clone(),
                answer,
            })
            .await;
            let typed = self.answered(answered).await.flatten();
            if self.stop.is_cancelled() {
                return (StepState::Stopped, stopped_text());
            }
            // The user may have lowered the level instead of answering.
            if let Some(refusal) = self.beyond_level(operation) {
                return refusal;
            }
            let is_confirmed = typed.is_some_and(|typed| {
                let name = proposal.name.as_deref();
                name.is_none_or(|name| typed.trim() == name)
            });
            if !is_confirmed {
                self.conversation.decisions.refuse(operation, &change.sql);
                return refused();
            }
        }
        self.tell(News::Step(step.clone())).await;
        let started = Instant::now();
        let (state, text, outcome) = self.run_once(change, &proposal).await;
        let elapsed = started.elapsed();
        self.session.record(&change.sql, elapsed, outcome).await;
        (state, text)
    }

    /// Collects what the user has to know. `None` if the user has stopped the work.
    async fn propose(&mut self, change: &Change, purpose: &str) -> Result<Option<Proposal>> {
        let limit = self.session.limit().saturating_add(GRACE);
        let facts = async {
            let open = self.session.get().await?;
            let can_roll_back = change.transaction && self.keeps_no_part(open, change).await;
            Ok::<_, anyhow::Error>((open.clone(), can_roll_back))
        };
        let (open, can_roll_back) = tokio::select! {
            biased;
            () = self.stop.cancelled() => return Ok(None),
            facts = timeout(limit, facts) => facts??,
        };
        let expected = match &change.expected {
            Expected::Rows(rows) => Some(*rows),
            Expected::Unknown => None,
            Expected::Count(sql) => {
                let work = count(&open, read_statement(&self.kind, sql));
                tokio::pin!(work);
                let done = tokio::select! {
                    biased;
                    () = self.stop.cancelled() => None,
                    done = timeout(COUNT_WAIT, &mut work) => done.ok(),
                };
                if done.is_none() {
                    self.ended &= self.session.cancel(work).await.is_some();
                }
                if self.stop.is_cancelled() {
                    return Ok(None);
                }
                // The user reads that the number is unknown, which is never shown as zero.
                done.and_then(|done| {
                    done.inspect_err(|error| tracing::debug!(%error, "cannot count the rows"))
                        .ok()
                })
            }
        };
        Ok(Some(Proposal {
            sql: change.sql.clone(),
            purpose: purpose.to_owned(),
            data: change.data,
            structure: change.structure,
            expected,
            rows: change.rows.clone(),
            can_roll_back,
            name: change.name_to_type(&open.namespace),
        }))
    }

    /// Whether a rollback undoes everything, also in the tables of this statement.
    async fn keeps_no_part(&self, open: &Open, change: &Change) -> bool {
        let mixed = self.kind.engine().writes().is_none_or(|w| w.mixed_tables);
        if !mixed {
            return true;
        }
        for Object(parts) in &change.objects {
            let table = match parts.as_slice() {
                [table] => table,
                [database, table] if *database == open.namespace => table,
                _ => return false,
            };
            if open
                .driver
                .ensure_atomic_import_target(table)
                .await
                .is_err()
            {
                return false;
            }
        }
        !change.objects.is_empty()
    }

    async fn run_once(
        &mut self,
        change: &Change,
        proposal: &Proposal,
    ) -> (StepState, String, QueryOutcome) {
        let driver = match self.session.writer().await {
            Ok(driver) => driver,
            Err(error) => {
                let text = tools::shorten(&error_text(&error), 2_000);
                let text = tf!("未执行：{text}", "Not run: {text}");
                return (StepState::Failed, text, QueryOutcome::Failed);
            }
        };
        let (decided, judge) = decision();
        let write = Write {
            sql: change.sql.clone(),
            transaction: proposal.can_roll_back,
        };
        let work = {
            let driver = driver.clone();
            async move { driver.write_statement(write, decided).await }
        };
        let (ended, cut) = self.supervise(proposal, judge, work, &driver).await;
        self.ended &= ended.is_some();
        let (state, text, outcome) = report(proposal, ended, cut);
        // A statement that failed in a transaction has left nothing to check.
        self.touched =
            !matches!(state, StepState::Failed | StepState::Stopped) || !proposal.can_roll_back;
        self.unclear |= state == StepState::Unknown;
        self.affected = match outcome {
            QueryOutcome::Success(affected) if proposal.data => Some(affected),
            _ => None,
        };
        (state, text, outcome)
    }

    /// Follows a statement to its end. Without a result, nobody knows how it ended.
    async fn supervise(
        &self,
        proposal: &Proposal,
        mut judge: Judge,
        work: impl Future<Output = Result<Written>>,
        driver: &Arc<dyn DatabaseDriver>,
    ) -> (Option<Result<Written>>, Option<Cut>) {
        tokio::pin!(work);
        let first = async {
            tokio::select! {
                biased;
                Ok(affected) = &mut judge.affected => Event::Ran(affected),
                ended = &mut work => Event::Ended(ended),
            }
        };
        let first = tokio::select! {
            biased;
            () = self.stop.cancelled() => Err(Cut::Stopped),
            first = timeout(self.session.limit(), first) => first.map_err(|_| Cut::TooLong),
        };
        let affected = match first {
            Ok(Event::Ended(ended)) => return (Some(ended), None),
            Ok(Event::Ran(affected)) => affected,
            Err(cut) => {
                drop(judge.keep);
                return (self.session.cancel_on(driver, work).await, Some(cut));
            }
        };
        let cut = self.settle(proposal, affected).await;
        let _ = judge.keep.send(cut.is_none());
        // A COMMIT that has begun is not cut short, because its result would be lost.
        (timeout(END_WAIT, work).await.ok(), cut)
    }

    /// Asks whether to keep a change that is not the expected one. Returns why not.
    async fn settle(&self, proposal: &Proposal, affected: u64) -> Option<Cut> {
        if self.stop.is_cancelled() {
            return Some(Cut::Stopped);
        }
        if self.setting.level.skips_confirmation(Operation::Write) {
            return None;
        }
        if !proposal.data || proposal.expected == Some(affected) {
            return None;
        }
        let (answer, answered) = oneshot::channel();
        self.tell(News::Settle {
            sql: proposal.sql.clone(),
            expected: proposal.expected,
            affected,
            answer,
        })
        .await;
        match timeout(DECISION_WAIT, self.answered(answered)).await {
            Ok(Some(true)) => None,
            _ if self.stop.is_cancelled() => Some(Cut::Stopped),
            Ok(_) => Some(Cut::NotKept),
            Err(_) => {
                self.tell(News::Expired).await;
                Some(Cut::NotDecided)
            }
        }
    }
}

/// The number that a counting query returns.
async fn count(open: &Open, sql: Result<String>) -> Result<u64> {
    let (set, _) = open.driver.read_only_query(&sql?, 1).await?;
    let value = set.rows.first().and_then(|row| row.first());
    Ok(match value {
        Some(DbValue::Int(count)) => u64::try_from(*count)?,
        Some(value) => value.display().parse()?,
        None => anyhow::bail!("the database has not returned a number"),
    })
}

/// What the user and the model read about the end of a statement.
fn report(
    proposal: &Proposal,
    ended: Option<Result<Written>>,
    cut: Option<Cut>,
) -> (StepState, String, QueryOutcome) {
    let unknown = |error: &str| {
        let text = tf!(
            "结果未知：{error}。这条语句可能已经生效。不要再次执行，请让用户核对。",
            "The result is unknown: {error}. The statement may have taken effect. Do not run it \
             again. Let the user check."
        );
        (StepState::Unknown, text, QueryOutcome::Failed)
    };
    match ended {
        Some(Ok(Written::Committed { affected })) => {
            let text = match proposal.expected {
                _ if !proposal.data => tr("已执行。").to_owned(),
                Some(expected) if expected != affected => tf!(
                    "已执行并提交，实际影响 {affected} 行，与预计的 {expected} 行不同。",
                    "Ran and committed. It changed {affected} rows and not the expected \
                     {expected}."
                ),
                _ => tf!(
                    "已执行并提交，实际影响 {affected} 行。",
                    "Ran and committed. It changed {affected} rows."
                ),
            };
            (StepState::Done, text, QueryOutcome::Success(affected))
        }
        Some(Ok(Written::RolledBack { complete: true })) => {
            let text = match cut {
                Some(Cut::Stopped) => tr("此步骤已停止，已回滚，没有任何改动。"),
                Some(Cut::NotDecided) => tr("用户没有及时决定，已回滚，没有任何改动。"),
                Some(Cut::TooLong) => tr("超过时间上限，已回滚，没有任何改动。"),
                Some(Cut::NotKept) | None => {
                    tr("实际影响的行数与预计不同，用户选择回滚，没有任何改动。")
                }
            };
            (
                StepState::RolledBack,
                text.to_owned(),
                QueryOutcome::Cancelled,
            )
        }
        Some(Ok(Written::RolledBack { complete: false })) => {
            unknown(tr("有的表不支持回滚，部分改动可能已保留"))
        }
        Some(Ok(Written::Unknown { error })) => unknown(&tools::shorten(&error, 2_000)),
        Some(Err(error)) => {
            let what = match cut {
                Some(Cut::Stopped) => stopped_text(),
                Some(Cut::TooLong) => tr("超过时间上限，已停止").to_owned(),
                _ => {
                    let error = tools::shorten(&error_text(&error), 2_000);
                    tf!("失败：{error}", "Failed: {error}")
                }
            };
            let left = if proposal.can_roll_back {
                tr("没有任何改动。")
            } else {
                tr("语句没有在事务中执行，可能已有部分改动，请核对。")
            };
            let state = if cut == Some(Cut::Stopped) {
                StepState::Stopped
            } else {
                StepState::Failed
            };
            (state, format!("{what}\n{left}"), QueryOutcome::Failed)
        }
        None => unknown(tr("数据库没有响应")),
    }
}
