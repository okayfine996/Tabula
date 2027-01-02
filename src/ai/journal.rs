//! What was sent to AI services since the app started. It stays in memory.
//!
//! [`stream()`](super::stream()) writes it, and every request goes through that function, so no
//! request is missing here.
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, LazyLock},
};

use chrono::{DateTime, Local};
use parking_lot::Mutex;

use super::{Call, Finish, Outbound};

const MAX_RECORDS: usize = 500;
/// The text of older records is dropped when all texts together are longer than this.
const MAX_CHARS: usize = 8_000_000;
/// The same for their pictures. Requests of one conversation share them.
const MAX_PICTURES: usize = 64 * 1024 * 1024;

static JOURNAL: LazyLock<Mutex<Journal>> = LazyLock::new(Mutex::default);

/// What a service says it has counted. It is not an estimate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: Option<u64>,
    pub output: Option<u64>,
}

impl Usage {
    /// Takes over the numbers of a later report, which can lack some of them.
    pub(super) fn update(&mut self, news: Self) {
        self.input = news.input.or(self.input);
        self.output = news.output.or(self.output);
    }

    /// Add the final report of one request, preserving the absence of a counter.
    pub(crate) fn add_report(&mut self, report: Self) {
        let add = |total: &mut Option<u64>, value| {
            if let Some(value) = value {
                *total = Some(total.unwrap_or_default().saturating_add(value));
            }
        };
        add(&mut self.input, report.input);
        add(&mut self.output, report.output);
    }

    pub fn is_empty(self) -> bool {
        self.input.is_none() && self.output.is_none()
    }
}

/// How a request ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Ended(Finish),
    Failed(String),
}

/// One request.
#[derive(Clone, Debug)]
pub struct Record {
    pub id: u64,
    pub at: DateTime<Local>,
    pub host: String,
    pub model: String,
    /// The checked text, exactly as it was sent. `None` if it was dropped to save memory.
    pub sent: Option<Arc<Outbound>>,
    /// The categories of the content, which are kept when the text is dropped.
    pub contents: Vec<String>,
    pub outcome: Outcome,
    pub usage: Usage,
}

#[derive(Debug, Default)]
struct Journal {
    records: VecDeque<Record>,
    last: u64,
}

impl Journal {
    fn begin(&mut self, host: String, model: String, sent: &Outbound) -> u64 {
        self.last += 1;
        self.records.push_back(Record {
            id: self.last,
            at: Local::now(),
            host,
            model,
            sent: Some(Arc::new(sent.clone())),
            contents: sent.contents(),
            outcome: Outcome::Running,
            usage: Usage::default(),
        });
        while self.records.len() > MAX_RECORDS {
            self.records.pop_front();
        }
        self.trim();
        self.last
    }

    /// Drops the oldest texts if all of them are too long.
    fn trim(&mut self) {
        let (mut chars, mut pictures) = (0_usize, 0_usize);
        let mut known = HashSet::new();
        for record in self.records.iter_mut().rev() {
            chars += record.sent.as_ref().map_or(0, |sent| sent.chars());
            for picture in record.sent.iter().flat_map(|sent| sent.pictures()) {
                if known.insert(picture.address()) {
                    pictures += picture.bytes().len();
                }
            }
            if chars > MAX_CHARS || pictures > MAX_PICTURES {
                record.sent = None;
            }
        }
    }

    fn change(&mut self, id: u64, change: impl FnOnce(&mut Record)) {
        if let Some(record) = self.records.iter_mut().rev().find(|r| r.id == id) {
            change(record);
        }
    }
}

/// The requests of this run, the latest first.
pub fn records() -> Vec<Record> {
    JOURNAL.lock().records.iter().rev().cloned().collect()
}

/// The open record of a request. Dropping it closes the record, so that a request whose task ended
/// early does not look as if it were running.
#[derive(Debug)]
pub(super) struct Entry {
    id: u64,
    open: bool,
}

impl Entry {
    pub(super) fn begin(host: String, model: &str, sent: &Outbound) -> Self {
        let id = JOURNAL.lock().begin(host, model.to_owned(), sent);
        Self { id, open: true }
    }

    pub(super) fn usage(&self, usage: Usage) {
        JOURNAL
            .lock()
            .change(self.id, |record| record.usage.update(usage));
    }

    pub(super) fn later(&self) -> Later {
        Later(self.id)
    }

    pub(super) fn end(mut self, result: Result<&Finish, &anyhow::Error>) {
        self.open = false;
        let outcome = match result {
            Ok(finish) => Outcome::Ended(finish.clone()),
            Err(error) => Outcome::Failed(error.to_string()),
        };
        JOURNAL
            .lock()
            .change(self.id, |record| record.outcome = outcome);
    }
}

/// Adds to a record what was handed over after its beginning.
#[derive(Clone, Copy, Debug)]
pub(super) struct Later(u64);

impl Later {
    pub(super) fn add(self, call: Call, result: String) {
        let mut journal = JOURNAL.lock();
        journal.change(self.0, |record| {
            if let Some(sent) = &mut record.sent {
                let sent = Arc::make_mut(sent);
                sent.add_step(call, result);
                record.contents = sent.contents();
            }
        });
        journal.trim();
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if self.open {
            JOURNAL.lock().change(self.id, |record| {
                record.outcome = Outcome::Ended(Finish::Stopped);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{Part, PartSource, Role};

    #[test]
    fn test_should_keep_every_record_but_limit_the_text() -> anyhow::Result<()> {
        let text = "x".repeat(60_000);
        let question = Part::new(PartSource::Question, text);
        let sent = Outbound::check(String::new(), vec![(Role::User, vec![question])])?;
        let mut journal = Journal::default();
        for _ in 0..200 {
            journal.begin("host".into(), "model".into(), &sent);
        }
        assert_eq!(journal.records.len(), 200);
        let kept = journal.records.iter().filter(|r| r.sent.is_some()).count();
        assert_eq!(kept, MAX_CHARS / 60_000);
        assert!(journal.records.back().is_some_and(|r| r.sent.is_some()));
        assert!(journal.records.iter().all(|r| !r.contents.is_empty()));
        for _ in 0..MAX_RECORDS {
            journal.begin("host".into(), "model".into(), &sent);
        }
        assert_eq!(journal.records.len(), MAX_RECORDS);
        Ok(())
    }
}
